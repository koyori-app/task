//! PR イベントの共通処理（docs/dev/features/tasks/github-tasks/webhook.md の「PR イベント共通の前処理」）。
//!
//! どの action でも、適用するスナップショットを世代（ホスト側の更新時刻）で決め、PR 行の UPSERT と
//! `title` / `body` / `branch` 由来のリンク集合の再構築を 1 トランザクションで行う。
//! マージ時の副作用（タスク完了）と PR のコミット集合の同期はここでは行わない。

use crate::db_handle::DbConn;
use std::future::Future;

use chrono::{DateTime, Utc};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, Statement, TransactionTrait, prelude::Uuid,
};
use serde::{Deserialize, Serialize};

use entity::forge_pull_request_links::LinkSource;
use entity::forge_pull_requests::PullRequestState;
use entity::{forge_pull_request_links, forge_pull_request_roles, forge_pull_requests, projects};
use payload::task_activities::{PullRequestActivity, PullRequestRefActivity};
use sea_orm::ActiveEnum;

use super::commits::can_view_project;
use super::events::ForgeRepo;
use super::task_refs::{self, ResolvedTaskRef};
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};

pub const PULL_REQUEST_LINKED_EVENT: &str = "forge_pull_request_linked";
pub const PULL_REQUEST_UNLINKED_EVENT: &str = "forge_pull_request_unlinked";

pub use entity::forge_pull_request_roles::PullRequestRole;

/// PR の役割を決める唯一の場所。手の上書き（`forge_pull_request_roles`）があればそれが勝つ。
///
/// 自動の判定は保存せず、呼ぶたびに PR の題とリンクの行から計算する。実装になるのは、
/// どれかの参照元がクローズキーワード付き（手動リンクの「マージしたら完了にする」を含む）か、
/// 題の末尾の `(KEY-N)` がこのタスクを指すとき。本文や題の途中の言及、ブランチ名だけは言及。
pub fn pull_request_role(
    title: &str,
    sources: &[String],
    closes: bool,
    project_key: &str,
    seq_id: i32,
    overridden: Option<PullRequestRole>,
) -> PullRequestRole {
    if let Some(role) = overridden {
        return role;
    }
    // 題の行が無い（題の参照が別テナントのタスクに解決された等）なら、題の末尾も数えない
    let named_in_title_tail = sources.iter().any(|source| source == "title")
        && task_refs::title_tail_refs(title)
            .iter()
            .any(|r| r.key.eq_ignore_ascii_case(project_key) && r.seq_id == seq_id);
    if closes || named_in_title_tail {
        PullRequestRole::Implementation
    } else {
        PullRequestRole::Mention
    }
}

/// PR のある時点の状態。webhook のペイロードか、ホストの PR 取得 API の結果から作る。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestSnapshot {
    pub title: String,
    pub body: String,
    pub author_handle: String,
    /// `open` / `closed`
    pub state: String,
    pub draft: Option<bool>,
    pub merged_at: Option<DateTime<Utc>>,
    pub head_sha: String,
    pub head_branch: String,
    /// head のブランチがあるリポジトリ。フォークからの PR では送り先（`ForgeRepo`）と違う。
    /// フォークが消えているとホストは返さない
    pub head_repo: Option<HeadRepo>,
    pub html_url: String,
    pub updated_at: DateTime<Utc>,
}

/// PR の head のブランチがあるリポジトリ（同じホスト）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadRepo {
    pub owner: String,
    pub name: String,
}

/// head のブランチが送り先のリポジトリにあることだけを見る。フォークの PR と、head のリポジトリが
/// 分からない PR は偽になる。開いた人が push できるとは限らない（既存のブランチ同士の PR は、GitHub の
/// 組織メンバーや Forgejo の読める利用者も開ける）。コミットをタスクへ結ぶにはこれで足りるが、
/// ステータスを動かすには作者の write 権限も要る。
pub(crate) fn head_is_in_repo(head: Option<&HeadRepo>, repo: &ForgeRepo) -> bool {
    head.is_some_and(|head| {
        head.owner.eq_ignore_ascii_case(&repo.repo_owner)
            && head.name.eq_ignore_ascii_case(&repo.repo_name)
    })
}

/// 作者の権限をホストに聞く価値のある PR か（open で、head が送り先のリポジトリにある）。
fn needs_author_permission(snapshot: &PullRequestSnapshot, repo: &ForgeRepo) -> bool {
    snapshot.merged_at.is_none()
        && PullRequestState::from_host(&snapshot.state) == PullRequestState::Open
        && head_is_in_repo(snapshot.head_repo.as_ref(), repo)
}

