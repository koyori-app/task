//! タスクに結ばれた PR / コミット / ブランチの読み出しと、ブランチのリンクの削除
//! （docs/dev/features/tasks/github-tasks/index.md の「API」）。

use crate::db_handle::DbConn;
use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveEnum, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, FromQueryResult, QueryFilter,
    QueryOrder, Statement, prelude::Uuid,
};
use std::collections::HashMap;

use crate::error::AppError;
use crate::forge::pull_requests::{PullRequestRole, pull_request_role};
use entity::forge_pull_request_links::LinkSource;
use entity::forge_pull_requests::PullRequestState;
use entity::{forge_branch_links, forge_repositories, projects, tasks};
use payload::forge::{
    TaskForgeBranch, TaskForgeCommit, TaskForgePullRequest, TaskForgePullRequestRef,
    TaskForgeResponse,
};
use payload::or_unknown::OrUnknown;

#[derive(FromQueryResult)]
struct PullRequestRow {
    id: Uuid,
    project_id: Uuid,
    host: String,
    host_url: String,
    repo_owner: String,
    repo_name: String,
    number: i32,
    title: String,
    author_handle: String,
    state: PullRequestState,
    html_url: String,
    merged_at: Option<DateTime<Utc>>,
    merge_effects_processed_at: Option<DateTime<Utc>>,
    commits_complete: bool,
    /// 参照元をカンマで連結したもの（昇順）
    sources: String,
    closes: bool,
    head_branch: Option<String>,
    /// 手の上書き（`forge_pull_request_roles`）。無ければ NULL
    role_override: Option<String>,
}

/// コミットやブランチに付ける PR。`owner` はそれを付ける相手（コミットの id / ブランチのリンクの id）
#[derive(FromQueryResult)]
struct PullRequestRefRow {
    owner: Uuid,
    number: i32,
    state: PullRequestState,
    html_url: String,
}

/// `owner` ごとにまとめる。行は番号の昇順で渡す
fn group_pull_request_refs(
    rows: Vec<PullRequestRefRow>,
) -> HashMap<Uuid, Vec<TaskForgePullRequestRef>> {
    let mut grouped: HashMap<Uuid, Vec<TaskForgePullRequestRef>> = HashMap::new();
    for row in rows {
        grouped
            .entry(row.owner)
            .or_default()
            .push(TaskForgePullRequestRef {
                number: row.number,
                state: row.state.into(),
                html_url: row.html_url,
            });
    }
    grouped
}

/// メッセージを先頭行と、2 行目以降（前後の空白を除く）に分ける
fn split_commit_message(message: &str) -> (String, String) {
    let (subject, body) = message.split_once('\n').unwrap_or((message, ""));
    (subject.trim_end().to_owned(), body.trim().to_owned())
}

#[derive(FromQueryResult)]
struct CommitRow {
    id: Uuid,
    host: String,
    host_url: String,
    repo_owner: String,
    repo_name: String,
    sha: String,
    message: String,
    author_handle: String,
    author_name: String,
    committed_at: DateTime<Utc>,
    html_url: String,
}

/// プロジェクトの今の連携先のリポジトリの、そのプロジェクトの行（`forge_repositories`）の `id`。
///
/// コミットとブランチの行は、受けた連携ではなくリンク先タスクのプロジェクトに置く
/// （`commits::apply_push`・`branches::apply_branch_created`）。そのため他のプロジェクトのリポジトリの
/// コミットも、このプロジェクトの行に入る。プロジェクト自身のものはこの行だけで見分ける。
/// shortcut: 連携先を替える前のリポジトリのコミット・ブランチは公開読み取りに出ない。過去の連携先を辿れる記録ができたら広げる
pub(crate) async fn own_repository_id<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<Uuid>, AppError> {
    let Some(repo) = crate::forge::repository::current(db, project_id).await? else {
        return Ok(None);
    };
    Ok(crate::forge::repository::find(db, project_id, &repo).await?)
}

