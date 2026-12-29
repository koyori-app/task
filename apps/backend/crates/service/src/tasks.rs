//! タスクの共通ロジック。

use std::collections::HashSet;

use crate::db_handle::DbConn;
use chrono::NaiveDate;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait, FromQueryResult,
    QueryOrder, QuerySelect, Statement, TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
};

use common::error::AppError;
use entity::{labels, milestones, project_task_counters, sprints, task_assignees, tasks};
use payload::tasks::{BulkCreateTasksRequest, CreateTaskRequest};
use sea_orm::{ColumnTrait, QueryFilter};

use crate::access::{is_tenant_admin, require_assignable};
use crate::custom_fields::{ensure_required_custom_fields, upsert_task_custom_field_values};
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use crate::task_activities::extract_mentions;

/// プロジェクト内の次の連番を採番する。
/// 行ロックで直列化するため、必ずトランザクション上で呼ぶこと。
pub async fn next_seq_id<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<i32, sea_orm::DbErr> {
    let counter = lock_task_counter(db, project_id).await?;
    let new_seq = counter.last_seq + 1;
    let mut active: project_task_counters::ActiveModel = counter.into();
    active.last_seq = Set(new_seq);
    Ok(active.update(db).await?.last_seq)
}

/// 採番カウンター行を、番号を進めずに `FOR UPDATE` でロックして返す。
/// 行が無ければ 0 で作ってからロックするので、プロジェクトで最初の作成同士も
/// INSERT の衝突にならず、ここで直列化される。
/// 一括作成は sprint をまとめてロックする前に呼び、単体作成と同じ
/// 「カウンター → sprint」の順に揃える。
pub async fn lock_task_counter<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<project_task_counters::Model, sea_orm::DbErr> {
    crate::db::execute_bound(
        db,
        "INSERT INTO project_task_counters (project_id, last_seq) VALUES ($1, 0) \
         ON CONFLICT (project_id) DO NOTHING",
        vec![project_id.into()],
    )
    .await?;
    project_task_counters::Entity::find_by_id(project_id)
        .lock(LockType::Update)
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound("project_task_counters".to_string()))
}

/// 単体作成の本体の文脈（認可済みのテナント・プロジェクト・実行者）。
pub struct CreateTaskContext {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub actor_id: Uuid,
    /// 作成の経路。サーバーが要求の認証の方式から決める（本文からは受け取らない）
    pub created_via: tasks::TaskCreatedVia,
}

/// 作成時の締切（Soft / Hard）と開始予定日。リクエストに無い項目は親の値を初期値にする。
/// 片方の締切だけを指定し、親から引き継ぐもう片方と Soft < Hard にならないときは、
/// 引き継ぐ側を入れない（指定された値を優先し、引き継ぎで 400 を増やさない）。
fn schedule_with_parent_defaults(
    soft: Option<DateTimeWithTimeZone>,
    hard: Option<DateTimeWithTimeZone>,
    planned_start_on: Option<NaiveDate>,
    parent: Option<&tasks::Model>,
) -> (
    Option<DateTimeWithTimeZone>,
    Option<DateTimeWithTimeZone>,
    Option<NaiveDate>,
) {
    let Some(parent) = parent else {
        return (soft, hard, planned_start_on);
    };
    let planned_start_on = planned_start_on.or(parent.planned_start_on);
    let (soft, hard) = match (soft, hard) {
        (Some(s), Some(h)) => (Some(s), Some(h)),
        (None, None) => (parent.soft_deadline, parent.hard_deadline),
        (Some(s), None) => (Some(s), parent.hard_deadline.filter(|ph| s < *ph)),
        (None, Some(h)) => (parent.soft_deadline.filter(|ps| *ps < h), Some(h)),
    };
    (soft, hard, planned_start_on)
}

/// 単体作成の本体。検証・採番・担当者・ラベル・カスタムフィールド・
/// メンション通知・アクティビティ・Webhook まで行う。
/// 呼び出し側がトランザクションを開き、commit する（採番の行ロックのため）。
pub async fn create_task_in_txn<C: ConnectionTrait>(
    txn: &C,
    ctx: &CreateTaskContext,
    payload: CreateTaskRequest,
) -> Result<tasks::Model, AppError> {
    create_task_with(txn, ctx, payload, None).await
}