/// 作者の権限を聞いたが、ホストが一時的に答えなかった。DB や設定の失敗はこの型にしない。
#[derive(Debug, thiserror::Error)]
#[error("{reason}")]
pub struct HostUnavailable {
    pub reason: String,
    /// ホストが示した、次に聞いてよくなるまでの時間
    pub retry_after: Option<std::time::Duration>,
}

/// PR イベントを現在状態へ反映する。適用したら `true`、古いイベントで何もしなかったら `false`。
///
/// `project_id` は webhook を受けた連携のプロジェクト（PR 行の持ち主）。`KEY-N` はそのテナント内で解決する。
/// イベントの更新時刻が既存行と同じときは、どちらが後か決められないので `fetch_current`
/// （ホストの PR 取得 API）で取り直したスナップショットを使う。取り直せなければ何も変えずに失敗する。
///
/// `author_can_write` は、作者（login を渡す）がリポジトリへ write 以上かをホストに聞く。タスクの
/// ステータスを動かす場面でだけ呼ぶ。`Ok(false)` は権限が無い・聞けない設定で、動かさずに確定する。
/// `Err` なら、最初の観測を使い切らないよう何も書かずに失敗する。ホストが一時的に答えないときは
/// [`HostUnavailable`] を返し、DB や設定の失敗と見分けられるようにする。
///
/// `generation` は接続の世代（`integration::hold_generation`）。その連携行がもう無ければ何も書かずに
/// `false` を返す。世代を持たない経路（GitHub・手動リンク）は `None`。
#[allow(clippy::too_many_arguments)]
pub async fn apply_pull_request<F, Fut, G, GFut>(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    event: PullRequestSnapshot,
    requests_review: bool,
    generation: Option<Uuid>,
    fetch_current: F,
    author_can_write: G,
) -> Result<bool, anyhow::Error>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<PullRequestSnapshot, anyhow::Error>>,
    G: FnOnce(String) -> GFut,
    GFut: Future<Output = Result<bool, anyhow::Error>>,
{
    let db = db.conn();
    // 連携ごとプロジェクトが消えていれば、キーを解決するテナントも決まらない
    let Some(project) = projects::Entity::find_by_id(project_id).one(db).await? else {
        return Ok(false);
    };

    let txn = db.begin().await?;
    lock_pull_request(&txn, project_id, repo, number).await?;
    if !super::integration::hold_generation(&txn, generation).await? {
        return Ok(false);
    }
    let repository_id = super::repository::ensure(&txn, project_id, repo).await?;

    let existing = forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::RepositoryId.eq(repository_id))
        .filter(forge_pull_requests::Column::Number.eq(number))
        .one(&txn)
        .await?;
    let is_new = existing.is_none();
    let previous_draft = existing.as_ref().and_then(|row| row.draft);
    let was_merged = existing
        .as_ref()
        .is_some_and(|row| row.state == PullRequestState::Merged);
    let known = existing
        .and_then(|row| row.host_updated_at)
        .map(|at| at.with_timezone(&Utc));
    let snapshot = match known {
        // 古いイベント。ロールバック（ドロップ）でロックも外れる
        Some(known) if event.updated_at < known => return Ok(false),
        // ホストの更新時刻は秒精度で、同じ秒の別 action はどちらが後か決められない
        Some(known) if event.updated_at == known => fetch_current().await?,
        _ => event,
    };

    // requests_review は Opened / ReadyForReview の明示的な初回イベントでも真になる。
    let first_observed = is_new || (previous_draft.is_none() && requests_review);
    let target_status = match snapshot.draft {
        Some(false) if first_observed || previous_draft == Some(true) => {
            Some(entity::project_statuses::StatusCategory::Review)
        }
        Some(true) if first_observed => Some(entity::project_statuses::StatusCategory::InProgress),
        _ => None,
    };
    // PR 行を書く前に聞く。失敗したらここで戻り、再試行でも同じ場面として扱える
    let trusted = target_status.is_some()
        && !was_merged
        && needs_author_permission(&snapshot, repo)
        && author_can_write(snapshot.author_handle.clone()).await?;

    let state = if snapshot.merged_at.is_some() {
        PullRequestState::Merged
    } else {
        PullRequestState::from_host(&snapshot.state)
    };
    let row = txn
        .query_one_raw(Statement::from_sql_and_values(
            txn.get_database_backend(),
            "INSERT INTO forge_pull_requests (id, project_id, repository_id,
                                              number, title, author_handle, state, head_sha, html_url,
                                              merged_at, host_updated_at, merge_effects_processed_at,
                                              merge_effects_acknowledged_by, commits_complete,
                                              created_at, updated_at, head_branch,
                                              head_repo_owner, head_repo_name, draft)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, NULL, NULL, false,
                     now(), now(), $12, $13, $14, $15)
             ON CONFLICT (repository_id, number) DO UPDATE SET
                 draft = COALESCE(EXCLUDED.draft, forge_pull_requests.draft),
                 title = EXCLUDED.title,
                 head_branch = EXCLUDED.head_branch,
                 head_repo_owner = EXCLUDED.head_repo_owner,
                 head_repo_name = EXCLUDED.head_repo_name,
                 -- 作者の分からない配信（GitLab の、作者でない人の操作）で、控えた作者を消さない
                 author_handle = COALESCE(NULLIF(EXCLUDED.author_handle, ''),
                                          forge_pull_requests.author_handle),
                 -- マージは取り消せないので、open / closed のスナップショットで戻さない
                 state = CASE WHEN forge_pull_requests.state = 'merged' THEN 'merged'
                              ELSE EXCLUDED.state END,
                 head_sha = EXCLUDED.head_sha,
                 html_url = EXCLUDED.html_url,
                 merged_at = COALESCE(EXCLUDED.merged_at, forge_pull_requests.merged_at),
                 host_updated_at = EXCLUDED.host_updated_at,
                 updated_at = now()
             RETURNING id, state",
            [
                Uuid::new_v4().into(),
                project_id.into(),
                repository_id.into(),
                number.into(),
                snapshot.title.clone().into(),
                snapshot.author_handle.clone().into(),
                state.to_value().into(),
                snapshot.head_sha.clone().into(),
                snapshot.html_url.clone().into(),
                snapshot.merged_at.into(),
                snapshot.updated_at.into(),
                snapshot.head_branch.clone().into(),
                snapshot.head_repo.as_ref().map(|r| r.owner.clone()).into(),
                snapshot.head_repo.as_ref().map(|r| r.name.clone()).into(),
                snapshot.draft.into(),
            ],
        ))
        .await?
        .ok_or_else(|| anyhow::anyhow!("upsert forge pull request returned no row"))?;
    let pull_request_id: Uuid = row.try_get("", "id")?;
    let state: PullRequestState = row.try_get("", "state")?;
    // 自然キーのロック下で見た遷移なので、再送・再試行では二度と真にならない
    let became_merged = state == PullRequestState::Merged && !was_merged;

    // 参照元ごとにスナップショットの集合と一致させる（足りない行を足し、消えた行を消す）。`manual` は触らない
    let mut linked: Vec<(ResolvedTaskRef, LinkSource)> = Vec::new();
    for (source, text) in [
        (LinkSource::Title, &snapshot.title),
        (LinkSource::Body, &snapshot.body),
        (LinkSource::Branch, &snapshot.head_branch),
    ] {
        let refs = task_refs::extract_from_host(
            text,
            &format_args!(
                "{}/{}#{number} {}",
                repo.repo_owner,
                repo.repo_name,
                source.to_value()
            ),
        );
        let targets = task_refs::resolve(&txn, project.tenant_id, &refs).await?;
        forge_pull_request_links::Entity::delete_many()
            .filter(forge_pull_request_links::Column::PullRequestId.eq(pull_request_id))
            .filter(forge_pull_request_links::Column::Source.eq(source))
            .filter(
                forge_pull_request_links::Column::TaskId
                    .is_not_in(targets.iter().map(|t| t.task_id)),
            )
            .exec(&txn)
            .await?;
        for target in &targets {
            txn.execute_raw(Statement::from_sql_and_values(
                txn.get_database_backend(),
                "INSERT INTO forge_pull_request_links (pull_request_id, task_id, closes, source, created_at)
                 VALUES ($1, $2, $3, $4, now())
                 ON CONFLICT (pull_request_id, task_id, source) DO UPDATE SET closes = EXCLUDED.closes",
                [
                    pull_request_id.into(),
                    target.task_id.into(),
                    target.closes.into(),
                    source.to_value().into(),
                ],
            ))
            .await?;
        }
        linked.extend(targets.into_iter().map(|target| (target, source)));
    }

    // 履歴は PR ↔ タスクにつき 1 回。タイトルと本文の両方に書かれていても 1 行。
    // 安定ソートなので、残る参照元は title → body → branch の順で最初に見つかったもの
    linked.sort_by_key(|(t, _)| t.task_id);
    linked.dedup_by_key(|(t, _)| t.task_id);
    let author = super::identity::user_id_for_login(
        &txn,
        &repo.host,
        &repo.host_url,
        &snapshot.author_handle,
    )
    .await?;
    for (target, source) in linked {
        let user_id = match author {
            Some(user_id)
                if can_view_project(&txn, project.tenant_id, target.project_id, user_id)
                    .await? =>
            {
                Some(user_id)
            }
            _ => None,
        };
        dispatch(
            &txn,
            &TaskEventContext {
                project_id: target.project_id,
                task_id: target.task_id,
                actor_id: user_id,
                notify: true,
            },
            TaskEvent::PullRequestLinked {
                pull_request_id,
                activity: PullRequestActivity {
                    host: repo.host.clone(),
                    number,
                    title: snapshot.title.clone(),
                    author_handle: snapshot.author_handle.clone(),
                    html_url: snapshot.html_url.clone(),
                    state: state.to_value(),
                    source: Some(source.to_value()),
                },
            },
        )
        .await?;
    }

    // 宛先にリンク先タスクの担当者が入るので、リンクを揃えてから送る
    if became_merged {
        crate::events::pull_request::dispatch(
            &txn,
            crate::events::pull_request::PullRequestEvent::Merged { pull_request_id },
        )
        .await?;
    }

    // PR の世代判定・リンク更新・レビュー遷移をまとめて確定する。
    if state == PullRequestState::Open
        && let Some(target_status) = target_status
    {
        if trusted {
            super::review_effects::advance_implementation_tasks(
                &txn,
                pull_request_id,
                project.tenant_id,
                &snapshot.title,
                target_status,
            )
            .await?;
        } else {
            tracing::info!(
                %project_id,
                repo_owner = %repo.repo_owner,
                repo_name = %repo.repo_name,
                number,
                reason = if head_is_in_repo(snapshot.head_repo.as_ref(), repo) {
                    "the author has no confirmed write permission"
                } else {
                    "the pull request head is outside the repository"
                },
                "task statuses were not advanced"
            );
        }
    }
    txn.commit().await?;
    Ok(true)
}

