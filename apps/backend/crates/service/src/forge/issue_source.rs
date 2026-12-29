//! タスクの取り込み元 Issue（`GET /tasks/{id}/forge` の `issue`）と、書き戻しの再試行の要求。
//!
//! Issue のリンク表（`github_issue_links`）はホストの列を持たないので、リンクを作った
//! 連携行（`forge_integrations`）からホストと URL を組み立てる。

use sea_orm::{
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter,
    prelude::{Expr, Uuid},
};

use crate::db_handle::DbConn;
use crate::error::AppError;
use crate::forge::integration::{self, Integration};
use entity::{forge_integrations, github_issue_links};
use payload::forge::TaskForgeIssue;

/// タスクの取り込み元 Issue。リンクが無ければ（連携解除で消えた場合も）`None`
pub async fn find_for_task<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
) -> Result<Option<TaskForgeIssue>, DbErr> {
    let Some((link, Some(integration))) = github_issue_links::Entity::find()
        .filter(github_issue_links::Column::TaskId.eq(task_id))
        .find_also_related(forge_integrations::Entity)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let Some(integration) = integration::resolve(db, vec![integration]).await?.pop() else {
        return Ok(None);
    };
    let (owner, name) = (integration.repo_owner(), integration.repo_name());
    Ok(Some(TaskForgeIssue {
        host: integration.host().to_owned(),
        html_url: format!(
            "{}/{owner}/{name}{}/issues/{}",
            integration.host_url(),
            // GitLab の Issue の URL は `/-/issues/`
            if matches!(integration, Integration::Gitlab(_)) {
                "/-"
            } else {
                ""
            },
            link.github_number
        ),
        repo_owner: owner.to_owned(),
        repo_name: name.to_owned(),
        number: link.github_number,
        state: link.github_state.into(),
        last_synced_at: link.last_synced_at.map(|at| at.with_timezone(&chrono::Utc)),
        pending_push: link.pending_push,
        push_failed_at: link.push_failed_at.map(|at| at.with_timezone(&chrono::Utc)),
        push_failure_status: link.push_failure_status,
    }))
}

/// 直らない失敗でやめた書き戻しを、もう一度要求する。タスクの行には触らない。
///
/// 条件を UPDATE に置き、重なった要求は 1 件だけ通す。リンクが無ければ 404、反映待ちの間と、
/// 失敗していないときは 409
pub async fn request_push_retry<C: DbConn>(db: &C, task_id: Uuid) -> Result<(), AppError> {
    let db = db.conn();
    let requested = github_issue_links::Entity::update_many()
        .col_expr(github_issue_links::Column::PendingPush, Expr::value(true))
        // `push_task` の条件付き更新が見る版（`events::task` の書き戻しの要求と同じ）
        .col_expr(
            github_issue_links::Column::UpdatedAt,
            Expr::value(chrono::Utc::now()),
        )
        .filter(github_issue_links::Column::TaskId.eq(task_id))
        .filter(github_issue_links::Column::PendingPush.eq(false))
        .filter(github_issue_links::Column::PushFailedAt.is_not_null())
        .exec(db)
        .await?;
    if requested.rows_affected > 0 {
        return Ok(());
    }
    let link = github_issue_links::Entity::find()
        .filter(github_issue_links::Column::TaskId.eq(task_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Err(AppError::ConflictDetail(
        if link.pending_push {
            "issue-push-pending"
        } else {
            "issue-push-not-failed"
        }
        .into(),
    ))
}