/// `auto_progress` は、一括作成が全件に使う「完了時に進捗を 100% にする」の値。`None` なら要るときに読む
async fn create_task_with<C: ConnectionTrait>(
    txn: &C,
    ctx: &CreateTaskContext,
    mut payload: CreateTaskRequest,
    auto_progress: Option<bool>,
) -> Result<tasks::Model, AppError> {
    if let (Some(s), Some(h)) = (payload.soft_deadline, payload.hard_deadline)
        && s >= h
    {
        return Err(AppError::BadRequest);
    }

    // 移す先のステータス行を採番の行より先に KEY SHARE で取る（分類の変更と同じ向き）
    let status = crate::statuses::lock_status(txn, ctx.project_id, payload.status_id)
        .await?
        .ok_or(AppError::NotFound)?;

    // parent_task_id / milestone_id が同一プロジェクトに属することを検証
    let parent = match payload.parent_task_id {
        Some(pid) => Some(
            tasks::Entity::find_by_id(pid)
                .filter(tasks::Column::ProjectId.eq(ctx.project_id))
                .filter(tasks::Column::DeletedAt.is_null())
                .one(txn)
                .await?
                .ok_or(AppError::NotFound)?,
        ),
        None => None,
    };
    if let Some(mid) = payload.milestone_id {
        milestones::Entity::find_by_id(mid)
            .filter(milestones::Column::ProjectId.eq(ctx.project_id))
            .one(txn)
            .await?
            .ok_or(AppError::NotFound)?;
    }
    if let Some(tid) = payload.task_type_id {
        // 確かめるだけで、ロックは取らない（`milestone_id` と同じ。service::task_types の方針）。確認のあとに
        // 削除されたら FK が挿入を弾き、assignment_error が 404 にする
        crate::task_types::find_in_project(txn, ctx.project_id, tid).await?;
    }
    // 採番(カウンター行ロック)を sprint の FOR UPDATE より前に取る。ロック順を「カウンター → sprint」に
    // 固定し、一括作成と単体作成の同時実行でのデッドロックを避ける(ロールバックで番号も戻る)。
    let seq_id = next_seq_id(txn, ctx.project_id).await?;
    if let Some(sid) = payload.sprint_id {
        let sprint = sprints::Entity::find_by_id(sid)
            .filter(sprints::Column::ProjectId.eq(ctx.project_id))
            .lock(LockType::Update)
            .one(txn)
            .await?
            .ok_or(AppError::NotFound)?;
        if sprint.status == sprints::SprintStatus::Completed {
            return Err(AppError::Conflict);
        }
    }

    let (soft_deadline, hard_deadline, planned_start_on) = schedule_with_parent_defaults(
        payload.soft_deadline.map(Into::into),
        payload.hard_deadline.map(Into::into),
        payload.planned_start_on,
        parent.as_ref(),
    );

    let mut active = tasks::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(ctx.project_id),
        seq_id: Set(seq_id),
        title: Set(payload.title),
        description: Set(payload.description),
        status_id: Set(payload.status_id),
        priority: Set(payload.priority.unwrap_or(tasks::TaskPriority::Medium)),
        progress_pct: Set(payload.progress_pct.unwrap_or(0)),
        progress_before_done: Set(None),
        parent_task_id: Set(payload.parent_task_id),
        milestone_id: Set(payload.milestone_id),
        task_type_id: Set(payload.task_type_id),
        sprint_id: Set(payload.sprint_id),
        soft_deadline: Set(soft_deadline),
        hard_deadline: Set(hard_deadline),
        planned_start_on: Set(planned_start_on),
        require_all_assignees_done: Set(payload.require_all_assignees_done),
        members_only: Set(payload.members_only),
        created_via: Set(Some(ctx.created_via)),
        estimated_minutes: Set(payload.estimated_minutes),
        is_archived: Set(false),
        created_by: Set(ctx.actor_id),
        created_at: Set(chrono::Utc::now().into()),
        updated_at: Set(chrono::Utc::now().into()),
        completed_at: Set(crate::statuses::completed_at_in(&status, None)),
        deleted_at: Set(None),
    };
    let auto_progress = status.is_done()
        && match auto_progress {
            Some(value) => value,
            None => crate::task_progress::enabled(txn, ctx.project_id).await?,
        };
    crate::task_progress::apply(
        &mut active,
        Some((false, status.is_done())),
        auto_progress,
        None,
    );
    let model = active
        .insert(txn)
        .await
        .map_err(crate::task_types::assignment_error)?;

    let mut seen = HashSet::new();
    payload.assignees.retain(|a| seen.insert(a.user_id));

    for a in &payload.assignees {
        require_assignable(txn, ctx.tenant_id, ctx.project_id, a.user_id).await?;
        task_assignees::ActiveModel {
            id: Set(Uuid::new_v4()),
            task_id: Set(model.id),
            user_id: Set(a.user_id),
            role: Set(a.role.clone()),
            assigned_at: Set(chrono::Utc::now().into()),
            completed_at: Set(None),
        }
        .insert(txn)
        .await?;
    }
    // 作成直後の担当者はみな未完了なので、全員の完了が必要なら完了ステータスでは作れない
    if status.is_done() {
        crate::task_completion::ensure_can_enter_done(txn, &model).await?;
    }
    let unique_label_ids: Vec<Uuid> = {
        let mut v = payload.label_ids.clone();
        v.sort();
        v.dedup();
        v
    };
    if !unique_label_ids.is_empty() {
        let labels_in_project = labels::Entity::find()
            .filter(labels::Column::Id.is_in(unique_label_ids.clone()))
            .filter(labels::Column::ProjectId.eq(ctx.project_id))
            .all(txn)
            .await?;
        if labels_in_project.len() != unique_label_ids.len() {
            return Err(AppError::BadRequest);
        }
    }
    for lid in &unique_label_ids {
        crate::task_update::insert_task_label(txn, model.id, *lid).await?;
    }

    if status.is_done() {
        ensure_required_custom_fields(
            txn,
            ctx.project_id,
            model.id,
            Some(&payload.custom_field_values),
        )
        .await?;
    }
    upsert_task_custom_field_values(txn, ctx.project_id, model.id, &payload.custom_field_values)
        .await?;

    // 説明文のメンション。宛先の境はコメントと同じ（`service::mentions`）。自分自身は通知しない
    let mentioned = match model.description.as_deref() {
        Some(description) => extract_mentions(txn, description, ctx.project_id).await?,
        None => vec![],
    };
    let event_ctx = TaskEventContext {
        project_id: ctx.project_id,
        task_id: model.id,
        actor_id: Some(ctx.actor_id),
        notify: true,
    };
    let event = TaskEvent::Created {
        task: &model,
        status_name: &status.name,
        assignees: &payload.assignees,
        mentioned: &mentioned,
    };
    dispatch(txn, &event_ctx, event).await?;
    Ok(model)
}

