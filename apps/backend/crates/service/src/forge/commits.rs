//! push で届いたコミットをタスクへリンクし、アクティビティに積む
//! （docs/dev/features/tasks/github-tasks/webhook.md の `Push`）。
//!
//! 同じ push を再送・再試行で何度処理しても行が増えないよう、実体とリンクは UPSERT、
//! アクティビティは `dedupe_key` の UNIQUE で 1 回だけ積む。途中で失敗しても
//! 再試行で同じ状態に収束するので、コミットごとのトランザクションは張らない。
//!
//! push 内の参照はまとめて 1 回で解決し、コミットの実体はコミットとリンク先のプロジェクトの
//! 組ごとに 1 回だけ UPSERT する。作者の照合と表示の可否も同じ入力では 1 回だけ見る（TASK-628）。

use std::collections::{HashMap, HashSet};

use sea_orm::{ConnectionTrait, EntityTrait, Statement, prelude::Uuid};

use entity::projects;
use payload::task_activities::CommitActivity;

use super::events::{ForgeCommit, ForgeRepo};
use super::task_refs;
use crate::access::{is_shared_project_explicit_member, role_can_access_project};
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};

pub const COMMIT_LINKED_EVENT: &str = "forge_commit_linked";

/// `project_id` は webhook を受けた連携のプロジェクト。`KEY-N` はそのテナント内で解決する。
/// 作者がホスト上のログイン名で Task ユーザーに結べて、リンク先のプロジェクトに入れる人なら、
/// 履歴をそのユーザーの操作にする。
pub async fn apply_push<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &ForgeRepo,
    commits: &[ForgeCommit],
) -> Result<(), anyhow::Error> {
    // 連携ごとプロジェクトが消えていれば、キーを解決するテナントも決まらない
    let Some(project) = projects::Entity::find_by_id(project_id).one(db).await? else {
        return Ok(());
    };

    // push 内の参照をまとめて解決する（同じキーを含むコミットが並んでも照会は 1 回）。
    // 重ねるのは（キー, 番号）だけで、closes（クローズの語つきか）は見ない。そのため割り戻した
    // ResolvedTaskRef の closes はコミットごとの値ではなく、push の中で先に出た参照の値になる。
    // apply_push は closes を読まない前提。読むようにするなら、closes をコミットごとに持ち直すこと
    let refs_by_commit: Vec<Vec<task_refs::TaskRef>> = commits
        .iter()
        .map(|commit| {
            task_refs::extract_from_host(
                &commit.message,
                &format_args!(
                    "{}/{} commit {}",
                    repo.repo_owner, repo.repo_name, commit.sha
                ),
            )
        })
        .collect();
    let mut wanted: Vec<task_refs::TaskRef> = Vec::new();
    for task_ref in refs_by_commit.iter().flatten() {
        if !wanted
            .iter()
            .any(|w| w.key == task_ref.key && w.seq_id == task_ref.seq_id)
        {
            wanted.push(task_ref.clone());
        }
    }
    let mut resolved: HashMap<(String, i32), task_refs::ResolvedTaskRef> = HashMap::new();
    for target in task_refs::resolve(db, project.tenant_id, &wanted).await? {
        resolved.insert((target.key.clone(), target.seq_id), target);
    }

    // リポジトリの行は、リンク先のプロジェクトの id の昇順に先に作る。コミットの並びの順に作ると、
    // 同じリポジトリの別の push と逆の順になり、未確定の INSERT を互いに待って止まる
    let mut target_projects: Vec<Uuid> = resolved.values().map(|t| t.project_id).collect();
    target_projects.sort_unstable();
    target_projects.dedup();
    for target_project in target_projects {
        super::repository::ensure(db, target_project, repo).await?;
    }

    let mut authors: HashMap<String, Option<Uuid>> = HashMap::new();
    let mut visible: HashMap<(Uuid, Uuid), bool> = HashMap::new();
    for (commit, refs) in commits.iter().zip(&refs_by_commit) {
        // 1 つの本文に同じタスクが二度出ても、リンクと履歴は 1 回
        let mut seen = HashSet::new();
        let targets: Vec<&task_refs::ResolvedTaskRef> = refs
            .iter()
            .filter_map(|r| resolved.get(&(r.key.clone(), r.seq_id)))
            .filter(|target| seen.insert(target.task_id))
            .collect();
        // ponytail: タスクに結ばないコミットは保存しない（読む口が無い）。PR のコミット集合を同期するときはそちらで実体を作る
        if targets.is_empty() {
            continue;
        }

        // コミットの作者はメール由来で偽装できるので、ここで得た利用者は表示にだけ使う
        // 一回の push は一つの連携先（repo の host と host_url が同じ）なので、照合の結果は
        // ログイン名だけで決まる。使い回しの鍵はログイン名でよい
        let author = match authors.get(&commit.author_handle) {
            Some(author) => *author,
            None => {
                let author = super::identity::user_id_for_login(
                    db,
                    &repo.host,
                    &repo.host_url,
                    &commit.author_handle,
                )
                .await?;
                authors.insert(commit.author_handle.clone(), author);
                author
            }
        };
        let activity = CommitActivity {
            host: repo.host.clone(),
            sha: commit.sha.clone(),
            message: commit
                .message
                .lines()
                .next()
                .unwrap_or_default()
                .to_string(),
            author_handle: commit.author_handle.clone(),
            author_name: commit.author_name.clone(),
            html_url: commit.html_url.clone(),
        };
        // コミット行は受信した連携ではなくリンク先タスクのプロジェクトに置く。キーはテナント全体で
        // 解決するので、同じリポジトリを同じテナントの複数プロジェクトへ連携すると、連携ごとの
        // ジョブが同じタスクに届く。行を連携側に置くと commit_id が分かれてリンクも履歴も重複する。
        // 同じプロジェクトの複数のタスクを指すコミットの行は 1 回だけ UPSERT する
        let mut commit_ids: HashMap<Uuid, Uuid> = HashMap::new();
        for target in targets {
            let commit_id = match commit_ids.get(&target.project_id) {
                Some(commit_id) => *commit_id,
                None => {
                    let commit_id = upsert_commit(db, target.project_id, repo, commit).await?;
                    commit_ids.insert(target.project_id, commit_id);
                    commit_id
                }
            };
            db.execute_raw(Statement::from_sql_and_values(
                db.get_database_backend(),
                "INSERT INTO forge_commit_links (commit_id, task_id, created_at)
                 VALUES ($1, $2, now())
                 ON CONFLICT DO NOTHING",
                [commit_id.into(), target.task_id.into()],
            ))
            .await?;
            let user_id = match author {
                Some(user_id) => {
                    let key = (target.project_id, user_id);
                    let can_view = match visible.get(&key) {
                        Some(can_view) => *can_view,
                        None => {
                            let can_view =
                                can_view_project(db, project.tenant_id, target.project_id, user_id)
                                    .await?;
                            visible.insert(key, can_view);
                            can_view
                        }
                    };
                    can_view.then_some(user_id)
                }
                None => None,
            };
            dispatch(
                db,
                &TaskEventContext {
                    project_id: target.project_id,
                    task_id: target.task_id,
                    actor_id: user_id,
                    notify: true,
                },
                TaskEvent::CommitLinked {
                    commit_id,
                    activity: activity.clone(),
                },
            )
            .await?;
        }
    }
    Ok(())
}

