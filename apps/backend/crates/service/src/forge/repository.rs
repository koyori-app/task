//! プロジェクトの現在の連携先。

use std::collections::HashMap;

use sea_orm::{ConnectionTrait, prelude::Uuid};

use crate::error::AppError;
use crate::forge::events::ForgeRepo;
use crate::forge::integration::{self, Integration};
use payload::forge::TaskForgeRepository;

fn from_integration(integration: Integration) -> ForgeRepo {
    ForgeRepo {
        host: integration.host().into(),
        host_url: integration.host_url().into(),
        repo_owner: integration.repo_owner().into(),
        repo_name: integration.repo_name().into(),
    }
}

/// プロジェクトの現在の連携先。連携が無ければ `None`
pub async fn current<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<ForgeRepo>, AppError> {
    Ok(integration::find_for_project(db, project_id)
        .await?
        .map(from_integration))
}

/// 複数のプロジェクトの連携先を 1 回で引く。連携の無いプロジェクトは結果に入らない
pub async fn current_for_projects<C: ConnectionTrait>(
    db: &C,
    project_ids: &[Uuid],
) -> Result<HashMap<Uuid, ForgeRepo>, AppError> {
    Ok(integration::find_for_projects(db, project_ids)
        .await?
        .into_iter()
        .map(|integration| (integration.project_id(), from_integration(integration)))
        .collect())
}

/// 応答の形。トークン類は載せない
pub fn to_response(repo: ForgeRepo) -> TaskForgeRepository {
    TaskForgeRepository {
        html_url: format!("{}/{}/{}", repo.host_url, repo.repo_owner, repo.repo_name),
        host: repo.host,
        host_url: repo.host_url,
        repo_owner: repo.repo_owner,
        repo_name: repo.repo_name,
    }
}