/// 類似タスク候補の 1 件（docs/dev/design/task-similarity-search.md の「service」）。
#[derive(Debug, FromQueryResult)]
pub struct SimilarTask {
    pub id: Uuid,
    pub seq_id: i32,
    pub title: String,
    pub score: f32,
}

/// 同一プロジェクト内で title が `text` に trigram で似ているタスクを類似度の高い順に返す。
/// `text` は trim 済み・非空であること。
pub async fn find_similar(
    db: &impl ConnectionTrait,
    project_id: Uuid,
    text: &str,
    exclude_task_id: Option<Uuid>,
    limit: u64,
) -> Result<Vec<SimilarTask>, DbErr> {
    SimilarTask::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        r#"
        SELECT id, seq_id, title, similarity(title, $2)::real AS score
        FROM tasks
        WHERE project_id = $1
          AND deleted_at IS NULL
          AND ($3::uuid IS NULL OR id <> $3)
          AND title % $2
        -- score の同値で順序が揺れないよう id で固定（search_tasks と同じ理由）
        ORDER BY score DESC, id ASC
        LIMIT $4
        "#,
        [
            project_id.into(),
            text.into(),
            exclude_task_id.into(),
            (limit as i64).into(),
        ],
    ))
    .all(db)
    .await
}

/// 表示用のテナント ID とプロジェクトキーから、両方の ID を引く。見つからなければ `NotFound`。
pub async fn find_project_by_display_ids<C: DbConn>(
    db: &C,
    display_id: &str,
    project_key: &str,
) -> Result<(Uuid, Uuid), AppError> {
    let db = db.conn();
    let tenant = entity::tenants::Entity::find()
        .filter(entity::tenants::Column::DisplayId.eq(display_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let project = crate::access::listable_projects(tenant.id)
        .filter(entity::projects::Column::Key.eq(project_key))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((tenant.id, project.id))
}

/// [`find_project_by_display_ids`] の、公開が効いているプロジェクトだけを引く版（`/v1/public` の逆引き）。
/// 非公開と不在をどちらも `NotFound` にし、トークンの束縛の判定（403）より前で止めて有無を漏らさない
pub async fn find_public_project_by_display_ids<C: DbConn>(
    db: &C,
    display_id: &str,
    project_key: &str,
) -> Result<(Uuid, Uuid), AppError> {
    let db = db.conn();
    let tenant = entity::tenants::Entity::find()
        .filter(entity::tenants::Column::DisplayId.eq(display_id))
        .filter(entity::tenants::Column::AllowPublicProjects.eq(true))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let project = crate::access::listable_projects(tenant.id)
        .filter(entity::projects::Column::Key.eq(project_key))
        .filter(entity::projects::Column::IsPublic.eq(true))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((tenant.id, project.id))
}

/// パスの `id`（UUID か `KEY-N`）からタスクを引く。見つからなければ `NotFound`。
pub async fn resolve_task<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    id_str: &str,
) -> Result<tasks::Model, AppError> {
    let db = db.conn();
    if let Ok(uuid) = id_str.parse::<Uuid>() {
        return tasks::Entity::find_by_id(uuid)
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .one(db)
            .await?
            .ok_or(AppError::NotFound);
    }
    let project = entity::projects::Entity::find_by_id(project_id)
        .filter(entity::projects::Column::TenantId.eq(tenant_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    let prefix = format!("{}-", project.key);
    if let Some(n_str) = id_str.strip_prefix(&prefix)
        && let Ok(seq) = n_str.parse::<i32>()
    {
        return tasks::Entity::find()
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::SeqId.eq(seq))
            .filter(tasks::Column::DeletedAt.is_null())
            .one(db)
            .await?
            .ok_or(AppError::NotFound);
    }
    Err(AppError::NotFound)
}

/// 公開の逆引きで `KEY-N` からタスクを引く。最後のハイフンで分けたキーがプロジェクトのキーと
/// 一致し、連番が正の i32 のときだけ返す。UUID・範囲外・不一致は 404。
pub async fn resolve_public_task_by_key<C: DbConn>(
    db: &C,
    project_id: Uuid,
    project_key: &str,
    task_ref: &str,
) -> Result<tasks::Model, AppError> {
    let Some((key, num)) = task_ref.rsplit_once('-') else {
        return Err(AppError::NotFound);
    };
    if key.is_empty() || key != project_key {
        return Err(AppError::NotFound);
    }
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::NotFound);
    }
    let seq: i32 = num.parse().map_err(|_| AppError::NotFound)?;
    if seq <= 0 {
        return Err(AppError::NotFound);
    }
    let db = db.conn();
    tasks::Entity::find()
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::SeqId.eq(seq))
        .filter(tasks::Column::DeletedAt.is_null())
        .filter(tasks::Column::MembersOnly.eq(false))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// 読み取り権限つきでタスクを引く。公開時は `members_only` のタスクを 404 にする。
