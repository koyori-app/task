//! テナントへのメール招待（docs/dev/design/tenant-project-authz.md の「招待」）。
//!
//! 発行・一覧・取り消し・再送はメンバー管理と同じくオーナーとテナント Admin に許す。
//! ただし `Admin` の招待の発行と再送はオーナーだけ（`service::access::require_can_manage_role`）。
//! 承諾は招待先のアドレスでログインしている本人だけ（セッション必須）。

use axum::{
    Json,
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
};
use axum_session::Session;
use axum_session_redispool::SessionRedisPool;
use axum_valid::Valid;
use uuid::Uuid;

use crate::AppState;
use crate::auth_helpers::require_tenant_admin;
use crate::client_ip::ClientIp;
use crate::error::{AppError, ServerError};
use crate::extractors::{AuthUser, CurrentUser};
use crate::handlers::admin_audit::audit_origin;
use crate::openapi::{CrudErrors, InvalidInputError};
use entity::{scopes::Scope, tenant_members::TenantRole, users};
use job::tenant_invitation_email;
use payload::tenant_invitations::*;
use payload::tenant_members::TenantMemberResponse;
use service::access::require_can_manage_role;
use service::email::normalize_email;
use service::tenant_invitations::{
    self, is_member_email, list_received_invitations, release_send_slot, try_acquire_send_slot,
    try_consume_send_quota,
};

/// 発行・一覧・取り消し・再送に共通する前段。テナントが無ければ 404、管理者でなければ 403。
/// PAT には一覧なら `read:tenant`、変更なら `write:tenant` を求める。
async fn require_invitation_admin(
    state: &AppState,
    auth: &AuthUser,
    tenant_id: Uuid,
    scope: Scope,
) -> Result<(), AppError> {
    auth.require_scope(scope)?;
    auth.ensure_tenant_access(state, tenant_id, None).await?;
    require_tenant_admin(&state.db, tenant_id, auth.user_id).await
}

/// 宛先ごとの送信の枠を取り、テナントごと・招待者ごとの上限を 1 通ぶん使う。
/// 返すときに使う宛先の枠の持ち主の印を返す。どちらかに届いていれば 429。
async fn acquire_send_slot(
    state: &AppState,
    tenant_id: Uuid,
    inviter_id: Uuid,
    email: &str,
) -> Result<String, AppError> {
    let slot = try_acquire_send_slot(&state.redis_client, tenant_id, email)
        .await?
        .ok_or(AppError::TooManyRequests)?;
    if !try_consume_send_quota(&state.redis_client, tenant_id, inviter_id).await? {
        release_send_slot(&state.redis_client, tenant_id, email, &slot).await?;
        return Err(AppError::TooManyRequests);
    }
    Ok(slot)
}