/// タスクに結ばれた PR・コミット・ブランチと、プロジェクトの今のリポジトリ。
///
/// `public`（公開読み取り）なら、タスクのプロジェクトのリポジトリのものだけを返す。`KEY-N` は
/// テナントの中で解決するので、同じテナントの非公開プロジェクトのリポジトリの PR やコミットも結び付く
pub async fn get<C: DbConn>(
    db: &C,
    task: &tasks::Model,
    project_id: Uuid,
    can_read_review: bool,
    public: bool,
) -> Result<TaskForgeResponse, AppError> {
    let db = db.conn();
    let mut pull_requests = pull_requests(db, task, can_read_review, None).await?;
    // 公開でないときは使わない。公開で連携が無ければ NULL のまま、コミットもブランチも出さない
    let own_repository = if public {
        // PR の行は受けた連携のプロジェクトが持つ
        pull_requests.retain(|pr| pr.project_id == task.project_id);
        own_repository_id(db, task.project_id).await?
    } else {
        None
    };

    let backend = db.get_database_backend();
    // コミットを含む PR はまとめて 1 本で引く（コミットごとに引かない）
    let mut commit_pull_requests = group_pull_request_refs(
        PullRequestRefRow::find_by_statement(Statement::from_sql_and_values(
            backend,
            "SELECT pc.commit_id AS owner, p.number, p.state, p.html_url
             FROM forge_commit_links l
             JOIN forge_pull_request_commits pc ON pc.commit_id = l.commit_id
             JOIN forge_pull_requests p ON p.id = pc.pull_request_id
             WHERE l.task_id = $1
               AND (NOT $2 OR (pc.commit_id IN (SELECT id FROM forge_commits WHERE repository_id = $3)
                               AND p.project_id = $4))
             ORDER BY p.number, p.id",
            [task.id.into(), public.into(), own_repository.into(), task.project_id.into()],
        ))
        .all(db)
        .await?,
    );
    let commits = CommitRow::find_by_statement(Statement::from_sql_and_values(
        backend,
        "SELECT c.id, r.host, r.host_url, r.owner AS repo_owner, r.name AS repo_name, c.sha,
                c.message, c.author_handle, c.author_name, c.committed_at, c.html_url
         FROM forge_commits c
         JOIN forge_repositories r ON r.id = c.repository_id
         JOIN forge_commit_links l ON l.commit_id = c.id
         WHERE l.task_id = $1 AND (NOT $2 OR c.repository_id = $3)
         ORDER BY c.committed_at DESC, c.id DESC",
        [task.id.into(), public.into(), own_repository.into()],
    ))
    .all(db)
    .await?
    .into_iter()
    .map(|row| {
        let (message, body) = split_commit_message(&row.message);
        TaskForgeCommit {
            id: row.id,
            host: row.host,
            host_url: row.host_url,
            repo_owner: row.repo_owner,
            repo_name: row.repo_name,
            sha: row.sha,
            message,
            body,
            author_handle: row.author_handle,
            author_name: row.author_name,
            committed_at: row.committed_at,
            html_url: row.html_url,
            pull_requests: commit_pull_requests.remove(&row.id).unwrap_or_default(),
        }
    })
    .collect();

    let repository = crate::forge::repository::current(db, project_id)
        .await?
        .map(crate::forge::repository::to_response);

    Ok(TaskForgeResponse {
        pull_requests,
        commits,
        branches: branches(db, task.id, public.then_some(own_repository)).await?,
        repository,
        issue: crate::forge::issue_source::find_for_task(db, task.id).await?,
    })
}

/// `only_repository` が `Some` なら、そのリポジトリの行のブランチだけ（`Some(None)` なら無し）
async fn branches<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    only_repository: Option<Option<Uuid>>,
) -> Result<Vec<TaskForgeBranch>, AppError> {
    // ブランチを head にしている PR はまとめて 1 本で引く。同じ名前のブランチは別のリポジトリにも
    // ありうるので、リポジトリまで一致させる。PR の送り先だけでなく head のリポジトリも見る
    // （フォークの同名ブランチからの PR を拾わない）。PR 行の持ち主はブランチのリンクと同じ連携のプロジェクトに限る
    let mut pull_requests = group_pull_request_refs(
        PullRequestRefRow::find_by_statement(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT b.id AS owner, p.number, p.state, p.html_url
             FROM forge_branch_links b
             JOIN forge_repositories r ON r.id = b.repository_id
             JOIN forge_pull_requests p
               ON p.repository_id = b.repository_id
              AND p.head_branch = b.branch
              AND p.head_repo_owner = r.owner AND p.head_repo_name = r.name
             WHERE b.task_id = $1
             ORDER BY p.number, p.id",
            [task_id.into()],
        ))
        .all(db)
        .await?,
    );
    Ok(forge_branch_links::Entity::find()
        .filter(forge_branch_links::Column::TaskId.eq(task_id))
        .order_by_desc(forge_branch_links::Column::CreatedAt)
        .order_by_desc(forge_branch_links::Column::Id)
        .find_also_related(forge_repositories::Entity)
        .all(db)
        .await?
        .into_iter()
        .filter(|(row, _)| only_repository.is_none_or(|id| id == Some(row.repository_id)))
        .map(|(row, repository)| {
            let repository = repository.ok_or_else(|| {
                DbErr::Custom(format!(
                    "forge_branch_links {} が指す forge_repositories が無い",
                    row.id
                ))
            })?;
            Ok(TaskForgeBranch {
                id: row.id,
                host: repository.host,
                host_url: repository.host_url,
                repo_owner: repository.owner,
                repo_name: repository.name,
                branch: row.branch,
                html_url: row.html_url,
                created_at: row.created_at.into(),
                pull_requests: pull_requests.remove(&row.id).unwrap_or_default(),
            })
        })
        .collect::<Result<_, DbErr>>()?)
}