/// 行の有無にかかわらず自然キーで直列化する。行の id でロックすると、同じ PR を初めて作る
/// 並行ジョブが別々に比較して、古い方が後から COMMIT できてしまう
async fn lock_pull_request(
    txn: &DatabaseTransaction,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
) -> Result<(), sea_orm::DbErr> {
    txn.execute_raw(Statement::from_sql_and_values(
        txn.get_database_backend(),
        "SELECT pg_advisory_xact_lock(hashtext($1))",
        [format!(
            "forge_pull_request:{project_id}:{}:{}:{}:{}:{number}",
            repo.host, repo.host_url, repo.repo_owner, repo.repo_name
        )
        .into()],
    ))
    .await?;
    Ok(())
}

/// 控えてある PR の head のリポジトリ。行が無い・まだ分からなければ `None`。
pub async fn stored_head_repo<C: DbConn>(
    db: &C,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
) -> Result<Option<HeadRepo>, sea_orm::DbErr> {
    let db = db.conn();
    let Some(repository_id) = super::repository::find(db, project_id, repo).await? else {
        return Ok(None);
    };
    let row = forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::RepositoryId.eq(repository_id))
        .filter(forge_pull_requests::Column::Number.eq(number))
        .one(db)
        .await?;
    Ok(row.as_ref().and_then(row_head_repo))
}

