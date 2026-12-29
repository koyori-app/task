//! GitHub Issue ↔ タスクの双方向同期。
//!
//! 反映（[`apply_issue`]）と書き戻し（[`push_task`]）はホストを問わず、Forgejo の同期
//! （`crate::forgejo::sync`）もここを通る。リンク表は名前が GitHub のままで、ホストは
//! リンクを作った連携行から決める。
//!
//! 同期するのは「タイトル・本文・開閉状態」の 3 つだけ。両方向で同じ 3 つ組から
//! ハッシュを取り、直前に同期した内容と一致するなら書き込みを止める。これで
//! 「書き戻し → GitHub の webhook → 取り込み → 書き戻し …」のループが止まる。
//!
//! さらに Issue の `updated_at` をリンク行に持ち、それ以前のイベントは適用しない
//! （遅延・再送された古い webhook が新しい内容を巻き戻すのを防ぐ）。

use reqwest::Client;
use sea_orm::sea_query::{Expr, LockType};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, QueryFilter, QuerySelect, Statement, TransactionTrait,
    prelude::Uuid,
};
use sha2::{Digest, Sha256};

use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use crate::forge::integration::{self, GITHUB_HOST, GithubIntegration, Integration};
use common::settings::{GithubAppSettings, Settings};
use entity::{github_issue_links, project_statuses, tasks};
use payload::task_activities::IssueActivity;

use super::client::github_app;
use super::issues::{self, GithubIssue, PER_PAGE};

/// GitHub と タスクの間で突き合わせる内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedContent {
    pub title: String,
    pub body: String,
    pub closed: bool,
}

impl SyncedContent {
    pub fn from_issue(issue: &GithubIssue) -> Self {
        Self {
            title: issue.title.clone(),
            body: issue.body.clone().unwrap_or_default(),
            closed: issue.is_closed(),
        }
    }

    pub fn from_task(task: &tasks::Model, is_done_state: bool) -> Self {
        Self {
            title: task.title.clone(),
            body: task.description.clone().unwrap_or_default(),
            closed: is_done_state,
        }
    }

    /// 同期済み判定に使うハッシュ。両方向で同じ値になるよう、正規化した 3 つ組から取る。
    /// `github_issue_links.github_state` に控える値。ハッシュと同じ同期の時点の開閉状態
    pub fn github_state(&self) -> entity::github_issue_links::IssueState {
        use entity::github_issue_links::IssueState;
        if self.closed {
            IssueState::Closed
        } else {
            IssueState::Open
        }
    }

    pub fn hash(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.title.as_bytes());
        hasher.update([0]);
        hasher.update(self.body.as_bytes());
        hasher.update([0]);
        hasher.update([u8::from(self.closed)]);
        hex::encode(hasher.finalize())
    }

    /// 本文だけのハッシュ。開閉や題だけの変更で、説明文を触らないと決めるのに使う。
    pub fn body_hash(&self) -> String {
        hex::encode(Sha256::digest(self.body.as_bytes()))
    }
}

/// 空本文はタスク側では NULL として持つ（GitHub の `null` と `""` を同一視する）。
fn description_of(body: &str) -> Option<String> {
    (!body.is_empty()).then(|| body.to_string())
}

/// インストールアクセストークンを取り直す。
/// DB に保存したトークンは 1 時間で失効するため、ジョブ側では常に取り直す。
pub async fn installation_token(
    http: &Client,
    settings: &GithubAppSettings,
    installation_id: i64,
) -> Result<String, anyhow::Error> {
    Ok(github_app(http, settings)
        .installation_access_token(installation_id)
        .await?
        .token)
}

async fn require_integration(
    db: &DatabaseConnection,
    project_id: Uuid,
) -> Result<GithubIntegration, anyhow::Error> {
    crate::forge::integration::find_github_for_project(db, project_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project {project_id} has no github integration"))
}

/// Issue の開閉状態に対応するステータスを、タスク行より先に `FOR KEY SHARE` で取る。
/// closed は既定の完了ステータス、open は既定ステータス。無ければ `None`（要るときだけ [`missing_status`]）
async fn lock_resolved_status<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
    closed: bool,
) -> Result<Option<project_statuses::Model>, sea_orm::DbErr> {
    if closed {
        crate::statuses::lock_default_done_status(txn, project_id).await
    } else {
        crate::statuses::lock_default_status(txn, project_id).await
    }
}

fn missing_status(project_id: Uuid, closed: bool) -> anyhow::Error {
    anyhow::anyhow!(
        "project {project_id} has no {} status",
        if closed { "done" } else { "default" }
    )
}

