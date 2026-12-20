use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use axum_valid::Valid;
use sea_orm::prelude::Uuid;

use crate::AppState;
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use entity::scopes::Scope;
use payload::project_members::*;
use payload::tenant_members::OrgProfile;
use service::access::assignable_user_ids;

// 判定とロックの本体は service にある。ほかのハンドラーはこのパスで使う
pub(crate) use service::project_members::{
    ProjectAdminGround, project_admin_ground, require_project_admin,
};

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    operation_id = "list_assignable_users",
    tag = "Project Members",
    summary = "担当者に指定できる利用者一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        AssignableUsersQuery,
    ),
    responses(
        (status = 200, description = "担当者候補", body = [AssignableUserResponse]),
        CrudErrors,
    )
)]
/// タスクの担当者に指定できる利用者。
///
/// メンバー一覧（`list_members`）とは別に置く。あちらはメンバー管理の口で
/// プロジェクト管理者しか読めないが、担当者の割り当ては `WriteTask` があれば
/// できるため、候補だけ取れずに 403 になる。返す集合も違う:
/// テナントのメンバーを継承する共有プロジェクトはテナント全体へ開放されるので、
/// `project_members` の行ではなく `assignable_user_ids` の判定で返す。
///
/// **候補の列挙は割り当て API（`add_assignee` / `remove_assignee`）と同じ `WriteTask`。**
/// これは担当者を編集するための候補一覧で、読むだけの主体に見せる情報ではない。
/// `ReadTask` で通すと、read-only の PAT でも「そのプロジェクトで担当者にできる
/// 利用者全員」の名前とアイコン URL を列挙できてしまう。テナントのメンバーを継承する
/// 共有プロジェクトではテナント全体が返るので、既存タスクを読むだけでは分からない
/// 利用者まで公開範囲が広がる。
///
/// **`username` を指定した形だけは `ReadTask` でも通す。** 一覧を絞り込むには
/// 担当者を名前ではなく ID で指す必要があり、名前解決の口が書き込み専用だと
/// 「読めるのに絞り込めない」状態になる。返るのは指定した 1 人だけで、
/// 名前を知らないと引けないため、候補を列挙できるようにはならない。
///
/// **`usernames`（カンマ区切り、最大 `ASSIGNABLE_USERNAMES_MAX` 件）は、その名前引きを
/// 一度にまとめた形で、同じく `ReadTask` でも通す。** CLI の一括作成が、異なる担当者名の
/// 数だけ往復していたのを一度にする（TASK-627）。返るのは指定した名前に一致した利用者
/// だけなので、列挙にならないことは `username` と同じ。
pub async fn list_assignable_users(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<AssignableUsersQuery>,
) -> Result<Json<Vec<AssignableUserResponse>>, AppError> {
    let names = requested_usernames(&query)?;
    match &names {
        // 読み書きどちらかがあればよい（write:task だけの PAT も名前で指せる）
        Some(_) => auth
            .require_scope(Scope::ReadTask)
            .or_else(|_| auth.require_scope(Scope::WriteTask))?,
        None => auth.require_scope(Scope::WriteTask)?,
    }
    // プロジェクト単位のアクセス可否はここで見る（担当者を触れる人が読める）
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let ids = assignable_user_ids(&state.db, tenant_id, project_id).await?;
    if ids.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let users =
        service::project_members::users_matching_names(&state.db, ids, names.as_deref()).await?;
    // 部署・チームはプロフィール（`get_user_profile`）と同じ条件で返す。この口は客分と
    // `read:tenant` の無い PAT も通るので、絞らないと読めないはずの所属がここから読める
    let can_read_org = auth.require_scope(Scope::ReadTenant).is_ok()
        && match auth.ensure_tenant_access(&state, tenant_id, None).await {
            Ok(()) => true,
            Err(AppError::Forbidden | AppError::ForbiddenDetail(_)) => false,
            Err(error) => return Err(error),
        };
    // 所属は所属行にある（オーナーも持つ）。読めない主体には引かない
    let members = if can_read_org {
        service::project_members::org_members_by_user(
            &state.db,
            tenant_id.into(),
            users.iter().map(|user| user.id),
        )
        .await?
    } else {
        HashMap::new()
    };
    let users = users
        .into_iter()
        .map(|user| {
            let org = OrgProfile::from_member(members.get(&user.id));
            AssignableUserResponse::from_parts(user, org)
        })
        .collect();
    Ok(Json(users))
}