/// タスクに結ばれた PR を参照元ごとの行からまとめる。`only` を渡すとその PR だけ。
/// `can_read_review` は呼び出し側が review 系のスコープで決める（write:review は read:review を包含）
pub async fn pull_requests<C: DbConn>(
    db: &C,
    task: &tasks::Model,
    can_read_review: bool,
    only: Option<Uuid>,
) -> Result<Vec<TaskForgePullRequest>, AppError> {
    let db = db.conn();
    // レビューの中身は review 系のスコープで守る
    let unresolved = crate::reviews::blocking_by_task_pull_request(
        db,
        task.id,
        task.project_id,
        can_read_review,
    )
    .await?;
    // 題の末尾の `(KEY-N)` をこのタスクと照らすためのキー。行ごとに引かない
    let project_key = projects::Entity::find_by_id(task.project_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?
        .key;
    Ok(
        PullRequestRow::find_by_statement(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT p.id, p.project_id, fr.host, fr.host_url, fr.owner AS repo_owner,
                fr.name AS repo_name, p.number,
                p.title, p.author_handle, p.state, p.html_url, p.merged_at, p.merge_effects_processed_at,
                p.commits_complete, p.head_branch,
                string_agg(l.source, ',' ORDER BY l.source) AS sources,
                bool_or(l.closes) AS closes,
                r.role AS role_override
         FROM forge_pull_requests p
         JOIN forge_repositories fr ON fr.id = p.repository_id
         JOIN forge_pull_request_links l ON l.pull_request_id = p.id
         LEFT JOIN forge_pull_request_roles r ON r.pull_request_id = p.id AND r.task_id = $1
         WHERE l.task_id = $1 AND ($2::uuid IS NULL OR p.id = $2)
         GROUP BY p.id, fr.id, r.role
         ORDER BY p.created_at DESC, p.id DESC",
            [task.id.into(), only.into()],
        ))
        .all(db)
        .await?
        .into_iter()
        .map(|row| {
            let sources: Vec<String> = row.sources.split(',').map(str::to_owned).collect();
            let role = pull_request_role(
                &row.title,
                &sources,
                row.closes,
                &project_key,
                task.seq_id,
                // 知らない値の行は上書きが無いものとして扱う（書く口は parse を通す）
                row.role_override.as_deref().and_then(PullRequestRole::parse),
            );
            TaskForgePullRequest {
                id: row.id,
                project_id: row.project_id,
                host: row.host,
                host_url: row.host_url,
                repo_owner: row.repo_owner,
                repo_name: row.repo_name,
                number: row.number,
                title: row.title,
                author_handle: row.author_handle,
                state: row.state.into(),
                html_url: row.html_url,
                merged_at: row.merged_at,
                merge_effects_processed_at: row.merge_effects_processed_at,
                commits_complete: row.commits_complete,
                sources: sources
                    .into_iter()
                    .map(|source| match LinkSource::try_from_value(&source) {
                        Ok(known) => known.into(),
                        // CHECK があるので届かないが、読めない値で応答全体を落とさない
                        Err(_) => OrUnknown::Unknown(source),
                    })
                    .collect(),
                closes: row.closes,
                role: role.into(),
                head_branch: row.head_branch,
                unresolved: unresolved.get(&row.id).copied(),
            }
        })
        .collect(),
    )
}

/// タスクのブランチのリンクを外す。そのタスクのリンクでなければ `false`
pub async fn delete_branch_link<C: DbConn>(
    db: &C,
    task_id: Uuid,
    link_id: Uuid,
) -> Result<bool, DbErr> {
    let db = db.conn();
    let deleted = forge_branch_links::Entity::delete_many()
        .filter(forge_branch_links::Column::Id.eq(link_id))
        .filter(forge_branch_links::Column::TaskId.eq(task_id))
        .exec(db)
        .await?;
    Ok(deleted.rows_affected != 0)
}

#[cfg(test)]
mod tests {
    use super::split_commit_message;

    #[test]
    fn split_commit_message_separates_the_subject_from_the_trimmed_body() {
        for (message, subject, body) in [
            ("fix: x", "fix: x", ""),
            ("fix: x\n", "fix: x", ""),
            ("fix: x\n\n本文 1\n本文 2\n", "fix: x", "本文 1\n本文 2"),
            ("fix: x\r\n\r\n本文", "fix: x", "本文"),
            ("", "", ""),
        ] {
            assert_eq!(
                split_commit_message(message),
                (subject.to_owned(), body.to_owned()),
                "{message:?}"
            );
        }
    }
}