/// ホストから読んだ Issue 1 件（PR は含めない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueUpdate {
    pub number: i32,
    pub content: SyncedContent,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl From<&GithubIssue> for IssueUpdate {
    fn from(issue: &GithubIssue) -> Self {
        Self {
            number: issue.number,
            content: SyncedContent::from_issue(issue),
            updated_at: issue.updated_at,
        }
    }
}

/// Issue 1 件をタスクへ反映する（リンク済みなら更新、未リンクなら作成）。
///
/// - `integration` の行を同じトランザクションで共有ロックし、行がもう無ければ（解除・
///   繋ぎ直し・別ホストへの切り替えの後）何も書かない（`integration::hold_generation`）。
///   リンクの表はホスト共通なので、古い連携の結果が新しい連携のリンクを書き換えないようにする
/// - 続けて Issue のロック（[`lock_issue`]）を取り、同じ Issue の書き戻しの完了を待つ。書き戻しの
///   `PATCH` の後・リンクの更新の前に取った写しで、`PATCH` の間に保存し直したタスクを上書きしない
/// - Issue の `updated_at` が最後に適用した時刻以前なら何もしない（古いイベントの巻き戻し防止）
///
/// ロックの外で取った内容（GitHub の配信・取り込みの一覧）はこちらを通す。
pub async fn apply_issue(
    db: &DatabaseConnection,
    integration: &Integration,
    issue: &IssueUpdate,
) -> Result<(), anyhow::Error> {
    let txn = db.begin().await?;
    if !integration::hold_generation(&txn, Some(integration.id())).await? {
        txn.rollback().await?;
        return Ok(());
    }
    lock_issue(&txn, integration.id(), issue.number).await?;
    apply_issue_in(&txn, integration, issue, Freshness::Snapshot).await?;
    txn.commit().await?;
    Ok(())
}

/// 反映する Issue の内容が、ほかの経路と比べてどれだけ新しいか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// ロックの外で取った写し。水位（`updated_at`）以前なら捨てる
    Snapshot,
    /// Issue のロック（[`lock_issue`]）の中で取り直した今の内容。水位と比べずに採る
    Current,
}

/// 同じ Issue の「取り直し → 反映」と「書き戻し → リンクの更新」を 1 件ずつにする
/// トランザクションのロック。連携行の共有ロック（`hold_generation`）の後に取る。
/// リンクの行ロックと違い、外部の HTTP の間も持ってタスクの保存を待たせないために advisory にする
pub async fn lock_issue(
    txn: &DatabaseTransaction,
    integration_id: Uuid,
    number: i32,
) -> Result<(), sea_orm::DbErr> {
    txn.execute_raw(Statement::from_sql_and_values(
        txn.get_database_backend(),
        "SELECT pg_advisory_xact_lock(hashtext($1))",
        [format!("forge_issue:{integration_id}:{number}").into()],
    ))
    .await?;
    Ok(())
}