pub(super) fn row_head_repo(row: &forge_pull_requests::Model) -> Option<HeadRepo> {
    Some(HeadRepo {
        owner: row.head_repo_owner.clone()?,
        name: row.head_repo_name.clone()?,
    })
}

/// 手で PR をタスクにリンクする（§8）。PR 行が無ければ `state = unknown` で作り、`source = manual` の行を
/// UPSERT する。PR 行の中身をホストの現在に合わせるのは呼び出し側（先に `apply_pull_request` を通す）。
///
/// 履歴は自動リンクと同じ鍵で PR ↔ タスクにつき 1 回。`user_id` は操作者。PR 行の id を返す。
#[allow(clippy::too_many_arguments)]
pub async fn link_manually(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    html_url: &str,
    task_id: Uuid,
    closes: bool,
    user_id: Uuid,
) -> Result<Uuid, anyhow::Error> {
    let db = db.conn();
    let txn = db.begin().await?;
    lock_pull_request(&txn, project_id, repo, number).await?;
    let repository_id = super::repository::ensure(&txn, project_id, repo).await?;
    // 既存行は変えない（DO UPDATE は RETURNING で行を返させるためだけ）
    let row = txn
        .query_one_raw(Statement::from_sql_and_values(
            txn.get_database_backend(),
            "INSERT INTO forge_pull_requests (id, project_id, repository_id,
                                              number, title, author_handle, state, head_sha, html_url,
                                              merged_at, host_updated_at, merge_effects_processed_at,
                                              merge_effects_acknowledged_by, commits_complete,
                                              created_at, updated_at)
             VALUES ($1, $2, $3, $4, '', '', 'unknown', NULL, $5, NULL, NULL, NULL, NULL,
                     false, now(), now())
             ON CONFLICT (repository_id, number)
                 DO UPDATE SET updated_at = forge_pull_requests.updated_at
             RETURNING id, title, author_handle, state, html_url",
            [
                Uuid::new_v4().into(),
                project_id.into(),
                repository_id.into(),
                number.into(),
                html_url.into(),
            ],
        ))
        .await?
        .ok_or_else(|| anyhow::anyhow!("upsert forge pull request returned no row"))?;
    let pull_request_id: Uuid = row.try_get("", "id")?;

    txn.execute_raw(Statement::from_sql_and_values(
        txn.get_database_backend(),
        "INSERT INTO forge_pull_request_links (pull_request_id, task_id, closes, source, created_at)
         VALUES ($1, $2, $3, 'manual', now())
         ON CONFLICT (pull_request_id, task_id, source) DO UPDATE SET closes = EXCLUDED.closes",
        [pull_request_id.into(), task_id.into(), closes.into()],
    ))
    .await?;
    dispatch(
        &txn,
        &TaskEventContext {
            project_id,
            task_id,
            actor_id: Some(user_id),
            notify: true,
        },
        TaskEvent::PullRequestLinked {
            pull_request_id,
            activity: PullRequestActivity {
                host: repo.host.clone(),
                number,
                title: row.try_get("", "title")?,
                author_handle: row.try_get("", "author_handle")?,
                html_url: row.try_get("", "html_url")?,
                state: row.try_get("", "state")?,
                source: Some(LinkSource::Manual.to_value()),
            },
        },
    )
    .await?;
    txn.commit().await?;
    Ok(pull_request_id)
}

