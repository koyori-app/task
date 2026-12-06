//! ドキュメントの変更履歴（版）。本文を読める人が読める。

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::Utc;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use super::drive_files::{authorize_file_access, load_tenant_file};
use crate::{AppState, error::AppError, extractors::AuthUser, openapi::CrudErrors};
use entity::{scopes::Scope, users};
use payload::drive_revisions::*;
use payload::users::UserSummary;
use service::drive_revisions::{self, editor_ids};

async fn authorize(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<(), AppError> {
    auth.require_scope(Scope::ReadDrive)?;
    auth.ensure_tenant_access(state, tenant_id, None).await?;
    let file = load_tenant_file(state, tenant_id, id).await?;
    authorize_file_access(state, &file, auth).await
}

/// 編集者の ID を利用者の概要にする。消えた利用者は落とす
async fn summaries(
    state: &AppState,
    ids: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, UserSummary>, AppError> {
    let ids: Vec<Uuid> = ids.into_iter().collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(users::Entity::find()
        .filter(users::Column::Id.is_in(ids))
        .all(&state.db)
        .await?
        .into_iter()
        .map(|user| (user.id, UserSummary::from(user)))
        .collect())
}

fn pick(map: &HashMap<Uuid, UserSummary>, ids: &[Uuid]) -> Vec<UserSummary> {
    ids.iter().filter_map(|id| map.get(id).cloned()).collect()
}

#[utoipa::path(
    get,
    path = "/files/{id}/revisions",
    tag = "Drive Files",
    summary = "ドキュメントの変更履歴の一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
    ),
    responses(
        (status = 200, description = "版の一覧（新しい順、本文なし）", body = ListFileRevisionsResponse),
        CrudErrors,
    )
)]
pub async fn list_file_revisions(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ListFileRevisionsResponse>, AppError> {
    authorize(&state, &auth, tenant_id, id).await?;
    let rows = drive_revisions::list(&state.db, id).await?;
    let editors: Vec<Vec<Uuid>> = rows.iter().map(|row| editor_ids(&row.editor_ids)).collect();
    let users = summaries(&state, editors.iter().flatten().copied()).await?;
    let revisions = rows
        .into_iter()
        .zip(editors)
        .map(|(row, ids)| FileRevisionSummary {
            id: row.id,
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
            editors: pick(&users, &ids),
            size: row.size,
        })
        .collect();
    Ok(Json(ListFileRevisionsResponse { revisions }))
}

#[utoipa::path(
    get,
    path = "/files/{id}/revisions/{revision_id}",
    tag = "Drive Files",
    summary = "ドキュメントの版を取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "ファイルID"),
        ("revision_id" = Uuid, Path, description = "版のID"),
    ),
    responses(
        (status = 200, description = "版（本文つき）", body = FileRevisionResponse),
        CrudErrors,
    )
)]
pub async fn get_file_revision(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id, revision_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<FileRevisionResponse>, AppError> {
    authorize(&state, &auth, tenant_id, id).await?;
    let row = drive_revisions::get(&state.db, id, revision_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let ids = editor_ids(&row.editor_ids);
    let users = summaries(&state, ids.iter().copied()).await?;
    Ok(Json(FileRevisionResponse {
        id: row.id,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
        editors: pick(&users, &ids),
        body: row.body,
    }))
}