/// [`apply_issue`] の本体。連携行の確認は呼び出し側が同じトランザクションで済ませておく。
///
/// - 移す先のステータス行（KEY SHARE）→ タスク行 → リンク行の順に行ロックして並行適用を直列化する
/// - `Snapshot` なら、Issue の `updated_at` が最後に適用した時刻以前のものを捨てる
/// - 直前に同期した内容と同じなら、内容は触らず時刻と版だけ進める
/// - Issue の本文が変わっていなければ（開閉・題だけの変更）、説明文と版は触らない。メンションの印を
///   守るため。書き戻しに失敗した説明文が残るときは、失敗の控えも残す
/// - 水位は後退させない
pub async fn apply_issue_in(
    txn: &DatabaseTransaction,
    integration: &Integration,
    issue: &IssueUpdate,
    freshness: Freshness,
) -> Result<(), anyhow::Error> {
    let project_id = integration.project_id();
    let content = &issue.content;
    let hash = content.hash();
    let body_hash = content.body_hash();

    // ロック順は「タスク行 → リンク行」（ステータスの分類の変更と同じ）。リンクはロックせずに引き、
    // タスク行を取ってから読み直す。同じ Issue の反映と作成は `lock_issue` が直列にし、
    // 連携の解除は `hold_generation` が止めるので、ロックせずに引いても二重には作らない
    let found = github_issue_links::Entity::find()
        .filter(github_issue_links::Column::ProjectId.eq(project_id))
        .filter(github_issue_links::Column::GithubNumber.eq(issue.number))
        .one(txn)
        .await?;
    // 移す先はタスク行より先に取る（ステータスの分類の変更と同じ向き）。ステータスを変えないときは使わない
    let resolved = lock_resolved_status(txn, project_id, content.closed).await?;
    let link = match found {
        Some(found) => {
            tasks::Entity::find_by_id(found.task_id)
                .lock(LockType::NoKeyUpdate)
                .one(txn)
                .await?
                .ok_or_else(|| anyhow::anyhow!("linked task {} is gone", found.task_id))?;
            // 読み直せなければエラーにして、ジョブの再試行に任せる
            Some(
                github_issue_links::Entity::find_by_id(found.id)
                    .lock(LockType::Update)
                    .one(txn)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("issue link {} is gone", found.id))?,
            )
        }
        None => None,
    };

    let (task_id, imported) = if let Some(link) = link {
        let watermark = link.github_updated_at.with_timezone(&chrono::Utc);
        if freshness == Freshness::Snapshot && issue.updated_at <= watermark {
            // すでに新しい内容を適用済み。遅延・再送された古いイベントは捨てる。
            // GitHub の updated_at は秒精度なので、書き戻しと同じ秒に起きた対向編集も
            // ここで落ちる。受理する側（`<`）に倒すと、今度は書き戻し前の編集を拾って
            // 巻き戻すため、取りこぼす側に倒している。
            return Ok(());
        }
        let updated_at = issue.updated_at.max(watermark);
        if link.synced_hash == hash {
            let mut link_active: github_issue_links::ActiveModel = link.into();
            link_active.github_updated_at = Set(updated_at.into());
            // 列追加前に同期した行（unknown）も、ここで埋まる
            link_active.github_state = Set(content.github_state());
            link_active.synced_body_hash = Set(Some(body_hash));
            link_active.last_synced_at = Set(Some(chrono::Utc::now().into()));
            // 内容は変わっていなくても版は進める。ここを据え置くと、書き戻し中の
            // push_task が「自分が読んだときのまま」と判断して条件付き更新を通し、
            // ここで進めた github_updated_at を PATCH 時点の時刻へ後退させてしまう。
            link_active.updated_at = Set(chrono::Utc::now().into());
            link_active.update(txn).await?;
            return Ok(());
        }
        // 説明文は行ロックの下で読む。読んだ後に利用者が書き換えて版を消すと、古い本文を
        // 版に補完し直してしまう（削除した版が復活する）。行は上で取ってあるので読み直すだけ
        let task = tasks::Entity::find_by_id(link.task_id)
            .one(txn)
            .await?
            .ok_or_else(|| anyhow::anyhow!("linked task {} is gone", link.task_id))?;
        // Issue のタイトル・本文編集では、タスク固有のワークフロー状態を保持する。
        // 開閉状態が実際に変わったときだけ、対応するステータスへ移動させる。
        let current_status = project_statuses::Entity::find_by_id(task.status_id)
            .one(txn)
            .await?;
        let was_done = current_status.as_ref().is_some_and(|s| s.is_done());
        let target = match current_status {
            Some(status) if status.is_done() == content.closed => status,
            _ => resolved.ok_or_else(|| missing_status(project_id, content.closed))?,
        };
        // 完了から未完了へ戻すときは、担当者ごとの完了も消す（close 側は止めない）。
        // 既定のステータスが完了の区分なら完了のまま移るので消さない
        let reopened = was_done && !target.is_done();
        // 完了済みのまま再同期されたときに完了日時を上書きしない。
        let completed_at = task.completed_at;

        // 印を名前に直した字（GitLab は整えた字も）が Issue の本文と同じなら、説明文は揃っている。
        // ハッシュの一致だけのときは、Issue の本文が動いていないだけで、揃っているとは限らない
        let (plain, outgoing) = outgoing_content(txn, integration, &task, was_done).await?;
        let same_text = outgoing.body == content.body || plain.body == content.body;
        let keep_description = same_text || issue_body_unchanged(&link, content, &outgoing.title);

        let linked_task_id = task.id;
        let before_description = task.description.clone();
        let before_at = task.updated_at;
        let after_description = description_of(&content.body);
        let mut active: tasks::ActiveModel = task.into();
        active.title = Set(content.title.clone());
        if !keep_description {
            active.description = Set(after_description.clone());
        }
        active.status_id = Set(target.id);
        active.completed_at = Set(crate::statuses::completed_at_in(&target, completed_at));
        let auto_progress =
            !was_done && target.is_done() && crate::task_progress::enabled(txn, project_id).await?;
        crate::task_progress::apply(
            &mut active,
            Some((was_done, target.is_done())),
            auto_progress,
            None,
        );
        active.updated_at = Set(chrono::Utc::now().into());
        active.update(txn).await?;
        if !keep_description {
            crate::task_description_revisions::record(
                txn,
                linked_task_id,
                before_description.as_deref(),
                before_at,
                after_description.as_deref(),
                None,
            )
            .await?;
        }
        // ロック順は「タスク行 → 担当者行」。担当者の削除・取り消しがこの順で取るので、
        // 担当者行の更新はタスク行の更新より後に置く（逆順だとデッドロックする）
        if reopened {
            crate::task_completion::reset_assignee_completions(txn, linked_task_id).await?;
        }

        let task_id = link.task_id;
        let mut link_active: github_issue_links::ActiveModel = link.into();
        link_active.synced_hash = Set(hash);
        link_active.synced_body_hash = Set(Some(body_hash));
        if same_text || !keep_description {
            link_active.push_failed_at = Set(None);
            link_active.push_failure_status = Set(None);
        }
        link_active.github_updated_at = Set(updated_at.into());
        link_active.github_state = Set(content.github_state());
        link_active.last_synced_at = Set(Some(chrono::Utc::now().into()));
        link_active.updated_at = Set(chrono::Utc::now().into());
        link_active.update(txn).await?;
        (task_id, false)
    } else {
        let status = resolved.ok_or_else(|| missing_status(project_id, content.closed))?;
        let seq_id = crate::tasks::next_seq_id(txn, project_id).await?;
        let now = chrono::Utc::now();
        let mut active = tasks::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(project_id),
            seq_id: Set(seq_id),
            title: Set(content.title.clone()),
            description: Set(description_of(&content.body)),
            status_id: Set(status.id),
            priority: Set(tasks::TaskPriority::Medium),
            progress_pct: Set(0),
            progress_before_done: Set(None),
            parent_task_id: Set(None),
            milestone_id: Set(None),
            sprint_id: Set(None),
            soft_deadline: Set(None),
            hard_deadline: Set(None),
            planned_start_on: Set(None),
            require_all_assignees_done: Set(false),
            task_type_id: Set(None),
            members_only: Set(false),
            created_via: Set(Some(tasks::TaskCreatedVia::IssueSync)),
            estimated_minutes: Set(None),
            is_archived: Set(false),
            created_by: Set(integration.created_by()),
            created_at: Set(now.into()),
            updated_at: Set(now.into()),
            completed_at: Set(status.is_done().then(|| now.into())),
            deleted_at: Set(None),
        };
        let auto_progress =
            status.is_done() && crate::task_progress::enabled(txn, project_id).await?;
        crate::task_progress::apply(
            &mut active,
            Some((false, status.is_done())),
            auto_progress,
            None,
        );
        let task = active.insert(txn).await?;

        github_issue_links::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(project_id),
            integration_id: Set(integration.id()),
            task_id: Set(task.id),
            github_number: Set(issue.number),
            synced_hash: Set(hash),
            github_updated_at: Set(issue.updated_at.into()),
            pending_push: Set(false),
            updated_at: Set(now.into()),
            github_state: Set(content.github_state()),
            last_synced_at: Set(Some(now.into())),
            push_failed_at: Set(None),
            push_failure_status: Set(None),
            synced_body_hash: Set(Some(body_hash)),
        }
        .insert(txn)
        .await?;
        (task.id, true)
    };

    let activity = IssueActivity {
        repo_owner: integration.repo_owner().to_string(),
        repo_name: integration.repo_name().to_string(),
        issue_number: issue.number,
        // `host` の無い履歴は GitHub として読む（この欄を足す前の行と同じ形のまま）
        host: (integration.host() != GITHUB_HOST).then(|| integration.host().to_string()),
    };
    dispatch(
        txn,
        &TaskEventContext {
            project_id,
            task_id,
            actor_id: None,
            notify: true,
        },
        if imported {
            TaskEvent::IssueImported(activity)
        } else {
            TaskEvent::IssueSynced(activity)
        },
    )
    .await?;

    Ok(())
}

