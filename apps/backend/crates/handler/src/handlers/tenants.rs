use axum::{
    Json,
    body::{Body, Bytes},
    extract::{FromRequest, Multipart, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;

use crate::auth_helpers::{require_tenant_admin, require_tenant_owner_id};
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthMethod;
use crate::extractors::AuthUser;
use crate::handlers::admin_audit::audit_origin;
use crate::openapi::{CrudErrors, TenantCreateErrors};
use entity::scopes::Scope;
use payload::tenants::*;
use service::storage::StorageError;
use service::tenant_icon;
use service::tenants;

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Tenants",
    summary = "テナントを作成",
    request_body = CreateTenantRequest,
    responses(
        (status = 201, description = "作成されたテナント", body = TenantResponse),
        (status = 400, description = "入力が不正です（表示ID・名前が空など）", body = ServerError),
        TenantCreateErrors,
    )
)]
pub async fn create_tenant(
    State(state): State<AppState>,
    auth: AuthUser,
    Valid(Json(payload)): Valid<Json<CreateTenantRequest>>,
) -> Result<(StatusCode, Json<TenantResponse>), AppError> {
    // PAT はテナントにバインドされているため、新規テナント作成はセッション専用とする
    auth.require_session()?;
    let model = tenants::create(&state.db, auth.user_id, payload).await?;
    Ok((
        StatusCode::CREATED,
        Json(TenantResponse::from_parts(model, auth.user_id)),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Tenants",
    summary = "自分のテナント一覧",
    responses(
        (status = 200, description = "テナント一覧", body = [TenantListItemResponse]),
        CrudErrors,
    )
)]
pub async fn list_tenants(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<Vec<TenantListItemResponse>>, AppError> {
    // テナント一覧は ensure_tenant_owner/access 不要。
    // Session: 所属行のあるテナント（オーナーも `Owner` の行を持つ）
    //          + project-only の客分として関わるテナント（membership=Guest の印付き）。
    //          has_tenant_access が許可する経路と同じ条件で抽出する
    //          （ここが owner/member だけだと、客分は入れるプロジェクトがあるのに一覧に出ない）。
    // PAT: 結び付けた tenant_ids のうち、所属（客分を含む）しているものだけ返す。
    // フィルタ自体が認可を兼ねているため追加チェックは不要。
    // 客分に開く tenant-wide の口はプロジェクト一覧・My Tasks（己の分に絞る）だけの
    // ため、クライアントは membership の印で開ける口を見分ける
    // （docs/dev/design/tenant-project-authz.md）。
    auth.require_scope(Scope::ReadTenant)?;
    let items: Vec<TenantListItemResponse> = tenants::list_related(&state.db, auth.user_id)
        .await?
        .into_iter()
        .map(|related| {
            let tenants::RelatedTenant {
                tenant,
                owner_id,
                member_role,
            } = related;
            let membership = match &member_role {
                Some(role) if role.is_owner() => TenantMembershipKind::Owner,
                Some(_) => TenantMembershipKind::Member,
                None => TenantMembershipKind::Guest,
            };
            // Owner の行が欠けたテナントが 1 つあっても、ほかのテナントへ入れるよう一覧は落とさない
            if owner_id.is_none() {
                tracing::error!(tenant_id = %tenant.id, "tenant has no owner row");
            }
            TenantListItemResponse::from_parts(tenant, owner_id, membership, member_role)
        })
        .collect();
    // PAT は、さらに結び付けたテナントに絞る。束縛は「どのテナントを触れるか」の制限であって
    // 所属の証明ではないので、所属を外した利用者のトークンでは一覧にも出ない（`get_tenant` と同じ判定）
    let items = match &auth.method {
        AuthMethod::PersonalToken { tenant_ids, .. } => items
            .into_iter()
            .filter(|item| tenant_ids.contains(&item.id))
            .collect(),
        AuthMethod::Session | AuthMethod::DeviceToken { .. } => items,
    };
    Ok(Json(items))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    tag = "Tenants",
    summary = "テナントを取得",
    params(("id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "テナント情報", body = TenantResponse),
        CrudErrors,
    )
)]
pub async fn get_tenant(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<TenantResponse>, AppError> {
    // テナント情報の取得はメンバーにも許す。ここをオーナー専用にすると
    // 一覧に出るのに開けないテナントができてしまう（設定変更は別途オーナーとテナント Admin、削除はオーナー専用）。
    auth.require_scope(Scope::ReadTenant)?;
    auth.ensure_tenant_access(&state, id, None).await?;
    let tenant = tenants::find(&state.db, id).await?;
    let owner_id = require_tenant_owner_id(&state.db, id).await?;
    Ok(Json(TenantResponse::from_parts(tenant, owner_id)))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Tenants",
    summary = "テナントを更新",
    params(("id" = Uuid, Path, description = "テナントID")),
    request_body = UpdateTenantRequest,
    responses(
        (status = 200, description = "更新後のテナント", body = TenantResponse),
        (status = 400, description = "入力が不正です（名前が空、アイコンの絵文字が長すぎるなど）", body = ServerError),
        CrudErrors,
    )
)]
pub async fn update_tenant(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<UpdateTenantRequest>>,
) -> Result<Json<TenantResponse>, AppError> {
    // テナント設定の変更はオーナーとテナント Admin の操作。
    auth.require_session()?;
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_access(&state, id, None).await?;
    require_tenant_admin(&state.db, id, auth.user_id).await?;
    let updated = tenant_icon::update_tenant(
        &state.db,
        state.storage.as_ref(),
        id,
        auth.user_id,
        payload,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    let owner_id = require_tenant_owner_id(&state.db, id).await?;
    Ok(Json(TenantResponse::from_parts(updated, owner_id)))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/icon",
    tag = "Tenants",
    summary = "テナントのアイコン画像をアップロード",
    description = "オーナーまたはテナント Admin が multipart の file フィールドで PNG または JPEG（2 MiB 以下）を送ります。",
    params(("id" = Uuid, Path, description = "テナントID")),
    request_body(content = inline(TenantIconUpload), content_type = "multipart/form-data"),
    responses(
        (status = 200, description = "更新後のテナント", body = TenantResponse),
        (status = 400, description = "file がないか、対応していない形式です", body = ServerError),
        (status = 413, description = "ファイルまたはリクエストが上限を超えています", body = ServerError),
        CrudErrors,
    )
)]
pub async fn upload_tenant_icon(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(id): Path<Uuid>,
    request: Request,
) -> Result<Json<TenantResponse>, AppError> {
    auth.require_session()?;
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_access(&state, id, None).await?;
    require_tenant_admin(&state.db, id, auth.user_id).await?;

    let file = read_icon_file(&state, request).await?;
    let updated = tenant_icon::upload(
        &state.db,
        state.storage.as_ref(),
        &state.oauth_settings.app_base_url,
        id,
        auth.user_id,
        file,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    let owner_id = require_tenant_owner_id(&state.db, id).await?;
    Ok(Json(TenantResponse::from_parts(updated, owner_id)))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{key}",
    tag = "Tenants",
    summary = "テナントのアイコン画像を取得",
    params(("key" = String, Path, description = "画像キー（tenant-icon-{uuid}.{png|jpg}）")),
    responses(
        (status = 200, description = "画像バイナリ", content(("image/png"), ("image/jpeg"))),
        (status = 404, description = "キーの形式が不正か、画像がありません", body = ServerError),
    )
)]
pub async fn get_tenant_icon(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Result<Response, AppError> {
    let mime = tenant_icon::key_mime(&key).ok_or(AppError::NotFound)?;
    icon_response(&state, &key, mime).await
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Tenants",
    summary = "テナントを削除",
    description = "直近の本人確認（再認証）が要る。無ければ 403（`reauth-required`）。",
    params(("id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_tenant(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    // テナント削除はオーナー専用操作。
    // ensure_tenant_access ではなく ensure_tenant_owner を使い、
    // プロジェクトメンバーによる削除を防ぐ。
    auth.require_recent_session(&state, &session)?;
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_owner(&state, id).await?;
    tenants::delete_owned(
        &state.db,
        state.storage.as_ref(),
        id,
        auth.user_id,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/public-projects",
    tag = "Tenants",
    summary = "プロジェクトの公開読み取りを許可",
    description = "テナントのオーナーだけがセッションで切り替えられる（PAT は 403）。false にすると配下の公開をすべて止める（プロジェクト側の設定は残す）。",
    params(("id" = Uuid, Path, description = "テナントID")),
    request_body = TenantPublicProjects,
    responses(
        (status = 200, description = "更新後の設定", body = TenantPublicProjects),
        CrudErrors,
    )
)]
pub async fn set_tenant_public_projects(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(id): Path<Uuid>,
    Json(payload): Json<TenantPublicProjects>,
) -> Result<Json<TenantPublicProjects>, AppError> {
    auth.require_session()?;
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_owner(&state, id).await?;
    Ok(Json(
        service::public_access::set_tenant_public_projects(
            &state.db,
            auth.access_subject(),
            id,
            payload.allow_public_projects,
            audit_origin(&headers, &client_ip),
        )
        .await?,
    ))
}

/// アイコン画像の multipart から `file` を読む。枠や終端の後に続くデータも本文上限に含める。
pub(crate) async fn read_icon_file(state: &AppState, request: Request) -> Result<Bytes, AppError> {
    let (parts, body) = request.into_parts();
    let bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), state)
        .await
        .map_err(|error| match error.status() {
            StatusCode::PAYLOAD_TOO_LARGE => AppError::ContentTooLarge,
            _ => AppError::BadRequest,
        })?;
    let mut multipart =
        Multipart::from_request(Request::from_parts(parts, Body::from(bytes)), state)
            .await
            .map_err(|_| AppError::BadRequest)?;
    let mut file = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| AppError::BadRequest)?
    {
        if field.name() == Some("file") && file.is_none() {
            file = Some(field.bytes().await.map_err(|_| AppError::BadRequest)?);
        }
    }
    file.ok_or(AppError::BadRequest)
}

/// 検査済みのキーのアイコン画像を返す。キーは画像ごとに変わるので、長く保存させる。
pub(crate) async fn icon_response(
    state: &AppState,
    key: &str,
    mime: &'static str,
) -> Result<Response, AppError> {
    let stream = state
        .storage
        .get_stream(key)
        .await
        .map_err(|error| match error {
            StorageError::NotFound => AppError::NotFound,
            error => AppError::Internal(error.into()),
        })?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "public, max-age=31536000, immutable")
        .header(header::CONTENT_DISPOSITION, "inline")
        .body(Body::from_stream(stream))
        .map_err(|error| AppError::Internal(error.into()))
}
