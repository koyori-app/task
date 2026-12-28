//! プロジェクトの公開読み取りの設定・表示制限・匿名の回数制限。

use common::cache::redis::RedisConnection;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QuerySelect, TransactionTrait, prelude::Uuid,
};

use crate::access::{AccessSubject, authorize_tenant, tenant_role};
use crate::audit::{self, AuditOrigin};
use crate::db_handle::DbConn;
use crate::error::AppError;
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use crate::project_members::{
    lock_membership_changes, project_admin_ground, require_project_admin,
};
use entity::{projects, task_comments, tasks, tenants};
use payload::projects::{ProjectPublicAccessRequest, ProjectPublicAccessResponse};
use payload::tasks::Visibility;
use payload::tenants::TenantPublicProjects;

/// テナントの公開許可を切り替える。ロックの中でオーナーか確かめ直す。
pub async fn set_tenant_public_projects(
    db: &impl DbConn<Conn = DatabaseConnection>,
    subject: AccessSubject,
    tenant_id: Uuid,
    enabled: bool,
    origin: AuditOrigin,
) -> Result<TenantPublicProjects, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    lock_membership_changes(&txn, tenant_id).await?;
    let role = tenant_role(&txn, tenant_id, subject.user_id).await?;
    if !role.is_some_and(|role| role.is_owner()) {
        return Err(AppError::Forbidden);
    }
    let tenant = crate::tenants::find(&txn, tenant_id).await?;
    let before = tenant.allow_public_projects;
    let mut active: tenants::ActiveModel = tenant.into();
    active.allow_public_projects = Set(enabled);
    active.update(&txn).await?;
    if before != enabled {
        audit::record(
            &txn,
            subject.user_id,
            "tenant.public_projects.update",
            "tenant",
            &tenant_id.to_string(),
            Some(tenant_id),
            Some(serde_json::json!({ "before": before, "after": enabled })),
            origin,
        )
        .await?;
    }
    txn.commit().await?;
    Ok(TenantPublicProjects {
        allow_public_projects: enabled,
    })
}

/// 管理用の公開設定の取得。プロジェクトの Admin 以上だけが見られる。
pub async fn get_project_public_access(
    db: &impl DbConn<Conn = DatabaseConnection>,
    actor_id: Uuid,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<ProjectPublicAccessResponse, AppError> {
    let db = db.conn();
    let project = crate::projects::find_project(db, tenant_id, project_id).await?;
    require_project_admin(db, tenant_id, project_id, actor_id).await?;
    let tenant = crate::tenants::find(db, tenant_id).await?;
    Ok(response(&project, tenant.allow_public_projects))
}

fn response(project: &projects::Model, allow_public_projects: bool) -> ProjectPublicAccessResponse {
    ProjectPublicAccessResponse {
        is_public: project.is_public,
        public_attachments: project.public_attachments,
        public_reviews: project.public_reviews,
        allow_public_projects,
    }
}

/// プロジェクトの公開設定を更新する。所属変更と同じテナント行で直列化し、ロック後に
/// 権限と対象を読み直してから 3 列だけを更新する。上位の許可が切れていても値を保存する。
pub async fn set_project_public_access(
    db: &impl DbConn<Conn = DatabaseConnection>,
    subject: AccessSubject,
    tenant_id: Uuid,
    project_id: Uuid,
    request: ProjectPublicAccessRequest,
    origin: AuditOrigin,
) -> Result<ProjectPublicAccessResponse, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    lock_membership_changes(&txn, tenant_id).await?;
    require_project_admin(&txn, tenant_id, project_id, subject.user_id).await?;
    let project = crate::project_icon::lock_project(&txn, tenant_id, project_id).await?;
    if project.is_personal()
        && (request.is_public || request.public_attachments || request.public_reviews)
    {
        return Err(AppError::BadRequestDetail("personal-project-public".into()));
    }
    let tenant = crate::tenants::find(&txn, tenant_id).await?;
    let flags = |p: &projects::Model| {
        serde_json::json!({
            "is_public": p.is_public,
            "public_attachments": p.public_attachments,
            "public_reviews": p.public_reviews,
        })
    };
    let before = flags(&project);
    let mut active: projects::ActiveModel = project.into();
    active.is_public = Set(request.is_public);
    active.public_attachments = Set(request.public_attachments);
    active.public_reviews = Set(request.public_reviews);
    let updated = active.update(&txn).await?;
    let after = flags(&updated);
    if before != after {
        audit::record(
            &txn,
            subject.user_id,
            "tenant.project.public_access.update",
            "project",
            &project_id.to_string(),
            Some(tenant_id),
            Some(serde_json::json!({ "before": before, "after": after })),
            origin,
        )
        .await?;
    }
    txn.commit().await?;
    Ok(response(&updated, tenant.allow_public_projects))
}