/// webhook の `issues` イベントで反映する action。
/// `deleted` は含めない（消えた Issue をタスクとして復活させないため）。
const SYNCED_ACTIONS: [&str; 4] = ["opened", "edited", "closed", "reopened"];

/// webhook の `issues` イベントをタスクへ反映する。反映したら `true`。
pub async fn apply_issue_event(
    db: &DatabaseConnection,
    project_id: Uuid,
    payload: &serde_json::Value,
) -> Result<bool, anyhow::Error> {
    let action = payload.get("action").and_then(|a| a.as_str()).unwrap_or("");
    if !SYNCED_ACTIONS.contains(&action) {
        return Ok(false);
    }
    let Some(raw_issue) = payload.get("issue") else {
        return Ok(false);
    };
    let issue: GithubIssue = serde_json::from_value(raw_issue.clone())?;
    if issue.is_pull_request() {
        return Ok(false);
    }
    let integration = Integration::Github(require_integration(db, project_id).await?);
    apply_issue(db, &integration, &IssueUpdate::from(&issue)).await?;
    Ok(true)
}

/// リポジトリの Issue を全件取り込む。すでに取り込み済みのものは内容が変わっていなければ触らない。
pub async fn import_project(
    db: &DatabaseConnection,
    http: &Client,
    settings: &GithubAppSettings,
    project_id: Uuid,
) -> Result<usize, anyhow::Error> {
    let row = require_integration(db, project_id).await?;
    let token = installation_token(http, settings, row.installation_id).await?;
    let integration = Integration::Github(row);

    let mut imported = 0usize;
    let mut page = 1u32;
    loop {
        let batch = issues::list_issues(
            http,
            &token,
            integration.repo_owner(),
            integration.repo_name(),
            page,
        )
        .await?;
        let fetched = batch.len() as u32;

        for issue in batch.iter().filter(|i| !i.is_pull_request()) {
            apply_issue(db, &integration, &IssueUpdate::from(issue)).await?;
            imported += 1;
        }

        if fetched < PER_PAGE {
            break;
        }
        page += 1;
    }
    Ok(imported)
}

