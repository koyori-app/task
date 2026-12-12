use axum::{
    Json,
    extract::{Path, Request, State},
    http::StatusCode,
    response::Response,
};
use axum_valid::Valid;
use sea_orm::prelude::Uuid;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
    TransactionTrait,
};

use crate::AppState;
use crate::auth_helpers::{
    is_tenant_owner, require_tenant_admin, require_tenant_owner, visible_project_ids,
};
use crate::error::{AppError, ServerError};
use crate::extractors::AuthUser;
use crate::handlers::project_members::{lock_membership_changes, require_project_admin};
use crate::handlers::tenants::{icon_response, read_icon_file};
use crate::openapi::CrudErrors;
use entity::{drive_folders, project_members, project_statuses, projects, scopes::Scope};
use payload::projects::*;
use service::db::is_postgres_unique_violation;
use service::project_icon;

/// プロジェクト本体の更新・削除を許す人。共有プロジェクトはオーナー + テナント `Admin`、
/// 個人プロジェクト（Inbox）はオーナーのみ。テナント `Admin` は明示 ACE で他人の Inbox に
/// 入れることがあるので、テナントロールだけで本体を触れないよう `is_personal` で切る。
async fn require_project_manager<C: sea_orm::ConnectionTrait>(
    db: &C,
    project: &projects::Model,
    user_id: Uuid,
) -> Result<(), AppError> {
    if project.is_personal {
        require_tenant_owner(db, project.tenant_id, user_id).await
    } else {
        require_tenant_admin(db, project.tenant_id, user_id).await
    }
}

fn generate_project_key(name: &str) -> String {
    let upper: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .take(10)
        .collect();
    if upper.is_empty() {
        "PROJ".to_string()
    } else {
        upper
    }
}

fn validate_project_key(key: &str) -> bool {
    let chars: Vec<char> = key.chars().collect();
    (chars.len() >= 2 && chars.len() <= 10)
        && chars[0].is_ascii_uppercase()
        && chars[1..]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() && (c.is_ascii_uppercase() || c.is_ascii_digit()))
}

const INVALID_PROJECT_KEY_MESSAGE: &str = "key は 2〜10 文字で、先頭は大文字英字、残りは大文字英字または数字で入力してください（例: ENG, BACK）";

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
    let explicit_key = payload.key;
    let mut key = match explicit_key.as_ref() {
        Some(k) if validate_project_key(k) => k.clone(),
        Some(_) => {
            return Err(AppError::BadRequestDetail(
                INVALID_PROJECT_KEY_MESSAGE.into(),
            ));
        }
        None => {
            let generated = generate_project_key(&payload.name);
            if validate_project_key(&generated) {
                generated
            } else {
                "PROJ".to_string()
            }
        }
    };
    let (txn, model) = loop {
        // UNIQUE 違反で Postgres がトランザクションを中止するので、試行ごとに張り直す
        let txn = state.db.begin().await?;
        let project = projects::ActiveModel {
            id: Set(Uuid::new_v4()),
            name: Set(payload.name.clone()),
            description: Set(payload.description.clone()),
            tenant_id: Set(tenant_id),
            icon_emoji: Set(payload.icon_emoji.clone()),
            icon_url: Set(payload.icon_url.clone()),
            icon_storage_key: Set(None),
            key: Set(key.clone()),
            is_personal: Set(false),
            personal_owner_id: Set(None),
            inherit_tenant_members: Set(true),
            default_status_id: Set(None),
            default_done_status_id: Set(None),
        };
        match project.insert(&txn).await {
            Ok(model) => break (txn, model),
            Err(e) if explicit_key.is_none() && is_postgres_unique_violation(&e) => {
                txn.rollback().await?;
                let suffix = Uuid::new_v4().simple().to_string().to_ascii_uppercase();
                let suffix = &suffix[..4];
                let max_base = 10usize.saturating_sub(suffix.len()).max(2);
                key = format!("{}{}", &key[..key.len().min(max_base)], suffix);
                if !validate_project_key(&key) {
                    return Err(AppError::Conflict);
                }
            }
            Err(e) => return Err(e.into()),
        }
    };

    let drive_folder = drive_folders::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(model.name.clone()),
        parent_id: Set(None),
        tenant_id: Set(tenant_id),
        project_id: Set(Some(model.id)),
        created_by: Set(auth.user_id),
        created_at: Set(chrono::Utc::now().into()),
    };
    drive_folder.insert(&txn).await?;
    seed_default_statuses(&txn, model.id).await?;
    service::task_types::seed_default_task_types(&txn, model.id).await?;
    txn.commit().await?;

    let response = service::project_responses::build_project_response(&state.db, model).await?;
    Ok((StatusCode::CREATED, Json(response)))
}