/// 送信の枠を取ったあとの書き込み（招待の更新とジョブの投入）が失敗したら、枠を返して
/// 失敗をそのまま伝える。招待の更新とジョブの投入は 1 トランザクションなので、前のリンクも
/// 生きたまま残る。枠を返さないと、直後のやり直しが 429 になる。
async fn release_on_error<T>(
    state: &AppState,
    tenant_id: Uuid,
    email: &str,
    slot: &str,
    result: Result<T, anyhow::Error>,
) -> Result<T, AppError> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            release_send_slot(&state.redis_client, tenant_id, email, slot).await?;
            Err(error.into())
        }
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Tenant Invitations",
    summary = "保留中の招待一覧",
    description = "期限切れの招待も返す（再送で期限を延ばせるため。最新の期限から 30 日を過ぎると掃除で消える）。作成日時と ID の降順。",
    params(ListReceivedInvitationsQuery, ("tenant_id" = Uuid, Path, description = "テナントID")),
    responses(
        (status = 200, description = "保留中の招待（既定 20 件・最大 100 件）", body = TenantInvitationListResponse),
        (status = 400, description = "`cursor` か `limit` が正しくありません", body = ServerError),
        CrudErrors,
    )
)]
pub async fn list_invitations(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(tenant_id): Path<Uuid>,
    query: Result<Query<ListReceivedInvitationsQuery>, QueryRejection>,
) -> Result<Json<TenantInvitationListResponse>, AppError> {
    require_invitation_admin(&state, &auth, tenant_id, Scope::ReadTenant).await?;
    let Query(query) = query.map_err(|_| AppError::BadRequest)?;
    Ok(Json(
        tenant_invitations::list_pending(&state.db, tenant_id, &query).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Tenant Invitations",
    summary = "メールで招待する",
    description = "同じアドレスへの保留中の招待があれば、ロールと期限を更新して作り直す（前のリンクは使えなくなる）。Admin の招待を出せるのはオーナーだけ（違えば 403）。Admin の招待には、セッションと直近の本人確認（再認証）が要る。PAT と Device Token は 403、本人確認が無ければ 403（`reauth-required`）。",
    params(("tenant_id" = Uuid, Path, description = "テナントID")),
    request_body = CreateTenantInvitationRequest,
    responses(
        (status = 201, description = "発行した招待", body = TenantInvitationResponse),
        (status = 400, description = "メールアドレスの形が正しくない、または Owner のロールを指定した", body = ServerError),
        (status = 409, description = "既にテナントのメンバー（already-member）", body = ServerError),
        (status = 429, description = "同じアドレスへ続けて送ろうとした", body = ServerError),
        CrudErrors,
    )
)]
pub async fn create_invitation(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(tenant_id): Path<Uuid>,
    Valid(Json(payload)): Valid<Json<CreateTenantInvitationRequest>>,
) -> Result<(StatusCode, Json<TenantInvitationResponse>), AppError> {
    if payload.role == TenantRole::Admin {
        auth.require_recent_session(&state, &session)?;
    }
    require_invitation_admin(&state, &auth, tenant_id, Scope::WriteTenant).await?;
    let email = normalize_email(&payload.email);
    if users::is_bot_email(&email) {
        return Err(AppError::Forbidden);
    }
    // `Owner` の行を作るのはテナントの作成だけ
    if payload.role.is_owner() {
        return Err(AppError::BadRequestDetail(
            "owner-role-not-assignable".into(),
        ));
    }
    require_can_manage_role(&state.db, tenant_id, auth.user_id, &payload.role).await?;
    if is_member_email(&state.db, tenant_id, &email).await? {
        return Err(AppError::ConflictDetail("already-member".into()));
    }
    let slot = acquire_send_slot(&state, tenant_id, auth.user_id, &email).await?;

    // 二重招待は (tenant_id, email) の UNIQUE で同じ行を作り直す。世代が上がるので、
    // 前のメールのリンクはここで通らなくなる
    let issued = tenant_invitation_email::issue_and_enqueue(
        &state.pg_pool,
        tenant_id,
        &email,
        &payload.role,
        auth.user_id,
        audit_origin(&headers, &client_ip),
    )
    .await;
    let invitation_id = release_on_error(&state, tenant_id, &email, &slot, issued).await?;
    let invitation = tenant_invitations::load(&state.db, invitation_id).await?;
    Ok((StatusCode::CREATED, Json(invitation.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{invitation_id}/resend",
    tag = "Tenant Invitations",
    summary = "招待メールを送り直す",
    description = "期限を今から延ばし、トークンを発行し直して送る（前のリンクは使えなくなる）。Admin の招待を送り直せるのはオーナーだけ（違えば 403）。Admin の招待には、セッションと直近の本人確認（再認証）が要る。PAT と Device Token は 403、本人確認が無ければ 403（`reauth-required`）。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("invitation_id" = Uuid, Path, description = "招待ID"),
    ),
    responses(
        (status = 200, description = "送り直した招待", body = TenantInvitationResponse),
        (status = 409, description = "既にテナントのメンバー（already-member）", body = ServerError),
        (status = 429, description = "同じアドレスへ続けて送ろうとした", body = ServerError),
        CrudErrors,
    )
)]
pub async fn resend_invitation(
    session: Session<SessionRedisPool>,
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path((tenant_id, invitation_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<TenantInvitationResponse>, AppError> {
    require_invitation_admin(&state, &auth, tenant_id, Scope::WriteTenant).await?;
    let invitation =
        tenant_invitations::find_in_tenant(&state.db, tenant_id, invitation_id).await?;
    if invitation.role == TenantRole::Admin {
        auth.require_recent_session(&state, &session)?;
    }
    require_can_manage_role(&state.db, tenant_id, auth.user_id, &invitation.role).await?;
    if users::is_bot_email(&invitation.email) {
        return Err(AppError::Forbidden);
    }
    // 招待の後にメンバー追加 API で入った人の招待は残っている。送っても承諾は already-member になる
    if is_member_email(&state.db, tenant_id, &invitation.email).await? {
        return Err(AppError::ConflictDetail("already-member".into()));
    }
    let slot = acquire_send_slot(&state, tenant_id, auth.user_id, &invitation.email).await?;

    // 再送した人を招待者にする。元の招待者が外されていても、再送した人は今
    // require_invitation_admin と require_can_manage_role を通っているので招待者として正当
    let resent = tenant_invitation_email::resend_and_enqueue(
        &state.pg_pool,
        tenant_id,
        invitation_id,
        auth.user_id,
        audit_origin(&headers, &client_ip),
    )
    .await;
    if !release_on_error(&state, tenant_id, &invitation.email, &slot, resent).await? {
        // 確かめた後に取り消された
        release_send_slot(&state.redis_client, tenant_id, &invitation.email, &slot).await?;
        return Err(AppError::NotFound);
    }
    let invitation = tenant_invitations::load(&state.db, invitation_id).await?;
    Ok(Json(invitation.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{invitation_id}",
    tag = "Tenant Invitations",
    summary = "招待を取り消す",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("invitation_id" = Uuid, Path, description = "招待ID"),
    ),
    responses(
        (status = 204, description = "取り消しました"),
        CrudErrors,
    )
)]
pub async fn delete_invitation(
    State(state): State<AppState>,
    auth: AuthUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path((tenant_id, invitation_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    require_invitation_admin(&state, &auth, tenant_id, Scope::WriteTenant).await?;
    tenant_invitations::revoke(
        &state.db,
        tenant_id,
        invitation_id,
        auth.user_id,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/preview",
    tag = "Tenant Invitations",
    summary = "招待の中身を見る",
    description = "承諾画面の表示用。ログインは要らない（未登録の受け手にも見せる）。",
    request_body = InvitationTokenRequest,
    responses(
        (status = 200, description = "招待の中身", body = InvitationPreviewResponse),
        (status = 404, description = "招待が無い（取り消し・承諾済み・発行し直し・招待者がそのロールを付けられなくなった）", body = ServerError),
        (status = 410, description = "招待の期限が切れている", body = ServerError),
        (status = 500, description = "サーバー側で問題が発生しました", body = ServerError),
        InvalidInputError,
    )
)]
pub async fn preview_invitation(
    State(state): State<AppState>,
    Valid(Json(payload)): Valid<Json<InvitationTokenRequest>>,
) -> Result<Json<InvitationPreviewResponse>, AppError> {
    Ok(Json(
        tenant_invitations::preview(
            &state.db,
            &payload.token,
            &state.settings.personal_token_secret,
        )
        .await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/accept",
    tag = "Tenant Invitations",
    summary = "招待を承諾してテナントに入る",
    description = "招待先のアドレスでログインしている本人だけが承諾できる（セッション必須）。承諾した招待は消える。",
    request_body = InvitationTokenRequest,
    responses(
        (status = 201, description = "加わったメンバー", body = TenantMemberResponse),
        (status = 401, description = "ログインが必要です", body = ServerError),
        (status = 403, description = "招待先とログイン中のアドレスが違う（invitation-email-mismatch）", body = ServerError),
        (status = 404, description = "招待が無い（取り消し・承諾済み・発行し直し・招待者がそのロールを付けられなくなった）", body = ServerError),
        (status = 409, description = "既にテナントのメンバー（already-member）", body = ServerError),
        (status = 410, description = "招待の期限が切れている", body = ServerError),
        (status = 500, description = "サーバー側で問題が発生しました", body = ServerError),
        InvalidInputError,
    )
)]
pub async fn accept_invitation(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Valid(Json(payload)): Valid<Json<InvitationTokenRequest>>,
) -> Result<(StatusCode, Json<TenantMemberResponse>), AppError> {
    let invitation = tenant_invitations::pending_by_token(
        &state.db,
        &payload.token,
        &state.settings.personal_token_secret,
    )
    .await?;
    // リンクの転送だけで別人が入らないよう、宛先のアドレスを持つ本人に限る。
    // ログインはメール確認済みでないと通らないが、OAuth 経由の利用者もいるので確かめ直す
    if normalize_email(&user.email) != invitation.email || !user.email_verified {
        return Err(AppError::ForbiddenDetail(
            "invitation-email-mismatch".into(),
        ));
    }
    let member = tenant_invitations::accept(
        &state.db,
        &user,
        invitation,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(TenantMemberResponse::from_parts(member, user.0)),
    ))
}

fn ensure_verified_recipient(user: &users::Model) -> Result<String, AppError> {
    if !user.email_verified {
        return Err(AppError::ForbiddenDetail("email-not-verified".into()));
    }
    Ok(normalize_email(&user.email))
}

#[utoipa::path(
    get,
    path = "/",
    tag = "Tenant Invitations",
    summary = "自分宛ての有効な招待を一覧する",
    params(ListReceivedInvitationsQuery),
    responses(
        (status = 200, description = "自分宛ての招待（作成日時の降順、既定 20 件・最大 100 件）", body = ReceivedTenantInvitationListResponse),
        (status = 400, description = "一覧のクエリが不正です", body = ServerError),
        (status = 401, description = "ログインが必要です", body = ServerError),
        (status = 403, description = "メール確認済みのセッションが必要です", body = ServerError),
        (status = 500, description = "サーバー側で問題が発生しました", body = ServerError),
    )
)]
pub async fn list_my_invitations(
    State(state): State<AppState>,
    user: CurrentUser,
    query: Result<Query<ListReceivedInvitationsQuery>, QueryRejection>,
) -> Result<Json<ReceivedTenantInvitationListResponse>, AppError> {
    let email = ensure_verified_recipient(&user)?;
    let Query(query) = query.map_err(|_| AppError::BadRequest)?;
    Ok(Json(
        list_received_invitations(&state.db, user.id, &email, &query).await?,
    ))
}

#[utoipa::path(
    post,
    path = "/{invitation_id}/accept",
    tag = "Tenant Invitations",
    summary = "自分宛ての招待を承諾する",
    params(("invitation_id" = Uuid, Path, description = "招待 ID")),
    responses(
        (status = 201, description = "加わったメンバー", body = TenantMemberResponse),
        (status = 401, description = "ログインが必要です", body = ServerError),
        (status = 403, description = "メール確認済みのセッションが必要です", body = ServerError),
        (status = 404, description = "使える招待が無い", body = ServerError),
        (status = 409, description = "既にテナントのメンバー（already-member）", body = ServerError),
        (status = 410, description = "招待の期限が切れている", body = ServerError),
        (status = 500, description = "サーバー側で問題が発生しました", body = ServerError),
    )
)]
pub async fn accept_my_invitation(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    client_ip: ClientIp,
    Path(invitation_id): Path<Uuid>,
) -> Result<(StatusCode, Json<TenantMemberResponse>), AppError> {
    let email = ensure_verified_recipient(&user)?;
    let invitation = tenant_invitations::pending_received(&state.db, invitation_id, &email).await?;
    let member = tenant_invitations::accept(
        &state.db,
        &user,
        invitation,
        audit_origin(&headers, &client_ip),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(TenantMemberResponse::from_parts(member, user.0)),
    ))
}

#[utoipa::path(
    delete,
    path = "/{invitation_id}",
    tag = "Tenant Invitations",
    summary = "自分宛ての招待を辞退する",
    params(("invitation_id" = Uuid, Path, description = "招待 ID")),
    responses(
        (status = 204, description = "辞退しました"),
        (status = 401, description = "ログインが必要です", body = ServerError),
        (status = 403, description = "メール確認済みのセッションが必要です", body = ServerError),
        (status = 404, description = "招待が無い", body = ServerError),
        (status = 500, description = "サーバー側で問題が発生しました", body = ServerError),
    )
)]
pub async fn decline_invitation(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(invitation_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let email = ensure_verified_recipient(&user)?;
    tenant_invitations::decline(&state.db, invitation_id, &email).await?;
    Ok(StatusCode::NO_CONTENT)
}