pub async fn resolve_read_task<C: DbConn>(
    db: &C,
    read: &crate::access::ProjectRead,
    id_str: &str,
) -> Result<tasks::Model, AppError> {
    let task = resolve_task(
        db,
        read.tenant_id().into(),
        read.project_id().into(),
        id_str,
    )
    .await?;
    if read.is_public() && task.members_only {
        return Err(AppError::NotFound);
    }
    Ok(task)
}

/// その利用者がタスクの表示制限を変えられるか。作成者かプロジェクト Admin 以上。
pub async fn can_manage_task_visibility<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    task: &tasks::Model,
    user_id: Uuid,
) -> Result<bool, AppError> {
    if task.created_by == user_id {
        return Ok(true);
    }
    Ok(
        crate::project_members::project_admin_ground(db, tenant_id, project_id, user_id)
            .await?
            .is_some(),
    )
}

/// タスクを 1 件、1 トランザクションで作る。
pub async fn create_task(
    db: &impl DbConn<Conn = DatabaseConnection>,
    ctx: &CreateTaskContext,
    payload: CreateTaskRequest,
) -> Result<tasks::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    crate::user_guard::ensure_active_actor(&txn, ctx.actor_id).await?;
    let model = create_task_in_txn(&txn, ctx, payload).await?;
    txn.commit().await?;
    Ok(model)
}