/// PR ↔ タスクのリンクを参照元によらずすべて外す（§8）。PR 行は残す。
/// 外す行が無ければ `false`。手の操作なので履歴は外すたびに 1 行積む。
/// `project_id` はタスクのプロジェクト。
pub async fn unlink(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task_id: Uuid,
    pull_request_id: Uuid,
    user_id: Uuid,
) -> Result<bool, anyhow::Error> {
    let db = db.conn();
    let txn = db.begin().await?;
    let Some(pull_request) = forge_pull_requests::Entity::find_by_id(pull_request_id)
        .one(&txn)
        .await?
    else {
        return Ok(false);
    };
    let deleted = forge_pull_request_links::Entity::delete_many()
        .filter(forge_pull_request_links::Column::PullRequestId.eq(pull_request_id))
        .filter(forge_pull_request_links::Column::TaskId.eq(task_id))
        .exec(&txn)
        .await?;
    if deleted.rows_affected == 0 {
        return Ok(false);
    }
    // 手で外したら役割の上書きも消す。残すと、自動リンクが戻ったときに前の上書きが生き返る。
    // PR イベントがリンクを消す経路（`apply_pull_request`）は上書きに触れないので、そちらでは残る
    forge_pull_request_roles::Entity::delete_many()
        .filter(forge_pull_request_roles::Column::PullRequestId.eq(pull_request_id))
        .filter(forge_pull_request_roles::Column::TaskId.eq(task_id))
        .exec(&txn)
        .await?;
    let host = super::repository::get(&txn, pull_request.repository_id)
        .await?
        .host;
    dispatch(
        &txn,
        &TaskEventContext {
            project_id,
            task_id,
            actor_id: Some(user_id),
            notify: true,
        },
        TaskEvent::PullRequestUnlinked(PullRequestRefActivity {
            host,
            number: pull_request.number,
            html_url: pull_request.html_url,
            pull_request_id,
        }),
    )
    .await?;
    txn.commit().await?;
    Ok(true)
}

