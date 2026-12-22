//! GitLab の連携行の付け替えと解除。
//!
//! 認可、Webhook の作成・削除、失敗したときの補償はハンドラーに残す（外部の HTTP は
//! ロックの中で呼ばない）。

use crate::db_handle::DbConn;
use common::error::AppError;
use sea_orm::prelude::Uuid;
use sea_orm::{DatabaseConnection, TransactionTrait};

use crate::forge::integration::{self, GitlabIntegration, Integration};
use crate::github::connection::integration_already_connected;

/// プロジェクトの行をロックして読み直し、旧い GitLab の行を消してから新しい世代で入れる。
/// 消した旧い行（あれば）を返す。
#[allow(clippy::too_many_arguments)]
pub async fn replace(
    db: &impl DbConn<Conn = DatabaseConnection>,
    integration_id: Uuid,
    project_id: Uuid,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    repo_id: i64,
    webhook_id: i64,
    webhook_secret_enc: String,
    created_by: Uuid,
) -> Result<Option<GitlabIntegration>, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let previous = match integration::lock_for_project(&txn, project_id).await? {
        Some(Integration::Github(_) | Integration::Forgejo(_)) => {
            return Err(integration_already_connected());
        }
        Some(Integration::Gitlab(row)) => {
            integration::delete(&txn, row.id).await?;
            Some(row)
        }
        None => None,
    };
    let inserted = integration::insert_gitlab(
        &txn,
        integration_id,
        project_id,
        host_url,
        repo_owner,
        repo_name,
        repo_id,
        webhook_id,
        webhook_secret_enc,
        created_by,
        chrono::Utc::now().fixed_offset(),
    )
    .await;
    match inserted {
        Ok(_) => {}
        Err(e) if crate::db::is_postgres_unique_violation(&e) => {
            return Err(integration_already_connected());
        }
        Err(e) => return Err(e.into()),
    }
    txn.commit().await?;
    Ok(previous)
}

/// プロジェクトの GitLab の連携行を消して返す。無ければ `NotFound`
pub async fn disconnect(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
) -> Result<GitlabIntegration, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let Some(Integration::Gitlab(row)) = integration::lock_for_project(&txn, project_id).await?
    else {
        return Err(AppError::NotFound);
    };
    integration::delete(&txn, row.id).await?;
    txn.commit().await?;
    Ok(row)
}