/// 複数のタスクを 1 トランザクションで作る（入力と同じ順）。1 件でも失敗したら全件を戻し、
/// `tasks[i]: 理由` の 400 にする。
pub async fn bulk_create_tasks(
    db: &impl DbConn<Conn = DatabaseConnection>,
    ctx: &CreateTaskContext,
    payload: BulkCreateTasksRequest,
) -> Result<Vec<tasks::Model>, AppError> {
    let db = db.conn();
    let project_id = ctx.project_id;
    let txn = db.begin().await?;
    crate::user_guard::ensure_active_actor(&txn, ctx.actor_id).await?;
    // ロック順は単体作成と同じ「カウンター → sprint」。sprint は UUID 昇順でまとめて取り、
    // スプリント完了処理（UUID 昇順）と逆順にならないようにする。
    lock_task_counter(&txn, project_id).await?;
    let mut sprint_ids: Vec<Uuid> = payload.tasks.iter().filter_map(|t| t.sprint_id).collect();
    sprint_ids.sort();
    sprint_ids.dedup();
    if !sprint_ids.is_empty() {
        entity::sprints::Entity::find()
            .filter(entity::sprints::Column::ProjectId.eq(project_id))
            .filter(entity::sprints::Column::Id.is_in(sprint_ids))
            .order_by_asc(entity::sprints::Column::Id)
            .lock(LockType::Update)
            .all(&txn)
            .await?;
    }
    let auto_progress = crate::task_progress::enabled(&txn, project_id).await?;
    let mut models = Vec::with_capacity(payload.tasks.len());
    for (i, item) in payload.tasks.into_iter().enumerate() {
        let model = create_task_with(&txn, ctx, item, Some(auto_progress))
            .await
            .map_err(|e| match e {
                AppError::Internal(_) => e,
                other => {
                    AppError::BadRequestDetail(format!("tasks[{i}]: {}", bulk_error_reason(&other)))
                }
            })?;
        models.push(model);
    }
    txn.commit().await?;
    Ok(models)
}

/// 一括処理の 1 件ぶんの失敗を、応答に載せる理由の文字列にする。
pub fn bulk_error_reason(err: &AppError) -> String {
    match err {
        AppError::NotFound => "not-found".into(),
        AppError::Forbidden => "forbidden".into(),
        AppError::Conflict => "conflict".into(),
        AppError::BadRequest => "bad-request".into(),
        AppError::BadRequestDetail(d) => d.clone(),
        AppError::ConflictDetail(d) => d.clone(),
        _ => "error".into(),
    }
}

/// タスクをソフト削除する。作成者かテナントのオーナー・`Admin` だけが消せる。
pub async fn delete_task<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    task: tasks::Model,
    actor_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    if task.created_by != actor_id && !is_tenant_admin(db, tenant_id, actor_id).await? {
        return Err(AppError::Forbidden);
    }
    let mut active: tasks::ActiveModel = task.into();
    active.deleted_at = Set(Some(chrono::Utc::now().into()));
    active.update(db).await?;
    Ok(())
}