/// PR の役割を手で上書きする。その PR とタスクのリンクが 1 行も無ければ何も書かずに `false`。
///
/// リンクの行を `FOR UPDATE` で掴んでから書くので、`unlink` とは直列になる（先に外されていれば
/// `false`、後から外されれば `unlink` が上書きも消す）。同時の上書きは後勝ち。
pub async fn set_role(
    db: &impl DbConn<Conn = DatabaseConnection>,
    task_id: Uuid,
    pull_request_id: Uuid,
    role: PullRequestRole,
    user_id: Uuid,
) -> Result<bool, anyhow::Error> {
    let db = db.conn();
    let txn = db.begin().await?;
    let links = txn
        .query_all_raw(Statement::from_sql_and_values(
            txn.get_database_backend(),
            "SELECT 1 FROM forge_pull_request_links
             WHERE pull_request_id = $1 AND task_id = $2
             FOR UPDATE",
            [pull_request_id.into(), task_id.into()],
        ))
        .await?;
    if links.is_empty() {
        return Ok(false);
    }
    txn.execute_raw(Statement::from_sql_and_values(
        txn.get_database_backend(),
        "INSERT INTO forge_pull_request_roles (pull_request_id, task_id, role, set_by, created_at, updated_at)
         VALUES ($1, $2, $3, $4, now(), now())
         ON CONFLICT (pull_request_id, task_id) DO UPDATE SET
             role = EXCLUDED.role, set_by = EXCLUDED.set_by, updated_at = now()",
        [
            pull_request_id.into(),
            task_id.into(),
            role.as_str().into(),
            user_id.into(),
        ],
    ))
    .await?;
    txn.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_is_in_repo_only_for_the_same_owner_and_name() {
        let repo = ForgeRepo {
            host: "github".into(),
            host_url: "https://github.com".into(),
            repo_owner: "acme".into(),
            repo_name: "backend".into(),
        };
        let head = |owner: &str, name: &str| HeadRepo {
            owner: owner.into(),
            name: name.into(),
        };
        assert!(head_is_in_repo(Some(&head("acme", "backend")), &repo));
        assert!(head_is_in_repo(Some(&head("Acme", "Backend")), &repo));
        assert!(!head_is_in_repo(Some(&head("outsider", "backend")), &repo));
        assert!(!head_is_in_repo(Some(&head("acme", "backend-fork")), &repo));
        assert!(!head_is_in_repo(None, &repo));
    }

    #[test]
    fn pull_request_role_prefers_the_override_then_closes_then_the_title_tail() {
        use PullRequestRole::{Implementation, Mention};
        let s = |sources: &[&str]| sources.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        for (name, title, sources, closes, overridden, expected) in [
            (
                "上書きが実装",
                "x",
                s(&["body"]),
                false,
                Some(Implementation),
                Implementation,
            ),
            (
                "上書きが言及（自動は実装）",
                "feat: x (TASK-7)",
                s(&["title"]),
                true,
                Some(Mention),
                Mention,
            ),
            (
                "クローズキーワード",
                "x",
                s(&["body"]),
                true,
                None,
                Implementation,
            ),
            (
                "題の末尾",
                "feat: x (TASK-7)",
                s(&["title"]),
                false,
                None,
                Implementation,
            ),
            (
                "題の末尾（キーは小文字）",
                "feat: x (task-7)",
                s(&["title"]),
                false,
                None,
                Implementation,
            ),
            (
                "題の途中",
                "TASK-7 を直す",
                s(&["title"]),
                false,
                None,
                Mention,
            ),
            ("ブランチ名だけ", "x", s(&["branch"]), false, None, Mention),
            (
                "末尾が別のキー",
                "TASK-7 x (ENG-7)",
                s(&["title"]),
                false,
                None,
                Mention,
            ),
            (
                "末尾が別の番号",
                "TASK-7 x (TASK-70)",
                s(&["title"]),
                false,
                None,
                Mention,
            ),
            (
                "題の行が無い",
                "feat: x (TASK-7)",
                s(&["body"]),
                false,
                None,
                Mention,
            ),
        ] {
            assert_eq!(
                pull_request_role(title, &sources, closes, "TASK", 7, overridden),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn role_round_trips_through_its_wire_name() {
        for role in [PullRequestRole::Implementation, PullRequestRole::Mention] {
            assert_eq!(PullRequestRole::parse(role.as_str()), Some(role));
        }
        assert_eq!(PullRequestRole::parse("x"), None);
        assert_eq!(PullRequestRole::parse(""), None);
    }
}
