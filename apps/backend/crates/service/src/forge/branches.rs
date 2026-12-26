//! ブランチ名の `KEY-N` によるタスクとのリンク（docs/dev/features/tasks/github-tasks/webhook.md の
//! `BranchCreated` / `BranchDeleted`）。アクティビティは積まない。

use sea_orm::{ConnectionTrait, EntityTrait, Statement, prelude::Uuid};

use entity::projects;

use super::events::ForgeRepo;
use super::task_refs;

/// `project_id` は webhook を受けた連携のプロジェクト。`KEY-N` はそのテナント内で解決し、
/// リンク行はリンク先タスクのプロジェクトに置く（コミットと同じ規則）。
pub async fn apply_branch_created<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &ForgeRepo,
    branch: &str,
    html_url: &str,
) -> Result<(), anyhow::Error> {
    let Some(project) = projects::Entity::find_by_id(project_id).one(db).await? else {
        return Ok(());
    };
    let refs = task_refs::extract_from_host(
        branch,
        &format_args!("{}/{} branch", repo.repo_owner, repo.repo_name),
    );
    let mut targets = task_refs::resolve(db, project.tenant_id, &refs).await?;
    // リポジトリの行を作る順を push（`commits::apply_push`）と揃える。逆の順だと互いに待って止まる
    targets.sort_by_key(|target| target.project_id);
    for target in targets {
        let repository_id = super::repository::ensure(db, target.project_id, repo).await?;
        db.execute_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO forge_branch_links (id, project_id, task_id, repository_id, branch,
                                             html_url, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, now())
             ON CONFLICT (task_id, repository_id, branch) DO NOTHING",
            [
                Uuid::new_v4().into(),
                target.project_id.into(),
                target.task_id.into(),
                repository_id.into(),
                branch.into(),
                html_url.into(),
            ],
        ))
        .await?;
    }
    Ok(())
}

/// 消すのは webhook を受けた連携のテナントのリンクだけ（他テナントの行は、そのテナントの連携に届く同じイベントで消える）。
pub async fn apply_branch_deleted<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &ForgeRepo,
    branch: &str,
) -> Result<(), anyhow::Error> {
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        "DELETE FROM forge_branch_links
         WHERE branch = $6
           AND repository_id IN (
               SELECT id FROM forge_repositories
                WHERE host = $2 AND host_url = $3 AND owner = $4 AND name = $5
                  AND project_id IN (SELECT id FROM projects
                                     WHERE tenant_id = (SELECT tenant_id FROM projects WHERE id = $1)))",
        [
            project_id.into(),
            repo.host.clone().into(),
            repo.host_url.clone().into(),
            repo.repo_owner.clone().into(),
            repo.repo_name.clone().into(),
            branch.into(),
        ],
    ))
    .await?;
    Ok(())
}
