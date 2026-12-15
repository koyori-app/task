use axum::{
    Json,
    body::{Body, Bytes},
    extract::{FromRequest, Multipart, Path, Request, State},
    http::{StatusCode, header},
    response::Response,
};
use axum_valid::Valid;
use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter, QuerySelect,
    TransactionTrait,
};

use crate::AppState;
use std::collections::HashMap;

use crate::auth_helpers::{guest_tenant_ids, require_tenant_owner_id};
use crate::error::{AppError, ServerError};
use crate::extractors::AuthMethod;
use crate::extractors::AuthUser;
use crate::openapi::{CrudErrors, TenantCreateErrors};
use entity::{scopes::Scope, tenant_members, tenant_members::TenantRole, tenants};
use payload::tenants::*;
use service::access::tenant_owner_ids;
use service::auth;
use service::storage::StorageError;
use service::tenant_icon;

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Tenants",
    summary = "テナントを作成",
    request_body = CreateTenantRequest,
    responses(
        (status = 201, description = "作成されたテナント", body = TenantResponse),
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
    let id = Uuid::new_v4();
    // テナントとオーナーの所属行は 1 つのトランザクションで作る（オーナーの居ないテナントを残さない）
    let txn = state.db.begin().await?;
    let tenant = tenants::ActiveModel {
        id: Set(id),
        display_id: Set(payload.display_id),
        name: Set(payload.name),
        description: Set(payload.description),
        icon_url: Set(Some(payload.icon_url).filter(|url| !url.is_empty())),
        // 作成時は選ばせない。未設定のまま返し、画面が既定の絵文字を出す
        icon_emoji: Set(None),
        icon_storage_key: Set(None),
        drive_quota_bytes: Set(None),
        require_2fa: Set(false),
    };
    let model = tenant.insert(&txn).await?;
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(id),
        user_id: Set(auth.user_id),
        role: Set(TenantRole::Owner),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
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
    // 所属の判定は認証方式によらず同じ（束縛の数だけクエリを回さない）。
    // tenant_id → 自分の role。membership の判定と member_role の欄の両方に使う。
    let joined_roles: HashMap<Uuid, TenantRole> = tenant_members::Entity::find()
        .filter(tenant_members::Column::UserId.eq(auth.user_id))
        .select_only()
        .column(tenant_members::Column::TenantId)
        .column(tenant_members::Column::Role)
        .into_tuple::<(Uuid, TenantRole)>()
        .all(&state.db)
        .await?
        .into_iter()
        .collect();
    let guest_ids = guest_tenant_ids(&state.db, auth.user_id).await?;

    let related: Vec<Uuid> = joined_roles
        .keys()
        .chain(guest_ids.iter())
        .copied()
        .collect();
    let owner_ids = tenant_owner_ids(&state.db, &related).await?;
    let items: Vec<TenantListItemResponse> = tenants::Entity::find()
        .filter(tenants::Column::Id.is_in(related))
        .all(&state.db)
        .await?
        .into_iter()
        .map(|tenant| {
            let member_role = joined_roles.get(&tenant.id).cloned();
            let membership = match &member_role {
                Some(role) if role.is_owner() => TenantMembershipKind::Owner,
                Some(_) => TenantMembershipKind::Member,
                None => TenantMembershipKind::Guest,
            };
            // Owner の行が欠けたテナントが 1 つあっても、ほかのテナントへ入れるよう一覧は落とさない
            let owner_id = owner_ids.get(&tenant.id).copied();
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
    // 一覧に出るのに開けないテナントができてしまう（設定変更・削除は別途オーナー専用）。
    auth.require_scope(Scope::ReadTenant)?;
    auth.ensure_tenant_access(&state, id, None).await?;
    let tenant = tenants::Entity::find_by_id(id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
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
        CrudErrors,
    )
)]
pub async fn update_tenant(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<UpdateTenantRequest>>,
) -> Result<Json<TenantResponse>, AppError> {
    // テナント設定の変更はオーナー専用操作。
    // ensure_tenant_access ではなく ensure_tenant_owner を使い、
    // プロジェクトメンバーによる誤操作を防ぐ。
    auth.require_session()?;
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_owner(&state, id).await?;
    let updated =
        tenant_icon::update_tenant(&state.db, state.storage.as_ref(), id, auth.user_id, payload)
            .await?;
    Ok(Json(TenantResponse::from_parts(updated, auth.user_id)))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/icon",
    tag = "Tenants",
    summary = "テナントのアイコン画像をアップロード",
    description = "オーナーが multipart の file フィールドで PNG または JPEG（2 MiB 以下）を送ります。",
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
    Path(id): Path<Uuid>,
    request: Request,
) -> Result<Json<TenantResponse>, AppError> {
    auth.require_session()?;
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_owner(&state, id).await?;

    let file = read_icon_file(&state, request).await?;
    let updated = tenant_icon::upload(
        &state.db,
        state.storage.as_ref(),
        &state.oauth_settings.app_base_url,
        id,
        auth.user_id,
        file,
    )
    .await?;
    Ok(Json(TenantResponse::from_parts(updated, auth.user_id)))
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
    params(("id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_tenant(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    // テナント削除はオーナー専用操作。
    // ensure_tenant_access ではなく ensure_tenant_owner を使い、
    // プロジェクトメンバーによる削除を防ぐ。
    auth.require_session()?;
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_owner(&state, id).await?;
    // 束縛が尽きた PAT を、テナントの削除（束縛の Cascade）より先に同じトランザクションで取り消す。
    // しないと、行が `revoked = false` で残って単体取得だけが空の束縛で返る。
    // 先にテナント行をロックし、一括失効（テナント行 → 束縛行）と同じ順で取る（逆順だとデッドロックする）
    let txn = state.db.begin().await?;
    let tenant = tenant_icon::lock_owned_tenant(&txn, id, auth.user_id).await?;
    auth::unbind_tenant_from_tokens(&txn, id).await?;
    // プロジェクトも Cascade で消えるので、その画像も消す
    let project_icon_keys = service::project_icon::lock_tenant_icon_keys(&txn, id).await?;
    tenants::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    if let Some(key) = tenant.icon_storage_key {
        tenant_icon::delete_object(state.storage.as_ref(), &key).await;
    }
    for key in project_icon_keys {
        service::project_icon::delete_object(state.storage.as_ref(), &key).await;
    }
    Ok(StatusCode::NO_CONTENT)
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
