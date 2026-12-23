//! 保存済みビュー（一覧・作成・更新・削除）。

use crate::db_handle::DbConn;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait, EntityTrait,
    QueryFilter, QueryOrder, prelude::Uuid,
};

use common::error::AppError;
use entity::project_task_views;
use payload::task_extensions::{CreateTaskViewRequest, UpdateTaskViewRequest};

use crate::access::tenant_role;

/// 自分が作ったビューと共有されたビューを名前順に返す。
pub async fn list<C: DbConn>(
    db: &C,
    project_id: Uuid,
    read: &crate::access::ProjectRead,
) -> Result<Vec<project_task_views::Model>, AppError> {
    let db = db.conn();
    let mut query = project_task_views::Entity::find()
        .filter(project_task_views::Column::ProjectId.eq(project_id));
    query = match read.user_id() {
        Some(user_id) => query.filter(
            Condition::any()
                .add(project_task_views::Column::CreatedBy.eq(user_id))
                .add(project_task_views::Column::IsShared.eq(true)),
        ),
        None => query.filter(project_task_views::Column::IsShared.eq(true)),
    };
    let views = query
        .order_by_asc(project_task_views::Column::Name)
        .all(db)
        .await?;

    Ok(views)
}

pub async fn create<C: DbConn>(
    db: &C,
    project_id: Uuid,
    user_id: Uuid,
    payload: CreateTaskViewRequest,
) -> Result<project_task_views::Model, AppError> {
    let db = db.conn();
    let model = project_task_views::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        created_by: Set(user_id),
        name: Set(payload.name),
        is_shared: Set(payload.is_shared),
        filters: Set(payload.filters),
        sort: Set(payload.sort),
        view_type: Set(payload.view_type),
        created_at: Set(chrono::Utc::now().into()),
        updated_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await?;

    Ok(model)
}

/// 作成者とテナントのオーナーでなければ `Forbidden`。テナント `Admin` は、一覧に見える共有ビューだけ扱える。
async fn require_manage<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    view: &project_task_views::Model,
    user_id: Uuid,
) -> Result<(), AppError> {
    if view.created_by == user_id {
        return Ok(());
    }
    match tenant_role(db, tenant_id, user_id).await? {
        Some(role) if role.is_owner() || (view.is_shared && role.can_administer()) => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

/// 更新できる人は [`require_manage`]。
pub async fn update<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    view_id: Uuid,
    user_id: Uuid,
    payload: UpdateTaskViewRequest,
) -> Result<project_task_views::Model, AppError> {
    let db = db.conn();
    let view = project_task_views::Entity::find_by_id(view_id)
        .filter(project_task_views::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    require_manage(db, tenant_id, &view, user_id).await?;

    let mut active: project_task_views::ActiveModel = view.into();
    if let Some(name) = payload.name {
        active.name = Set(name);
    }
    if let Some(is_shared) = payload.is_shared {
        active.is_shared = Set(is_shared);
    }
    if let Some(filters) = payload.filters {
        active.filters = Set(filters);
    }
    if let Some(sort) = payload.sort {
        active.sort = Set(sort);
    }
    if let Some(view_type) = payload.view_type {
        active.view_type = Set(view_type);
    }
    active.updated_at = Set(chrono::Utc::now().into());

    let updated = active.update(db).await?;
    Ok(updated)
}

/// 削除できる人は [`require_manage`]。
pub async fn delete<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    view_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let view = project_task_views::Entity::find_by_id(view_id)
        .filter(project_task_views::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;

    require_manage(db, tenant_id, &view, user_id).await?;

    project_task_views::Entity::delete_by_id(view_id)
        .exec(db)
        .await?;
    Ok(())
}