/// タスクまたはコメントの表示制限を切り替える。`comment_id` が `None` ならタスク。
///
/// 所属変更と同じロックを取り、ロック後に所属を認可し直す。タスクは作成者かプロジェクト
/// Admin 以上、コメントは投稿者かプロジェクト Admin 以上が変えられる。
/// 値が変わったときだけ、同じトランザクションで活動 `visibility_changed` と監査ログを書く。
#[allow(clippy::too_many_arguments)]
pub async fn set_visibility(
    db: &impl DbConn<Conn = DatabaseConnection>,
    subject: AccessSubject,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    comment_id: Option<Uuid>,
    visibility: Visibility,
    origin: AuditOrigin,
) -> Result<Visibility, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    lock_membership_changes(&txn, tenant_id).await?;
    authorize_tenant(&txn, subject, tenant_id, Some(project_id)).await?;
    let task = tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let admin = project_admin_ground(&txn, tenant_id, project_id, subject.user_id)
        .await?
        .is_some();
    let members_only = visibility.members_only;
    // 比べるのはロック後に読んだ値。同じ値の要求は書かず、同時に 2 本来ても記録は 1 行
    let (action, resource_type, resource_id) = match comment_id {
        None => {
            if task.created_by != subject.user_id && !admin {
                return Err(AppError::Forbidden);
            }
            if task.members_only == members_only {
                txn.commit().await?;
                return Ok(visibility);
            }
            let mut active: tasks::ActiveModel = task.into();
            active.members_only = Set(members_only);
            active.update(&txn).await?;
            ("task.visibility.update", "task", task_id)
        }
        Some(comment_id) => {
            let comment = task_comments::Entity::find_by_id(comment_id)
                .filter(task_comments::Column::TaskId.eq(task_id))
                .filter(task_comments::Column::DeletedAt.is_null())
                .lock(LockType::Update)
                .one(&txn)
                .await?
                .ok_or(AppError::NotFound)?;
            if comment.user_id != subject.user_id && !admin {
                return Err(AppError::Forbidden);
            }
            if comment.members_only == members_only {
                txn.commit().await?;
                return Ok(visibility);
            }
            let mut active: task_comments::ActiveModel = comment.into();
            active.members_only = Set(members_only);
            active.update(&txn).await?;
            ("task.comment.visibility.update", "task_comment", comment_id)
        }
    };
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(subject.user_id),
        notify: false,
    };
    dispatch(
        &txn,
        &ctx,
        TaskEvent::VisibilityChanged {
            members_only,
            comment_id,
        },
    )
    .await?;
    audit::record(
        &txn,
        subject.user_id,
        action,
        resource_type,
        &resource_id.to_string(),
        Some(tenant_id),
        Some(serde_json::json!({
            "tenant_id": tenant_id,
            "project_id": project_id,
            "task_id": task_id,
            "before": { "members_only": !members_only },
            "after": { "members_only": members_only },
        })),
        origin,
    )
    .await?;
    txn.commit().await?;
    Ok(visibility)
}

const KEY_PUBLIC_READ_RL: &str = "public:read_rl:";
/// 匿名の読み取りの上限（接続元ごと・全公開対象の合計）。60 秒に 60 要求。
const PUBLIC_READ_RATE_LIMIT: i64 = 60;
const PUBLIC_READ_RATE_WINDOW_SECS: i64 = 60;

/// 匿名読み取りの固定窓レート制限。超過は `TooManyRequestsRetryAfter(窓の残り秒)`。
/// キーには接続元 IP（不明は `unknown`）だけを使う。
pub async fn try_acquire_public_read(
    redis: &RedisConnection,
    client_key: &str,
) -> Result<(), AppError> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let key = format!("{KEY_PUBLIC_READ_RL}{client_key}");
    let (count, _, ttl): (i64, i64, i64) = redis::pipe()
        .atomic()
        .cmd("INCR")
        .arg(&key)
        .cmd("EXPIRE")
        .arg(&key)
        .arg(PUBLIC_READ_RATE_WINDOW_SECS)
        .arg("NX")
        .cmd("TTL")
        .arg(&key)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis public read rate limit: {e}"))?;
    if count <= PUBLIC_READ_RATE_LIMIT {
        return Ok(());
    }
    Err(AppError::TooManyRequestsRetryAfter(
        ttl.clamp(1, PUBLIC_READ_RATE_WINDOW_SECS) as u64,
    ))
}