/// タスクのアーカイブの状態を切り替え、活動（`archived` / `unarchived`）を残す。
/// 判定はロックして読んだ行で行い、既に求める状態なら何も書かずにその行を返す
/// （同時に 2 本来ても履歴は 1 行）。読んだ後に削除されていれば 404。
pub async fn set_archived(
    db: &impl DbConn<Conn = DatabaseConnection>,
    task: tasks::Model,
    actor_id: Uuid,
    archived: bool,
) -> Result<tasks::Model, AppError> {
    let db = db.conn();
    let ctx = TaskEventContext {
        project_id: task.project_id,
        task_id: task.id,
        actor_id: Some(actor_id),
        notify: true,
    };
    let txn = db.begin().await?;
    // 活動が参照する操作者の行は、タスクの行より先に取る（強制削除と同じ向き。service::user_guard）
    crate::user_guard::ensure_active_actor(&txn, actor_id).await?;
    let task = crate::task_completion::lock_task(&txn, task.project_id, task.id).await?;
    if task.is_archived == archived {
        txn.commit().await?;
        return Ok(task);
    }
    let mut active: tasks::ActiveModel = task.into();
    active.is_archived = Set(archived);
    active.updated_at = Set(chrono::Utc::now().into());
    let updated = active.update(&txn).await?;
    let event = if archived {
        TaskEvent::Archived
    } else {
        TaskEvent::Unarchived
    };
    dispatch(&txn, &ctx, event).await?;
    txn.commit().await?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> DateTimeWithTimeZone {
        s.parse().unwrap()
    }

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn parent(soft: Option<&str>, hard: Option<&str>, start: Option<&str>) -> tasks::Model {
        tasks::Model {
            id: Uuid::nil(),
            project_id: Uuid::nil(),
            seq_id: 1,
            title: "parent".into(),
            description: None,
            status_id: Uuid::nil(),
            priority: tasks::TaskPriority::Medium,
            progress_pct: 0,
            progress_before_done: None,
            parent_task_id: None,
            milestone_id: None,
            sprint_id: None,
            soft_deadline: soft.map(dt),
            hard_deadline: hard.map(dt),
            planned_start_on: start.map(d),
            require_all_assignees_done: false,
            task_type_id: None,
            estimated_minutes: None,
            is_archived: false,
            created_by: Uuid::nil(),
            created_at: dt("2026-11-01T00:00:00Z"),
            updated_at: dt("2026-11-01T00:00:00Z"),
            completed_at: None,
            deleted_at: None,
            members_only: false,
            created_via: None,
            search_vector: None,
        }
    }

    fn p() -> tasks::Model {
        parent(
            Some("2026-12-10T00:00:00Z"),
            Some("2026-12-20T00:00:00Z"),
            Some("2026-12-01"),
        )
    }

    #[test]
    fn no_parent_returns_arguments_unchanged() {
        let got = schedule_with_parent_defaults(
            Some(dt("2026-12-01T00:00:00Z")),
            None,
            Some(d("2026-12-02")),
            None,
        );
        assert_eq!(
            got,
            (
                Some(dt("2026-12-01T00:00:00Z")),
                None,
                Some(d("2026-12-02"))
            )
        );
        assert_eq!(
            schedule_with_parent_defaults(None, None, None, None),
            (None, None, None)
        );
    }

    #[test]
    fn both_unset_copies_parent() {
        let got = schedule_with_parent_defaults(None, None, None, Some(&p()));
        assert_eq!(
            got,
            (
                Some(dt("2026-12-10T00:00:00Z")),
                Some(dt("2026-12-20T00:00:00Z")),
                Some(d("2026-12-01"))
            )
        );
    }

    #[test]
    fn both_given_wins_over_parent() {
        let got = schedule_with_parent_defaults(
            Some(dt("2026-12-12T00:00:00Z")),
            Some(dt("2026-12-18T00:00:00Z")),
            Some(d("2026-12-03")),
            Some(&p()),
        );
        assert_eq!(
            got,
            (
                Some(dt("2026-12-12T00:00:00Z")),
                Some(dt("2026-12-18T00:00:00Z")),
                Some(d("2026-12-03"))
            )
        );
    }

    #[test]
    fn soft_only_takes_parent_hard_when_consistent() {
        let (s, h, _) =
            schedule_with_parent_defaults(Some(dt("2026-12-15T00:00:00Z")), None, None, Some(&p()));
        assert_eq!(s, Some(dt("2026-12-15T00:00:00Z")));
        assert_eq!(h, Some(dt("2026-12-20T00:00:00Z")));
    }

    #[test]
    fn soft_only_skips_parent_hard_when_not_after_soft() {
        // 親の Hard と同時刻でも Soft < Hard にならないので入れない
        for soft in ["2026-12-20T00:00:00Z", "2026-12-25T00:00:00Z"] {
            let (s, h, start) =
                schedule_with_parent_defaults(Some(dt(soft)), None, None, Some(&p()));
            assert_eq!(s, Some(dt(soft)));
            assert_eq!(h, None);
            assert_eq!(start, Some(d("2026-12-01")));
        }
    }

    #[test]
    fn hard_only_takes_parent_soft_when_consistent() {
        let (s, h, _) =
            schedule_with_parent_defaults(None, Some(dt("2026-12-15T00:00:00Z")), None, Some(&p()));
        assert_eq!(s, Some(dt("2026-12-10T00:00:00Z")));
        assert_eq!(h, Some(dt("2026-12-15T00:00:00Z")));
    }

    #[test]
    fn hard_only_skips_parent_soft_when_not_before_hard() {
        for hard in ["2026-12-10T00:00:00Z", "2026-12-05T00:00:00Z"] {
            let (s, h, _) = schedule_with_parent_defaults(None, Some(dt(hard)), None, Some(&p()));
            assert_eq!(s, None);
            assert_eq!(h, Some(dt(hard)));
        }
    }

    #[test]
    fn parent_with_hard_only_and_child_soft_only() {
        let hard_only = parent(None, Some("2026-12-20T00:00:00Z"), None);
        // 矛盾しなければ親の Hard を引き継ぐ
        let (s, h, start) = schedule_with_parent_defaults(
            Some(dt("2026-12-15T00:00:00Z")),
            None,
            None,
            Some(&hard_only),
        );
        assert_eq!(s, Some(dt("2026-12-15T00:00:00Z")));
        assert_eq!(h, Some(dt("2026-12-20T00:00:00Z")));
        assert_eq!(start, None);
        // Soft が親の Hard 以降なら入れない
        let (s, h, _) = schedule_with_parent_defaults(
            Some(dt("2026-12-25T00:00:00Z")),
            None,
            None,
            Some(&hard_only),
        );
        assert_eq!(s, Some(dt("2026-12-25T00:00:00Z")));
        assert_eq!(h, None);
    }

    #[test]
    fn parent_with_soft_only_and_child_unspecified() {
        let soft_only = parent(Some("2026-12-10T00:00:00Z"), None, Some("2026-12-01"));
        let got = schedule_with_parent_defaults(None, None, None, Some(&soft_only));
        assert_eq!(
            got,
            (
                Some(dt("2026-12-10T00:00:00Z")),
                None,
                Some(d("2026-12-01"))
            )
        );
    }

    #[test]
    fn parent_with_soft_only_and_child_hard_only() {
        let soft_only = parent(Some("2026-12-10T00:00:00Z"), None, None);
        let (s, h, _) = schedule_with_parent_defaults(
            None,
            Some(dt("2026-12-15T00:00:00Z")),
            None,
            Some(&soft_only),
        );
        assert_eq!(s, Some(dt("2026-12-10T00:00:00Z")));
        assert_eq!(h, Some(dt("2026-12-15T00:00:00Z")));
        // Hard が親の Soft 以前なら Soft は入れない
        let (s, h, _) = schedule_with_parent_defaults(
            None,
            Some(dt("2026-12-05T00:00:00Z")),
            None,
            Some(&soft_only),
        );
        assert_eq!(s, None);
        assert_eq!(h, Some(dt("2026-12-05T00:00:00Z")));
    }

    #[test]
    fn parent_without_schedule_leaves_child_empty() {
        let got = schedule_with_parent_defaults(None, None, None, Some(&parent(None, None, None)));
        assert_eq!(got, (None, None, None));
    }
}
