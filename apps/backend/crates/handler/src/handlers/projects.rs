use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::auth_helpers::{require_tenant_admin, require_tenant_owner};
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, ReadCredentials};
use crate::handlers::tenants::{icon_response, read_icon_file};
use crate::openapi::CrudErrors;
use entity::{projects, scopes::Scope};
use payload::projects::*;
use service::access::ReadKind;
use service::project_icon;
use service::projects::find_project;

/// プロジェクト本体の更新・削除を許す人。共有プロジェクトはオーナー + テナント `Admin`、
/// 個人プロジェクト（Inbox）はオーナーのみ。テナント `Admin` は明示 ACE で他人の Inbox に
/// 入れることがあるので、テナントロールだけで本体を触れないよう 個人プロジェクトかどうかで切る。
async fn require_project_manager(
    db: &service::DbHandle,
    project: &projects::Model,
    user_id: Uuid,
) -> Result<(), AppError> {
    if project.is_personal() {
        require_tenant_owner(db, project.tenant_id, user_id).await
    } else {
        require_tenant_admin(db, project.tenant_id, user_id).await
    }
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Projects",
    summary = "プロジェクトを作成",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    request_body = CreateProjectRequest,
    responses(
        (status = 201, description = "作成されたプロジェクト", body = ProjectResponse),
        (status = 400, description = "入力が不正です（名前が空、キーの形が違うなど）", body = ServerError),
        (status = 409, description = "指定したキーがすでに使われている、または空いているキーを作れなかった", body = ServerError),
        CrudErrors,
    )
)]
pub async fn create_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<CreateProjectRequest>>,
) -> Result<(StatusCode, Json<ProjectResponse>), AppError> {
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;
    let response =
        service::projects::create_project(&state.db, tenant_id, auth.user_id, payload).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Projects",
    summary = "プロジェクト一覧",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "プロジェクト一覧", body = [ProjectResponse]),
        CrudErrors,
    )
)]
pub async fn list_projects(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<Vec<ProjectResponse>>, AppError> {
    auth.require_scope(Scope::ReadProject)?;
    let guest = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?;
    Ok(Json(
        service::projects::list_projects(&state.db, tenant_id, auth.user_id, guest).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    tag = "Projects",
    summary = "プロジェクトを取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "プロジェクト情報", body = ProjectResponse),
        CrudErrors,
    )
)]
pub async fn get_project(
    State(state): State<AppState>,
    credentials: ReadCredentials,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ProjectResponse>, AppError> {
    credentials
        .authorize_read(
            &state,
            tenant_id,
            id,
            Scope::ReadProject,
            ReadKind::Standard,
        )
        .await?;
    let project = find_project(&state.db, tenant_id, id).await?;
    Ok(Json(
        service::project_responses::build_project_response(&state.db, project).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/public-access",
    tag = "Projects",
    summary = "プロジェクトの公開設定を取得",
    description = "プロジェクトの Admin 以上が読める。テナントが公開を許可しているかを `allow_public_projects` で返す。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "公開設定", body = ProjectPublicAccessResponse),
        CrudErrors,
    )
)]
pub async fn get_project_public_access(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ProjectPublicAccessResponse>, AppError> {
    auth.require_scope(Scope::ReadProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(id))
        .await?;
    Ok(Json(
        service::public_access::get_project_public_access(&state.db, auth.user_id, tenant_id, id)
            .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/public-access",
    tag = "Projects",
    summary = "プロジェクトの公開設定を更新",
    description = "プロジェクトの Admin 以上がセッションで切り替えられる（PAT は 403）。テナントの公開許可が切れていても値を保存し、有効かどうかは応答の `allow_public_projects` で返す。個人プロジェクトを公開する要求は 400。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = ProjectPublicAccessRequest,
    responses(
        (status = 200, description = "更新後の公開設定", body = ProjectPublicAccessResponse),
        (status = 400, description = "個人プロジェクトを公開しようとした", body = ServerError),
        CrudErrors,
    )
)]
pub async fn set_project_public_access(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<ProjectPublicAccessRequest>,
) -> Result<Json<ProjectPublicAccessResponse>, AppError> {
    // インターネットへ開く操作なので、テナントの許可と同じくセッション専用（PAT・AI エージェントでは切り替えない）
    auth.require_session()?;
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(id))
        .await?;
    Ok(Json(
        service::public_access::set_project_public_access(
            &state.db,
            auth.access_subject(),
            tenant_id,
            id,
            payload,
            crate::handlers::admin_audit::audit_origin(&headers, &client_ip),
        )
        .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Projects",
    summary = "プロジェクトを更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = UpdateProjectRequest,
    responses(
        (status = 200, description = "更新後のプロジェクト", body = ProjectResponse),
        (status = 400, description = "入力が不正です（名前が空、個人プロジェクトの継承の変更、メンバーがいないまま継承を切るなど）", body = ServerError),
        CrudErrors,
    )
)]
pub async fn update_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateProjectRequest>>,
) -> Result<Json<ProjectResponse>, AppError> {
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(id))
        .await?;
    let project = find_project(&state.db, tenant_id, id).await?;
    let changes_profile = payload.name.is_some()
        || payload.description.is_some()
        || payload.icon_emoji.is_some()
        || payload.icon_url.is_some()
        || payload.clear_icon_emoji
        || payload.clear_icon_url
        || payload.auto_progress_on_done.is_some();
    // 継承の切り替えだけの更新は、プロジェクトのメンバーを変えられる人に許す（下で検める）
    if changes_profile || payload.inherit_tenant_members.is_none() {
        require_project_manager(&state.db, &project, auth.user_id).await?;
    }

    Ok(Json(
        service::projects::update_project(
            &state.db,
            state.storage.as_ref(),
            &project,
            auth.user_id,
            payload,
        )
        .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Projects",
    summary = "プロジェクトを削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_project(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_session()?;
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(id))
        .await?;
    let project = find_project(&state.db, tenant_id, id).await?;
    require_project_manager(&state.db, &project, auth.user_id).await?;
    let (forgejo, gitlab) =
        service::projects::delete_project(&state.db, state.storage.as_ref(), tenant_id, id).await?;
    if let Some(row) = forgejo {
        crate::handlers::forgejo::delete_project_webhook(&state, auth.user_id, &row).await;
    }
    if let Some(row) = gitlab {
        crate::handlers::gitlab::delete_project_webhook(&state, &row).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/icon",
    tag = "Projects",
    summary = "プロジェクトのアイコン画像をアップロード",
    description = "名前・説明・アイコンを変更できる人（共有プロジェクトはテナントのオーナーと Admin、個人プロジェクトはテナントのオーナー）が、multipart の file フィールドで PNG または JPEG（2 MiB 以下）を送ります。絵文字は外れます。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body(content = inline(ProjectIconUpload), content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "更新後のプロジェクト", body = ProjectResponse),
        (status = 400, description = "file がないか、対応していない形式です", body = ServerError),
        (status = 413, description = "ファイルまたはリクエストが上限を超えています", body = ServerError),
        CrudErrors,
    )
)]
pub async fn upload_project_icon(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
    request: Request,
) -> Result<Json<ProjectResponse>, AppError> {
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(id))
        .await?;
    let project = find_project(&state.db, tenant_id, id).await?;
    // 本文を読む前に、名前・説明・アイコンを変えられる人か確かめる
    require_project_manager(&state.db, &project, auth.user_id).await?;
    let file = read_icon_file(&state, request).await?;
    let updated = project_icon::upload(
        &state.db,
        state.storage.as_ref(),
        &state.oauth_settings.app_base_url,
        tenant_id,
        id,
        file,
    )
    .await?;
    Ok(Json(
        service::project_responses::build_project_response(&state.db, updated).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{key}",
    tag = "Projects",
    summary = "プロジェクトのアイコン画像を取得",
    params(("key" = String, Path, description = "画像キー（project-icon-{uuid}.{png|jpg}）")),
    responses(
        (status = 200, description = "画像バイナリ", content(("image/png"), ("image/jpeg"))),
        (status = 404, description = "キーの形式が不正か、画像がありません", body = ServerError),
    )
)]
pub async fn get_project_icon(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Result<Response, AppError> {
    let mime = project_icon::key_mime(&key).ok_or(AppError::NotFound)?;
    icon_response(&state, &key, mime).await
}
