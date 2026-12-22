//! プロジェクトの現在の連携先。

use crate::db_handle::DbConn;
use std::collections::HashMap;

use sea_orm::sea_query::{Expr, ExprTrait, Func, Query, SelectStatement};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QuerySelect,
    Statement, prelude::Uuid,
};

use entity::forge_repositories;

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
pub async fn current<C: DbConn>(db: &C, project_id: Uuid) -> Result<Option<ForgeRepo>, AppError> {
    let db = db.conn();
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

fn by_values(project_id: Uuid, repo: &ForgeRepo) -> Condition {
    Condition::all()
        .add(forge_repositories::Column::ProjectId.eq(project_id))
        .add(forge_repositories::Column::Host.eq(repo.host.as_str()))
        .add(forge_repositories::Column::HostUrl.eq(repo.host_url.as_str()))
        .add(forge_repositories::Column::Owner.eq(repo.repo_owner.as_str()))
        .add(forge_repositories::Column::Name.eq(repo.repo_name.as_str()))
}

/// プロジェクトから見たリポジトリの行（`forge_repositories`）の `id`。無ければ `None`。
/// 読むだけの経路はこちらを使い、行を作らない
pub async fn find<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &ForgeRepo,
) -> Result<Option<Uuid>, DbErr> {
    forge_repositories::Entity::find()
        .select_only()
        .column(forge_repositories::Column::Id)
        .filter(by_values(project_id, repo))
        .into_tuple()
        .one(db)
        .await
}

/// リポジトリの行の `id`。無ければ作る。行は作ったら書き換えない（`id` と 5 つの値の対応は変わらない）。
///
/// 同じ 5 つの値の INSERT が同時に走ると、`ON CONFLICT DO NOTHING` は先のトランザクションの確定を
/// 待ち、何も入れずに戻る。そのときは読み直して同じ行を使う
pub async fn ensure<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &ForgeRepo,
) -> Result<Uuid, DbErr> {
    if let Some(id) = find(db, project_id, repo).await? {
        return Ok(id);
    }
    let inserted = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO forge_repositories (id, project_id, host, host_url, owner, name, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, now())
             ON CONFLICT (project_id, host, host_url, owner, name) DO NOTHING
             RETURNING id",
            [
                Uuid::new_v4().into(),
                project_id.into(),
                repo.host.as_str().into(),
                repo.host_url.as_str().into(),
                repo.repo_owner.as_str().into(),
                repo.repo_name.as_str().into(),
            ],
        ))
        .await?;
    if let Some(row) = inserted {
        return row.try_get("", "id");
    }
    find(db, project_id, repo).await?.ok_or_else(|| {
        DbErr::Custom(format!(
            "forge_repositories の行を作れなかった（project_id = {project_id}、{}/{}）",
            repo.repo_owner, repo.repo_name
        ))
    })
}

/// リポジトリの行の 4 つの値
pub async fn get<C: ConnectionTrait>(db: &C, id: Uuid) -> Result<ForgeRepo, DbErr> {
    let row = forge_repositories::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound(format!("forge_repositories {id}")))?;
    Ok(ForgeRepo {
        host: row.host,
        host_url: row.host_url,
        repo_owner: row.owner,
        repo_name: row.name,
    })
}

/// 名前が一致するリポジトリの行の `id` を返す副問い合わせ（プロジェクトを問わない）。
/// `case_insensitive` なら `owner`・`name` を大文字小文字を区別せずに比べる
pub fn ids_by_name(
    host: &str,
    host_url: &str,
    owner: &str,
    name: &str,
    case_insensitive: bool,
) -> SelectStatement {
    let column = |column: forge_repositories::Column, value: &str| {
        if case_insensitive {
            Expr::expr(Func::lower(Expr::col((forge_repositories::Entity, column))))
                .eq(value.to_lowercase())
        } else {
            column.eq(value)
        }
    };
    Query::select()
        .column(forge_repositories::Column::Id)
        .from(forge_repositories::Entity)
        .and_where(forge_repositories::Column::Host.eq(host))
        .and_where(forge_repositories::Column::HostUrl.eq(host_url))
        .and_where(column(forge_repositories::Column::Owner, owner))
        .and_where(column(forge_repositories::Column::Name, name))
        .to_owned()
}