/// リンク先のプロジェクトに入れる人か。入れない人の名前を、そのプロジェクトの履歴に載せないために見る。
///
/// 規則は API のアクセス判定と同じ: テナントのメンバーは `access::tenant_member_can_enter`、
/// テナントに居ないゲストは明示参加した共有プロジェクトだけ。
pub(super) async fn can_view_project<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<bool, anyhow::Error> {
    match crate::access::tenant_role(db, tenant_id, user_id).await? {
        Some(role) => Ok(role_can_access_project(db, tenant_id, &role, project_id, user_id).await?),
        None => Ok(is_shared_project_explicit_member(db, project_id, user_id).await?),
    }
}

/// 同じリポジトリの同じ SHA は 1 行にまとめ、その行の id を返す。
pub(super) async fn upsert_commit<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &ForgeRepo,
    commit: &ForgeCommit,
) -> Result<Uuid, anyhow::Error> {
    let repository_id = super::repository::ensure(db, project_id, repo).await?;
    // DO NOTHING だと競合時に RETURNING が行を返さないので、無害な更新で既存行の id を取る
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO forge_commits (id, project_id, repository_id,
                                        sha, message, author_handle, author_name, committed_at,
                                        html_url, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now())
             ON CONFLICT (repository_id, sha)
             DO UPDATE SET sha = EXCLUDED.sha
             RETURNING id",
            [
                Uuid::new_v4().into(),
                project_id.into(),
                repository_id.into(),
                commit.sha.clone().into(),
                commit.message.clone().into(),
                commit.author_handle.clone().into(),
                commit.author_name.clone().into(),
                commit.committed_at.into(),
                commit.html_url.clone().into(),
            ],
        ))
        .await?
        .ok_or_else(|| anyhow::anyhow!("upsert forge commit returned no row"))?;
    Ok(row.try_get::<Uuid>("", "id")?)
}