/// 名前引きの名前。`username` は 1 件、`usernames` はカンマ区切りで最大
/// `ASSIGNABLE_USERNAMES_MAX` 件。どちらも無ければ候補の列挙（`None`）。
fn requested_usernames(query: &AssignableUsersQuery) -> Result<Option<Vec<String>>, AppError> {
    match (&query.username, &query.usernames) {
        (Some(_), Some(_)) => Err(AppError::BadRequestDetail(
            "username と usernames は同時に指定できません".into(),
        )),
        (Some(username), None) => Ok(Some(vec![username.clone()])),
        (None, Some(raw)) => {
            let mut names: Vec<String> = Vec::new();
            for name in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !names.iter().any(|seen| seen.eq_ignore_ascii_case(name)) {
                    names.push(name.to_string());
                }
            }
            if names.is_empty() {
                return Err(AppError::BadRequestDetail(
                    "usernames に名前がありません".into(),
                ));
            }
            if names.len() > ASSIGNABLE_USERNAMES_MAX {
                return Err(AppError::BadRequestDetail(format!(
                    "usernames は {ASSIGNABLE_USERNAMES_MAX} 件までです（受け取った名前の数: {}）",
                    names.len()
                )));
            }
            Ok(Some(names))
        }
        (None, None) => Ok(None),
    }
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    operation_id = "list_project_members",
    tag = "Project Members",
    summary = "プロジェクトメンバー一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    responses(
        (status = 200, description = "メンバー一覧", body = [ProjectMemberResponse]),
        CrudErrors,
    )
)]
pub async fn list_members(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<ProjectMemberResponse>>, AppError> {
    auth.require_scope(Scope::ReadProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let members = service::project_members::list_members(
        &state.db,
        tenant_id.into(),
        project_id.into(),
        auth.user_id,
    )
    .await?;
    Ok(Json(
        members
            .into_iter()
            .map(|(member, user)| ProjectMemberResponse::from_parts(member, user))
            .collect(),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    operation_id = "add_project_member",
    tag = "Project Members",
    summary = "プロジェクトメンバーを追加",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = AddMemberRequest,
    responses(
        (status = 201, description = "追加されたメンバー", body = ProjectMemberResponse),
        (status = 400, description = "Bot に許されない強さのロールを指定した（`bot-role-too-strong`）", body = ServerError),
        (status = 409, description = "既にメンバーとして登録済み", body = ServerError),
        CrudErrors,
    )
)]
pub async fn add_member(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<AddMemberRequest>>,
) -> Result<(StatusCode, Json<ProjectMemberResponse>), AppError> {
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let (model, user) = service::project_members::add_member(
        &state.db,
        tenant_id.into(),
        project_id.into(),
        auth.user_id,
        payload.user_id,
        payload.role,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(ProjectMemberResponse::from_parts(model, user)),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{user_id}",
    operation_id = "update_project_member",
    tag = "Project Members",
    summary = "プロジェクトメンバーの権限を変更",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    request_body = UpdateMemberRequest,
    responses(
        (status = 200, description = "更新後のメンバー", body = ProjectMemberResponse),
        (status = 400, description = "Bot に許されない強さのロールを指定した（`bot-role-too-strong`）", body = ServerError),
        (status = 409, description = "最後のAdminは降格できません", body = ServerError),
        CrudErrors,
    )
)]
pub async fn update_member(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, member_user_id)): Path<(Uuid, Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateMemberRequest>>,
) -> Result<Json<ProjectMemberResponse>, AppError> {
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let (updated, user) = service::project_members::update_member(
        &state.db,
        tenant_id.into(),
        project_id.into(),
        auth.user_id,
        member_user_id,
        payload.role,
    )
    .await?;
    Ok(Json(ProjectMemberResponse::from_parts(updated, user)))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{user_id}",
    operation_id = "remove_project_member",
    tag = "Project Members",
    summary = "プロジェクトメンバーを削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        (status = 409, description = "最後の在籍 Admin は削除できません（共有プロジェクトの最後のメンバーを外す場合を除く）", body = ServerError),
        CrudErrors,
    )
)]
pub async fn remove_member(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, member_user_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(Scope::WriteProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    service::project_members::remove_member(
        &state.db,
        tenant_id.into(),
        project_id.into(),
        auth.user_id,
        member_user_id,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