/// 新規プロジェクトに既定のワークフローステータスを seed する（#368）。
/// personal project 側（my_tasks の seed_personal_project_defaults）と異なり、
/// 通常プロジェクトはカンバン前提の 5 ステータスを用意する。
async fn seed_default_statuses(
    txn: &sea_orm::DatabaseTransaction,
    project_id: Uuid,
) -> Result<(), AppError> {
    use project_statuses::StatusCategory::{Done, InProgress, Review, Todo};
    let defaults = [
        ("Backlog", "#94a3b8", Todo),
        ("Todo", "#3b82f6", Todo),
        ("In Progress", "#f59e0b", InProgress),
        ("In Review", "#a855f7", Review),
        ("Done", "#22c55e", Done),
    ];
    let (mut default_status, mut default_done) = (None, None);
    for (position, (name, color, category)) in defaults.into_iter().enumerate() {
        let id = Uuid::new_v4();
        project_statuses::ActiveModel {
            id: Set(id),
            project_id: Set(project_id),
            name: Set(name.into()),
            color: Set(color.into()),
            position: Set(position as i16),
            category: Set(category),
            created_at: Set(chrono::Utc::now().into()),
        }
        .insert(txn)
        .await?;
        match name {
            "Todo" => default_status = Some(id),
            "Done" => default_done = Some(id),
            _ => {}
        }
    }
    projects::Entity::update_many()
        .col_expr(
            projects::Column::DefaultStatusId,
            Expr::value(default_status),
        )
        .col_expr(
            projects::Column::DefaultDoneStatusId,
            Expr::value(default_done),
        )
        .filter(projects::Column::Id.eq(project_id))
        .exec(txn)
        .await?;
    Ok(())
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
    // project-only の客分には、明示 member の project だけに絞って返す（公開 project は
    // 含めぬ）。frontend の project 解決（projectKey→UUID）がこの一覧に依存するため、
    // 403 ではなく絞って開く（docs/dev/design/tenant-project-authz.md）
    if let Some(guest_project_ids) = auth
        .ensure_tenant_access_or_guest_scope(&state, tenant_id)
        .await?
    {
        let list = projects::Entity::find()
            .filter(projects::Column::TenantId.eq(tenant_id))
            .filter(projects::Column::IsPersonal.eq(false))
            .filter(projects::Column::Id.is_in(guest_project_ids.into_iter().collect::<Vec<_>>()))
            .all(&state.db)
            .await?;
        return Ok(Json(
            service::project_responses::build_project_responses(&state.db, list).await?,
        ));
    }
    if is_tenant_owner(&state.db, tenant_id, auth.user_id).await? {
        let list = projects::Entity::find()
            .filter(projects::Column::TenantId.eq(tenant_id))
            .filter(projects::Column::IsPersonal.eq(false))
            .all(&state.db)
            .await?;
        return Ok(Json(
            service::project_responses::build_project_responses(&state.db, list).await?,
        ));
    }

    // テナントメンバーには、メンバーを 1 人も指定していないプロジェクトと
    // 自分が指定されたプロジェクトを返す（#568）
    let candidates = projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(projects::Column::IsPersonal.eq(false))
        .all(&state.db)
        .await?;

    let visible_ids = visible_project_ids(
        &state.db,
        candidates.iter().map(|p| p.id).collect(),
        auth.user_id,
    )
    .await?;
    let visible: Vec<_> = candidates
        .into_iter()
        .filter(|p| visible_ids.contains(&p.id))
        .collect();
    Ok(Json(
        service::project_responses::build_project_responses(&state.db, visible).await?,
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
    auth: AuthUser,
    Path((tenant_id, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<ProjectResponse>, AppError> {
    auth.require_scope(Scope::ReadProject)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(id))
        .await?;
    let project = projects::Entity::find_by_id(id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(Json(
        service::project_responses::build_project_response(&state.db, project).await?,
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
    let project = projects::Entity::find_by_id(id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let changes_profile = payload.name.is_some()
        || payload.description.is_some()
        || payload.icon_emoji.is_some()
        || payload.icon_url.is_some()
        || payload.clear_icon_emoji
        || payload.clear_icon_url;
    // 継承の切り替えだけの更新は、プロジェクトのメンバーを変えられる人に許す（下で検める）
    if changes_profile || payload.inherit_tenant_members.is_none() {
        require_project_manager(&state.db, &project, auth.user_id).await?;
    }

    let txn = state.db.begin().await?;
    if let Some(inherit) = payload.inherit_tenant_members {
        // 個人プロジェクトは継承の対象外（本人だけが入れる）
        if project.is_personal {
            return Err(AppError::BadRequestDetail(
                "personal-project-inheritance".into(),
            ));
        }
        // 入れる人を変える操作なので、メンバーの追加や削除と同じロックの中で、同じ人に許す
        lock_membership_changes(&txn, tenant_id).await?;
        require_project_admin(&txn, tenant_id, id, auth.user_id).await?;
        // メンバーが一人も載っていないのに継承を切ると、オーナーのほかは誰も入れなくなる
        if !inherit
            && project_members::Entity::find()
                .filter(project_members::Column::ProjectId.eq(id))
                .count(&txn)
                .await?
                == 0
        {
            return Err(AppError::BadRequestDetail(
                "inheritance-needs-members".into(),
            ));
        }
    }
    // テナントの行（上の lock_membership_changes）の後に取る。テナントの削除と同じ順
    let project = project_icon::lock_project(&txn, tenant_id, id).await?;
    let old_icon_url = project.icon_url.clone();
    let old_icon_key = project.icon_storage_key.clone();
    let mut active: projects::ActiveModel = project.into();
    if let Some(inherit) = payload.inherit_tenant_members {
        active.inherit_tenant_members = Set(inherit);
    }
    if let Some(name) = payload.name {
        active.name = Set(name);
    }
    if let Some(description) = payload.description {
        active.description = Set(description);
    }
    if payload.clear_icon_emoji {
        active.icon_emoji = Set(None);
    } else if let Some(icon_emoji) = payload.icon_emoji {
        active.icon_emoji = Set(Some(icon_emoji));
    }
    let icon_url = if payload.clear_icon_url {
        None
    } else {
        payload.icon_url.or_else(|| old_icon_url.clone())
    };
    // 画像を外すか別の URL にしたら、アップロードした画像は確定の後に消す
    let mut stale_icon_key = None;
    if icon_url != old_icon_url {
        active.icon_url = Set(icon_url);
        active.icon_storage_key = Set(None);
        stale_icon_key = old_icon_key;
    }
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    if let Some(key) = stale_icon_key {
        project_icon::delete_object(state.storage.as_ref(), &key).await;
    }
    Ok(Json(
        service::project_responses::build_project_response(&state.db, updated).await?,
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
    let project = projects::Entity::find_by_id(id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    require_project_manager(&state.db, &project, auth.user_id).await?;
    // 画像の差し替えと競っても、消す行が持っていた画像を消せるよう、行をロックして読み直す
    let txn = state.db.begin().await?;
    let project = project_icon::lock_project(&txn, tenant_id, id).await?;
    // Forgejo の hook は消した後に片付ける（連携行は CASCADE で消える）
    let forgejo = service::forge::integration::find_forgejo_for_project(&txn, id).await?;
    // GitLab の Webhook は消した後に片付ける（連携行は CASCADE で消える）
    let gitlab = service::forge::integration::find_gitlab_for_project(&txn, id).await?;
    projects::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    if let Some(key) = project.icon_storage_key {
        project_icon::delete_object(state.storage.as_ref(), &key).await;
    }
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
    let project = projects::Entity::find_by_id(id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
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