/// 書き戻し待ちラベルの付いたタスク ID 一覧（ジョブ登録失敗の取りこぼしを掃くスイープ用）。
pub async fn find_pending_push_tasks(db: &DatabaseConnection) -> Result<Vec<Uuid>, sea_orm::DbErr> {
    Ok(github_issue_links::Entity::find()
        .filter(github_issue_links::Column::PendingPush.eq(true))
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.task_id)
        .collect())
}

/// 届いた本文が、直前に同期した本文と同じか。
///
/// 列を足す前の行は、観測できる題（届いた題、タスクの今の題）と開閉の両方で `synced_hash` を
/// 再現できれば同じとする。一致すれば本文は必ず同じである。両方の題が変わっていると当たらない
fn issue_body_unchanged(
    link: &github_issue_links::Model,
    incoming: &SyncedContent,
    task_title: &str,
) -> bool {
    if let Some(synced) = link.synced_body_hash.as_deref() {
        return synced == incoming.body_hash();
    }
    [incoming.title.as_str(), task_title]
        .into_iter()
        .any(|title| {
            [false, true].into_iter().any(|closed| {
                let before = SyncedContent {
                    title: title.to_owned(),
                    body: incoming.body.clone(),
                    closed,
                };
                before.hash() == link.synced_hash
            })
        })
}

/// 書き戻しで送る内容。（整える前の内容, ホストが持つ形の内容）を返す。
/// 反映で「説明文は揃っている」と判定するのにも同じ字を使う
async fn outgoing_content<C: ConnectionTrait>(
    db: &C,
    integration: &Integration,
    task: &tasks::Model,
    closed: bool,
) -> Result<(SyncedContent, SyncedContent), anyhow::Error> {
    let mut content = SyncedContent::from_task(task, closed);
    // 説明文のメンションの印（`<@利用者ID>`）は GitHub では読めぬ id になるので、
    // 他の外へ出る口と同じく `@今の名` に戻してから書き戻す
    content.body = crate::mentions::plain_body(db, task.project_id, &content.body)
        .await
        .map_err(|e| anyhow::anyhow!("resolving mentions for task {}: {e:?}", task.id))?;
    // GitLab は受け取った字を整えて持つ。送る字と控える字をその形にしないと、跳ね返りが
    // 相手の編集に見えて、送信中に保存したタスクを上書きする
    let stored = match integration {
        Integration::Gitlab(_) => crate::gitlab::sync::as_stored(&content),
        Integration::Github(_) | Integration::Forgejo(_) => content.clone(),
    };
    Ok((content, stored))
}

/// 書き戻し要求を下ろす理由
enum PushSettled {
    /// 送るものが無い。前の失敗の控えも消す
    Clean,
    /// 直らない失敗。ホストの HTTP 状態コード（書く前にやめたときは `None`）を控える
    Failed(Option<u16>),
}

