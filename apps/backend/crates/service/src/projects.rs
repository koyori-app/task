//! プロジェクト本体の作成・一覧・更新・削除。

use std::collections::HashSet;

use sea_orm::prelude::Uuid;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, PaginatorTrait, QueryFilter, TransactionTrait,
};

use crate::access::{listable_projects, visible_project_ids};
use crate::db::is_postgres_unique_violation;
use crate::drive::is_tenant_owner;
use crate::error::AppError;
use crate::forge::integration::{ForgejoIntegration, GitlabIntegration};
use crate::project_icon;
use crate::project_members::{lock_membership_changes, require_project_admin};
use crate::project_responses::{build_project_response, build_project_responses};
use crate::storage::StorageBackend;
use entity::{drive_folders, project_members, project_statuses, projects};
use payload::projects::*;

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

/// テナントのプロジェクトを 1 件読む。無ければ `NotFound`。
pub async fn find_project<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<projects::Model, AppError> {
    projects::Entity::find_by_id(id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// プロジェクトを、ドライブのフォルダー・既定のステータス・既定の種別ごと作る。
pub async fn create_project(
    db: &DatabaseConnection,
    tenant_id: Uuid,
    user_id: Uuid,
    payload: CreateProjectRequest,
) -> Result<ProjectResponse, AppError> {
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
        let txn = db.begin().await?;
        let project = projects::ActiveModel {
            id: Set(Uuid::new_v4()),
            name: Set(payload.name.clone()),
            description: Set(payload.description.clone()),
            tenant_id: Set(tenant_id),
            icon_emoji: Set(payload.icon_emoji.clone()),
            icon_url: Set(payload.icon_url.clone()),
            icon_storage_key: Set(None),
            key: Set(key.clone()),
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
        created_by: Set(user_id),
        created_at: Set(chrono::Utc::now().into()),
    };
    drive_folder.insert(&txn).await?;
    seed_default_statuses(&txn, model.id).await?;
    crate::task_types::seed_default_task_types(&txn, model.id).await?;
    txn.commit().await?;

    build_project_response(db, model).await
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

/// 利用者に見せるプロジェクトの一覧（個人プロジェクトを除く）。
pub async fn list_projects<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
    guest_project_ids: Option<HashSet<Uuid>>,
) -> Result<Vec<ProjectResponse>, AppError> {
    // project-only の客分には、明示 member の project だけに絞って返す（公開 project は
    // 含めぬ）。frontend の project 解決（projectKey→UUID）がこの一覧に依存するため、
    // 403 ではなく絞って開く（docs/dev/design/tenant-project-authz.md）
    if let Some(guest_project_ids) = guest_project_ids {
        let list = listable_projects(tenant_id)
            .filter(projects::Column::Id.is_in(guest_project_ids.into_iter().collect::<Vec<_>>()))
            .all(db)
            .await?;
        return build_project_responses(db, list).await;
    }
    if is_tenant_owner(db, tenant_id, user_id).await? {
        let list = listable_projects(tenant_id).all(db).await?;
        return build_project_responses(db, list).await;
    }

    // テナントメンバーには、メンバーを 1 人も指定していないプロジェクトと
    // 自分が指定されたプロジェクトを返す（#568）
    let candidates = listable_projects(tenant_id).all(db).await?;

    let visible_ids =
        visible_project_ids(db, candidates.iter().map(|p| p.id).collect(), user_id).await?;
    let visible: Vec<_> = candidates
        .into_iter()
        .filter(|p| visible_ids.contains(&p.id))
        .collect();
    build_project_responses(db, visible).await
}

/// プロジェクトの名前・説明・アイコン・継承を更新する。`project` は [`find_project`] で読んだ行。
/// 本体を変えてよい人かは呼び出し側が先に確かめる。継承の切り替えはここでロックの中で確かめる。
pub async fn update_project(
    db: &DatabaseConnection,
    storage: &dyn StorageBackend,
    project: &projects::Model,
    user_id: Uuid,
    payload: UpdateProjectRequest,
) -> Result<ProjectResponse, AppError> {
    let (tenant_id, id) = (project.tenant_id, project.id);
    let txn = db.begin().await?;
    if let Some(inherit) = payload.inherit_tenant_members {
        // 個人プロジェクトは継承の対象外（本人だけが入れる）
        if project.is_personal() {
            return Err(AppError::BadRequestDetail(
                "personal-project-inheritance".into(),
            ));
        }
        // 入れる人を変える操作なので、メンバーの追加や削除と同じロックの中で、同じ人に許す
        lock_membership_changes(&txn, tenant_id).await?;
        require_project_admin(&txn, tenant_id, id, user_id).await?;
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
        project_icon::delete_object(storage, &key).await;
    }
    build_project_response(db, updated).await
}

/// プロジェクトを消し、アップロードした画像も消す。消す前に読んだ Forgejo / GitLab の連携行を返す
/// （Webhook の片付けは呼び出し側がする）。
pub async fn delete_project(
    db: &DatabaseConnection,
    storage: &dyn StorageBackend,
    tenant_id: Uuid,
    id: Uuid,
) -> Result<(Option<ForgejoIntegration>, Option<GitlabIntegration>), AppError> {
    // 画像の差し替えと競っても、消す行が持っていた画像を消せるよう、行をロックして読み直す
    let txn = db.begin().await?;
    let project = project_icon::lock_project(&txn, tenant_id, id).await?;
    // Forgejo の hook は消した後に片付ける（連携行は CASCADE で消える）
    let forgejo = crate::forge::integration::find_forgejo_for_project(&txn, id).await?;
    // GitLab の Webhook は消した後に片付ける（連携行は CASCADE で消える）
    let gitlab = crate::forge::integration::find_gitlab_for_project(&txn, id).await?;
    projects::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    if let Some(key) = project.icon_storage_key {
        project_icon::delete_object(storage, &key).await;
    }
    Ok((forgejo, gitlab))
}
