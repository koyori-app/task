use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::AppState;
use crate::auth_helpers::require_tenant_admin;
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::handlers::admin_audit::audit_origin;
use crate::openapi::{BadInputErrors, CrudErrors};
use entity::{scopes::Scope, tenant_members::TenantRole};
use payload::tenant_members::*;
use payload::tenants::TenantMembershipKind;
use payload::users::UserProfileResponse;

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Tenant Members",
    summary = "テナントメンバー一覧",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "メンバー一覧", body = [TenantMemberResponse]),
        CrudErrors,
    )
)]
pub async fn list_members(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
) -> Result<Json<Vec<TenantMemberResponse>>, AppError> {
    auth.require_scope(Scope::ReadTenant)?;
    // 追加・変更・削除と違い、一覧の閲覧はテナントに入れる人なら誰でも許す
    // （PAT は読み取りなので `read:tenant` を要求する）
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    let members = service::tenant_members::list_members(&state.db, tenant_id.into()).await?;
    Ok(Json(
        members
            .into_iter()
            .map(|(member, user)| TenantMemberResponse::from_parts(member, user))
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{tenant_id}/users/{user_id}",
    tag = "Tenant Members",
    summary = "利用者のプロフィールを取得",
    description = "テナントのオーナー・メンバー・客分のプロフィールを返す。メールアドレス等の本人向け項目は含めない。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    responses(
        (status = 200, description = "プロフィール", body = UserProfileResponse),
        CrudErrors,
    )
)]
pub async fn get_user_profile(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, user_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<UserProfileResponse>, AppError> {
    auth.require_scope(Scope::ReadTenant)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;

    let (user, member) =
        service::tenant_members::user_profile(&state.db, tenant_id.into(), user_id).await?;
    // 部署・役職・チームは所属行（オーナーも持つ）。客分では null
    let org = OrgProfile::from_member(member.as_ref());
    // ここに来るのは所属行あり・明示のプロジェクトメンバーのどちらかなので、行が無ければ客分
    let membership = match &member {
        Some(member) if member.role.is_owner() => TenantMembershipKind::Owner,
        Some(_) => TenantMembershipKind::Member,
        None => TenantMembershipKind::Guest,
    };
    Ok(Json(UserProfileResponse::from_parts(user, org, membership)))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Tenant Members",
    summary = "テナントメンバーを追加",
    description = "Admin として追加できるのはオーナーだけ（違えば 403）。Admin を付けるときは、セッションと直近の本人確認（再認証）が要る。PAT と Device Token は 403、本人確認が無ければ 403（`reauth-required`）。",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    request_body = AddTenantMemberRequest,
    responses(
        (status = 201, description = "追加されたメンバー", body = TenantMemberResponse),
        (status = 400, description = "Bot に許されない強さのロール（`bot-role-too-strong`）か、Owner のロール（`owner-role-not-assignable`）を指定した", body = ServerError),
        (status = 409, description = "既にメンバーとして登録済み", body = ServerError),
        CrudErrors,
    )
)]
pub async fn add_member(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(tenant_id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<AddTenantMemberRequest>>,
) -> Result<(StatusCode, Json<TenantMemberResponse>), AppError> {
    if payload.role == TenantRole::Admin {
        auth.require_recent_session(&state, &session)?;
    }
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;

    let (member, user) = service::tenant_members::add_member(
        &state.db,
        tenant_id.into(),
        auth.user_id,
        payload.user_id,
        payload.role,
        audit_origin(&headers, &client_ip),
    )
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(TenantMemberResponse::from_parts(member, user)),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{user_id}",
    tag = "Tenant Members",
    summary = "テナントメンバーの権限・所属を変更",
    description = "どの欄も省略すれば変更しない。部署・役職・チームは前後の空白を除き、空なら未設定に戻す。オーナーの行は本人だけが所属を変えられる（他の人の PUT は 403）。ロールは変えられない（Owner を出入りさせる role は 400）。Admin への昇格と、他の Admin の降格はオーナーだけができる（違えば 403）。自分の Admin は自分で降ろせる。role に Admin を送るときは、今と同じロールでもセッションと直近の本人確認（再認証）が要る。PAT と Device Token は 403、本人確認が無ければ 403（`reauth-required`）。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    request_body = UpdateTenantMemberRequest,
    responses(
        (status = 200, description = "変更後のメンバー", body = TenantMemberResponse),
        CrudErrors,
        BadInputErrors,
    )
)]
pub async fn update_member(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path((tenant_id, user_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateTenantMemberRequest>>,
) -> Result<Json<TenantMemberResponse>, AppError> {
    // 対象の今のロールは見ない。既に Admin だからと免じると、直後の降格と競合したときに
    // 本人確認なしで Admin が付く
    if payload.role == Some(TenantRole::Admin) {
        auth.require_recent_session(&state, &session)?;
    }
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;

    let (updated, user) = service::tenant_members::update_member(
        &state.db,
        tenant_id.into(),
        auth.user_id,
        user_id,
        payload,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok(Json(TenantMemberResponse::from_parts(updated, user)))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{user_id}",
    tag = "Tenant Members",
    summary = "テナントメンバーを削除",
    description = "他の Admin を外せるのはオーナーだけ（違えば 403）。Admin が自分を外すことはできる。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn remove_member(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path((tenant_id, user_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(Scope::WriteTenant)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;

    service::tenant_members::remove_member(
        &state.db,
        tenant_id.into(),
        auth.user_id,
        user_id,
        audit_origin(&headers, &client_ip),
    )
    .await?;

    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{user_id}/explicit-projects",
    tag = "Tenant Members",
    summary = "テナントメンバーが持つプロジェクト単位の明示 ACE",
    description = "テナント除名の前に「除名しても、この人はこれらのプロジェクトに入り続ける」と確かめるための口。除名の後に呼んでも同じ内容を返す。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    responses(
        (status = 200, description = "明示 ACE の一覧", body = ExplicitProjectsResponse),
        CrudErrors,
    )
)]
pub async fn list_explicit_projects(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, user_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ExplicitProjectsResponse>, AppError> {
    auth.require_scope(Scope::ReadTenant)?;
    auth.ensure_tenant_access(&state, tenant_id, None).await?;
    // 除名と同じ相手（オーナーとテナント Admin）にだけ見せる。
    // 対象がテナントに居るかは問わない。除名した後に「まだ何が残っているか」を確かめる用途があるため
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await?;

    let explicit = service::tenant_members::explicit_projects(
        &state.db,
        tenant_id.into(),
        auth.user_id,
        user_id,
    )
    .await?;

    Ok(Json(ExplicitProjectsResponse {
        explicit_projects: explicit
            .visible
            .into_iter()
            .map(|(m, p)| ExplicitProjectAce {
                project_id: p.id,
                key: p.key,
                name: p.name,
                role: m.role,
            })
            .collect(),
        hidden_count: explicit.hidden_count,
    }))
}