/// 書き戻し要求（`pending_push`）を下ろし、同じ更新で失敗を控える（か消す）。読み取った後に
/// 版が進んでいれば（新しい要求が立っていれば）どちらも触らない。
async fn clear_pending_push<C: ConnectionTrait>(
    db: &C,
    link: &github_issue_links::Model,
    settled: PushSettled,
) -> Result<(), sea_orm::DbErr> {
    let (failed_at, status) = match settled {
        PushSettled::Clean => (None, None),
        PushSettled::Failed(status) => (Some(chrono::Utc::now()), status.map(i32::from)),
    };
    github_issue_links::Entity::update_many()
        .col_expr(github_issue_links::Column::PendingPush, Expr::value(false))
        .col_expr(
            github_issue_links::Column::PushFailedAt,
            Expr::value(failed_at),
        )
        .col_expr(
            github_issue_links::Column::PushFailureStatus,
            Expr::value(status),
        )
        .col_expr(
            github_issue_links::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(github_issue_links::Column::Id.eq(link.id))
        .filter(github_issue_links::Column::UpdatedAt.eq(link.updated_at))
        .exec(db)
        .await?;
    Ok(())
}

/// タスク側の変更を、リンクを作った連携のホストの Issue へ書き戻す。リンクが無いタスクは対象外。
///
/// 1 つのトランザクションで、連携行の共有ロック → Issue のロック（[`lock_issue`]）→ 読み直し →
/// `PATCH` → リンクの条件付き更新を行う。解除・繋ぎ直しが先に確定していれば書かず、書き戻しが
/// 先なら解除はこのコミットを待つ。同じ Issue の取り直しのジョブも、書き戻しの完了を待つ。
/// タスクの保存（リンク行の `pending_push`）は待たせない。
/// 直らない失敗では要求を下ろして失敗をリンクに控え、書き戻しの成功で控えを消す
pub async fn push_task(
    db: &DatabaseConnection,
    http: &Client,
    settings: &Settings,
    task_id: Uuid,
) -> Result<(), anyhow::Error> {
    let Some(link) = github_issue_links::Entity::find()
        .filter(github_issue_links::Column::TaskId.eq(task_id))
        .one(db)
        .await?
    else {
        return Ok(());
    };

    let txn = db.begin().await?;
    if !integration::hold_generation(&txn, Some(link.integration_id)).await? {
        tracing::warn!(%task_id, "issue link outlived its integration; skipping push");
        return Ok(());
    }
    lock_issue(&txn, link.integration_id, link.github_number).await?;

    // ロックを待つ間に反映・書き戻しが進んでいるので、ここから読み直す
    let Some(link) = github_issue_links::Entity::find_by_id(link.id)
        .one(&txn)
        .await?
    else {
        return Ok(());
    };
    // 要求は積む全ての経路で同じトランザクションで立つ。下りていれば、先のジョブが書いたか、
    // 直らない失敗でやめた後である（同じ内容を送り直すとまた拒まれる）
    if !link.pending_push {
        return Ok(());
    }
    let Some(task) = tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::DeletedAt.is_null())
        .one(&txn)
        .await?
    else {
        // 削除したタスクは戻らない。要求を残すと、スイープが 5 分ごとに積み直し続ける
        clear_pending_push(&txn, &link, PushSettled::Clean).await?;
        txn.commit().await?;
        return Ok(());
    };

    let status = project_statuses::Entity::find_by_id(task.status_id)
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("task {task_id} points at a missing status"))?;

    let Some(integration) = integration::find_for_project(&txn, link.project_id)
        .await?
        .filter(|row| row.id() == link.integration_id)
    else {
        // リンクの連携とプロジェクトの連携が違う。どちらの列も後から変わらないので解けない
        clear_pending_push(&txn, &link, PushSettled::Clean).await?;
        txn.commit().await?;
        return Ok(());
    };

    let (task_content, content) =
        outgoing_content(&txn, &integration, &task, status.is_done()).await?;
    let hash = content.hash();
    // 相手から読んだままのタスク（改行が CRLF など）は、整える前の字で一致する
    if link.synced_hash == hash || link.synced_hash == task_content.hash() {
        clear_pending_push(&txn, &link, PushSettled::Clean).await?;
        txn.commit().await?;
        return Ok(());
    }

    let github_updated_at = match &integration {
        Integration::Github(row) => {
            let Some(github) = settings.github_app.as_ref() else {
                tracing::warn!(%task_id, "github app is not configured; skipping issue push");
                return Ok(());
            };
            let token = installation_token(http, github, row.installation_id).await?;
            match issues::update_issue(
                http,
                &token,
                &row.repo_owner,
                &row.repo_name,
                link.github_number,
                &content,
            )
            .await?
            {
                issues::Pushed::At(updated_at) => updated_at,
                issues::Pushed::Rejected(status) => {
                    // Issue が消えた・リポジトリが読み取り専用・本文が長すぎるなど。
                    // 再試行しても直らないので要求を下ろす
                    tracing::warn!(
                        project_id = %link.project_id,
                        %task_id,
                        status,
                        "github rejected the issue push; dropping the pending push"
                    );
                    clear_pending_push(&txn, &link, PushSettled::Failed(Some(status))).await?;
                    txn.commit().await?;
                    return Ok(());
                }
            }
        }
        Integration::Forgejo(row) => {
            let Some(forgejo) = settings.forgejo.as_ref() else {
                tracing::warn!(%task_id, "forgejo is not configured; skipping issue push");
                return Ok(());
            };
            match crate::forgejo::sync::edit_issue(forgejo, row, link.github_number, &content)
                .await?
            {
                crate::forgejo::sync::Pushed::At(updated_at) => updated_at,
                crate::forgejo::sync::Pushed::Rejected(status) => {
                    // Bot の権限が外された・Issue が消えた。再試行しても直らないので要求を下ろす
                    tracing::warn!(
                        project_id = %link.project_id,
                        %task_id,
                        status,
                        "forgejo rejected the issue push; dropping the pending push"
                    );
                    clear_pending_push(&txn, &link, PushSettled::Failed(Some(status))).await?;
                    txn.commit().await?;
                    return Ok(());
                }
            }
        }
        Integration::Gitlab(row) => {
            let Some(gitlab) = settings.gitlab.as_ref() else {
                tracing::warn!(%task_id, "gitlab is not configured; skipping issue push");
                return Ok(());
            };
            use crate::gitlab::sync::Pushed;
            match crate::gitlab::sync::edit_issue(gitlab, row, link.github_number, &content).await?
            {
                Pushed::At(updated_at) => updated_at,
                dropped @ (Pushed::Rejected(_) | Pushed::Withheld) => {
                    // 再試行しても書けないので要求を下ろす
                    tracing::warn!(
                        project_id = %link.project_id,
                        %task_id,
                        outcome = ?dropped,
                        "gitlab issue push was not written; dropping the pending push"
                    );
                    let status = match dropped {
                        Pushed::Rejected(status) => Some(status),
                        _ => None,
                    };
                    clear_pending_push(&txn, &link, PushSettled::Failed(status)).await?;
                    txn.commit().await?;
                    return Ok(());
                }
            }
        }
    };

    // github_updated_at は PATCH 後の時刻へ進める。ここを据え置くと、書き戻し前に
    // GitHub 側で起きた編集の webhook が遅れて届いたときに「新しいイベント」として
    // 受理され、いま書き戻した内容がその古い内容へ巻き戻る。
    //
    // ウォーターマークは後退させない。PATCH のレスポンスが読めなかったときは読み取り時の
    // 値のまま据え置き（その回だけ上の巻き戻しが起こりうる）、GitHub が古い値を返した
    // ときも max で弾く。
    let watermark = link.github_updated_at.with_timezone(&chrono::Utc);
    let watermark = github_updated_at.map_or(watermark, |pushed| pushed.max(watermark));

    // 自分が読み取った後に立った pending_push は消さない。条件付き更新に失敗した場合は
    // pending_push を残し、スイープが最新状態を再度書き戻せるようにする。
    let recorded = github_issue_links::Entity::update_many()
        .col_expr(
            github_issue_links::Column::SyncedHash,
            Expr::value(hash.clone()),
        )
        .col_expr(
            github_issue_links::Column::SyncedBodyHash,
            Expr::value(content.body_hash()),
        )
        .col_expr(
            github_issue_links::Column::PushFailedAt,
            Expr::value(None::<chrono::DateTime<chrono::Utc>>),
        )
        .col_expr(
            github_issue_links::Column::PushFailureStatus,
            Expr::value(None::<i32>),
        )
        // 書き戻した開閉状態がそのまま GitHub 側の状態になる。跳ね返りの webhook は
        // ウォーターマークで捨てられるので、ここで控えないと古い状態が残る
        .col_expr(
            github_issue_links::Column::GithubState,
            Expr::value(content.github_state()),
        )
        .col_expr(github_issue_links::Column::PendingPush, Expr::value(false))
        .col_expr(
            github_issue_links::Column::GithubUpdatedAt,
            Expr::value(watermark),
        )
        // 版（updated_at）と違い、GitHub と実際に揃えたときだけ進める
        .col_expr(
            github_issue_links::Column::LastSyncedAt,
            Expr::value(chrono::Utc::now()),
        )
        .col_expr(
            github_issue_links::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(github_issue_links::Column::Id.eq(link.id))
        .filter(github_issue_links::Column::UpdatedAt.eq(link.updated_at))
        .exec(&txn)
        .await?;
    if recorded.rows_affected == 0 {
        // PATCH の間に保存されて版が進んだ。要求は残し、送った内容だけを控える。控えないと、
        // 跳ね返り（取り直し・配信）が送った内容を対向の編集としてタスクへ書き、その保存を消す。
        // 反映が割り込んでいれば（控えの内容か時刻が動いていれば）触らない
        github_issue_links::Entity::update_many()
            .col_expr(github_issue_links::Column::SyncedHash, Expr::value(hash))
            .col_expr(
                github_issue_links::Column::SyncedBodyHash,
                Expr::value(content.body_hash()),
            )
            .col_expr(
                github_issue_links::Column::PushFailedAt,
                Expr::value(None::<chrono::DateTime<chrono::Utc>>),
            )
            .col_expr(
                github_issue_links::Column::PushFailureStatus,
                Expr::value(None::<i32>),
            )
            .col_expr(
                github_issue_links::Column::GithubState,
                Expr::value(content.github_state()),
            )
            .col_expr(
                github_issue_links::Column::GithubUpdatedAt,
                Expr::value(watermark),
            )
            .col_expr(
                github_issue_links::Column::LastSyncedAt,
                Expr::value(chrono::Utc::now()),
            )
            .col_expr(
                github_issue_links::Column::UpdatedAt,
                Expr::value(chrono::Utc::now()),
            )
            .filter(github_issue_links::Column::Id.eq(link.id))
            .filter(github_issue_links::Column::SyncedHash.eq(link.synced_hash.clone()))
            .filter(github_issue_links::Column::GithubUpdatedAt.eq(link.github_updated_at))
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(title: &str, body: &str, closed: bool) -> SyncedContent {
        SyncedContent {
            title: title.to_string(),
            body: body.to_string(),
            closed,
        }
    }

    #[test]
    fn same_content_from_both_sides_hashes_equal() {
        let issue: GithubIssue = serde_json::from_value(serde_json::json!({
            "number": 1, "title": "ログインが落ちる", "body": "手順:", "state": "closed",
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        let from_github = SyncedContent::from_issue(&issue);
        let from_task = content("ログインが落ちる", "手順:", true);
        assert_eq!(from_github.hash(), from_task.hash());
    }

    #[test]
    fn null_body_and_empty_body_hash_equal() {
        let issue: GithubIssue = serde_json::from_value(serde_json::json!({
            "number": 1, "title": "t", "body": null, "state": "open",
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(
            SyncedContent::from_issue(&issue).hash(),
            content("t", "", false).hash()
        );
    }

    #[test]
    fn each_field_changes_the_hash() {
        let base = content("t", "b", false);
        assert_ne!(base.hash(), content("t2", "b", false).hash());
        assert_ne!(base.hash(), content("t", "b2", false).hash());
        assert_ne!(base.hash(), content("t", "b", true).hash());
    }

    #[test]
    fn body_hash_depends_only_on_the_body() {
        let base = content("t", "b", false);
        assert_eq!(base.body_hash(), content("t2", "b", true).body_hash());
        assert_ne!(base.body_hash(), content("t", "b2", false).body_hash());
    }

    #[test]
    fn issue_body_unchanged_tries_every_observable_title() {
        let now: sea_orm::prelude::DateTimeWithTimeZone = chrono::Utc::now().into();
        let link = |synced_body_hash: Option<String>| github_issue_links::Model {
            id: Uuid::nil(),
            project_id: Uuid::nil(),
            integration_id: Uuid::nil(),
            task_id: Uuid::nil(),
            github_number: 1,
            github_updated_at: now,
            synced_hash: content("元の題", "本文", false).hash(),
            pending_push: false,
            updated_at: now,
            github_state: entity::github_issue_links::IssueState::Open,
            last_synced_at: None,
            push_failed_at: None,
            push_failure_status: None,
            synced_body_hash,
        };
        let old = link(None);
        // （届いた題, タスクの題, 変わっていないと分かるか）
        for (incoming, task_title, expected) in [
            ("元の題", "元の題", true),
            ("元の題", "タスクで直した題", true),
            ("Issue で直した題", "元の題", true),
            ("Issue で直した題", "タスクで直した題", false),
        ] {
            for closed in [false, true] {
                assert_eq!(
                    issue_body_unchanged(&old, &content(incoming, "本文", closed), task_title),
                    expected,
                    "{incoming} / {task_title} / {closed}"
                );
                assert!(!issue_body_unchanged(
                    &old,
                    &content(incoming, "直した本文", closed),
                    task_title
                ));
            }
        }

        // 列があれば、題によらず本文のハッシュだけで決める
        let new = link(Some(content("", "本文", false).body_hash()));
        assert!(issue_body_unchanged(&new, &content("x", "本文", true), "y"));
        assert!(!issue_body_unchanged(
            &new,
            &content("元の題", "直した本文", false),
            "元の題"
        ));
    }

    /// タイトルと本文の境界が無いと "ab" + "" と "a" + "b" が同じハッシュになる。
    #[test]
    fn field_boundaries_are_separated() {
        assert_ne!(
            content("ab", "", false).hash(),
            content("a", "b", false).hash()
        );
    }

    #[test]
    fn empty_body_becomes_null_description() {
        assert_eq!(description_of(""), None);
        assert_eq!(description_of("x"), Some("x".to_string()));
    }
}
