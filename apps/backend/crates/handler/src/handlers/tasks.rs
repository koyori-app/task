use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use axum_valid::Valid;
use chrono::Utc;
use sea_orm::sea_query::{
    CaseStatement, Expr, ExprTrait, Func, LockType, NullOrdering, SimpleExpr,
};
use sea_orm::{
    ActiveEnum, ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, IsolationLevel, Iterable, JoinType,
    Order, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait,
    TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
};
use std::collections::{HashMap, HashSet};

use crate::AppState;
use crate::auth_helpers::{is_tenant_owner, require_project_access};
use crate::error::AppError;
use crate::extractors::AuthUser;
use crate::openapi::CrudErrors;
use common::cursor::{decode_cursor, encode_cursor};
use entity::{
    labels, milestones, project_statuses, sprints, task_assignees, task_labels, task_relations,
    tasks, users,
};
use payload::task_query::*;
use payload::tasks::*;
use service::custom_fields::{ensure_required_custom_fields, upsert_task_custom_field_values};
use service::db::is_postgres_unique_violation;
use service::notifications::{notify_assigned, notify_description_mentioned};
use service::task_activities::{
    extract_mentions, priority_label, record_activity, record_label_diff, status_name,
    task_label_entries,
};
use service::task_events::{TaskEvent, TaskEventContext, dispatch};
use service::task_query::{filter, matches, parse, resolve};
use service::task_responses::{build_task_response, build_task_responses};
use service::task_types;

// ─── Task lookup (UUID or KEY-N) ─────────────────────────────────────────

pub(crate) async fn resolve_task(
    state: &AppState,
    tenant_id: Uuid,
    project_id: Uuid,
    id_str: &str,
) -> Result<tasks::Model, AppError> {
    if let Ok(uuid) = id_str.parse::<Uuid>() {
        return tasks::Entity::find_by_id(uuid)
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .one(&state.db)
            .await?
            .ok_or(AppError::NotFound);
    }
    let project = entity::projects::Entity::find_by_id(project_id)
        .filter(entity::projects::Column::TenantId.eq(tenant_id))
        .one(&state.db)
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
            .one(&state.db)
            .await?
            .ok_or(AppError::NotFound);
    }
    Err(AppError::NotFound)
}

async fn record_task_field_activities<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Uuid,
    project_id: Uuid,
    before: &tasks::Model,
    payload: &UpdateTaskRequest,
) -> Result<(), AppError> {
    if let Some(new_status_id) = payload.status_id
        && new_status_id != before.status_id
    {
        let from = status_name(db, before.status_id).await?;
        let to = status_name(db, new_status_id).await?;
        dispatch(
            db,
            &TaskEventContext {
                project_id,
                task_id,
                actor_id: Some(user_id),
                notify: true,
            },
            TaskEvent::StatusChanged { from, to },
        )
        .await?;
    }
    if let Some(new_rule) = payload.require_all_assignees_done
        && new_rule != before.require_all_assignees_done
    {
        record_activity(
            db,
            task_id,
            Some(user_id),
            "completion_rule_changed",
            serde_json::json!({ "require_all_assignees_done": new_rule }),
        )
        .await?;
    }
    if let Some(new_priority) = payload.priority
        && new_priority != before.priority
    {
        record_activity(
            db,
            task_id,
            Some(user_id),
            "priority_changed",
            serde_json::json!({
                "from": priority_label(before.priority),
                "to": priority_label(new_priority),
            }),
        )
        .await?;
    }
    if payload.clear_task_type_id || payload.task_type_id.is_some() {
        let new_type_id = if payload.clear_task_type_id {
            None
        } else {
            payload.task_type_id.or(before.task_type_id)
        };
        if new_type_id != before.task_type_id {
            let from = task_types::task_type_name(db, before.task_type_id).await?;
            let to = task_types::task_type_name(db, new_type_id).await?;
            record_activity(
                db,
                task_id,
                Some(user_id),
                "task_type_changed",
                serde_json::json!({ "from": from, "to": to }),
            )
            .await?;
        }
    }
    if payload.clear_soft_deadline || payload.soft_deadline.is_some() {
        let before_soft = before.soft_deadline.map(|dt| dt.with_timezone(&Utc));
        let new_soft = if payload.clear_soft_deadline {
            None
        } else {
            payload.soft_deadline.or(before_soft)
        };
        if new_soft != before_soft {
            record_activity(
                db,
                task_id,
                Some(user_id),
                "deadline_changed",
                serde_json::json!({
                    "field": "soft_deadline",
                    "from": before_soft,
                    "to": new_soft,
                }),
            )
            .await?;
        }
    }
    if payload.clear_hard_deadline || payload.hard_deadline.is_some() {
        let before_hard = before.hard_deadline.map(|dt| dt.with_timezone(&Utc));
        let new_hard = if payload.clear_hard_deadline {
            None
        } else {
            payload.hard_deadline.or(before_hard)
        };
        if new_hard != before_hard {
            record_activity(
                db,
                task_id,
                Some(user_id),
                "deadline_changed",
                serde_json::json!({
                    "field": "hard_deadline",
                    "from": before_hard,
                    "to": new_hard,
                }),
            )
            .await?;
        }
    }
    if payload.clear_planned_start_on || payload.planned_start_on.is_some() {
        let new_start = if payload.clear_planned_start_on {
            None
        } else {
            payload.planned_start_on.or(before.planned_start_on)
        };
        if new_start != before.planned_start_on {
            // deadline_changed に相乗りすると画面が「期限を変更」と表示するので別の種別にする
            record_activity(
                db,
                task_id,
                Some(user_id),
                "planned_start_changed",
                serde_json::json!({
                    "from": before.planned_start_on,
                    "to": new_start,
                }),
            )
            .await?;
        }
    }
    if let Some(archived) = payload.is_archived
        && archived != before.is_archived
    {
        let event_type = if archived { "archived" } else { "unarchived" };
        record_activity(
            db,
            task_id,
            Some(user_id),
            event_type,
            serde_json::json!({}),
        )
        .await?;
    }
    let _ = project_id;
    Ok(())
}

// ─── Cycle detection ─────────────────────────────────────────────────────

/// `blocker → blocked` を足すと循環になるか（`blocked` から依存を辿って `blocker` に届くか）。
/// 同じプロジェクトの削除されていないタスクだけを辿る。再帰 CTE 1 本で判定し、
/// UNION の重複除去が id 単位なので、既存の循環や菱形があっても止まる（TASK-647）。
async fn would_create_cycle<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    blocker: Uuid,
    blocked: Uuid,
) -> Result<bool, AppError> {
    let row = db
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            r#"WITH RECURSIVE reachable(id) AS (
                SELECT t.id FROM tasks t
                WHERE t.id = $3 AND t.project_id = $1 AND t.deleted_at IS NULL
                UNION
                SELECT n.id FROM reachable r
                JOIN task_relations rel ON rel.blocker_task_id = r.id
                JOIN tasks n ON n.id = rel.blocked_task_id
                    AND n.project_id = $1 AND n.deleted_at IS NULL
            )
            SELECT EXISTS (SELECT 1 FROM reachable WHERE id = $2) AS cycle"#,
            [project_id.into(), blocker.into(), blocked.into()],
        ))
        .await?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("cycle check returned no row")))?;
    Ok(row.try_get("", "cycle")?)
}

// ─── Parent hierarchy cycle detection ────────────────────────────────────

/// `ancestor_id` が `descendant_id` の祖先か（parent_task_id リンクを上方向に
/// 辿って到達するか）を判定する。`ancestor_id == descendant_id` の場合も true。
/// parent_task_id に循環を作る更新を防ぐために使用する。
async fn is_ancestor_of<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    ancestor_id: Uuid,
    descendant_id: Uuid,
) -> Result<bool, AppError> {
    if ancestor_id == descendant_id {
        return Ok(true);
    }
    let mut visited: HashSet<Uuid> = HashSet::new();
    let mut current = descendant_id;
    loop {
        if !visited.insert(current) {
            return Ok(false);
        }
        let node = tasks::Entity::find_by_id(current)
            .filter(tasks::Column::ProjectId.eq(project_id))
            .one(db)
            .await?;
        match node.and_then(|t| t.parent_task_id) {
            None => return Ok(false),
            Some(parent_id) => {
                if parent_id == ancestor_id {
                    return Ok(true);
                }
                current = parent_id;
            }
        }
    }
}

fn parse_task_priority(value: &str) -> Result<tasks::TaskPriority, AppError> {
    match value {
        "critical_fire" => Ok(tasks::TaskPriority::CriticalFire),
        "critical" => Ok(tasks::TaskPriority::Critical),
        "high" => Ok(tasks::TaskPriority::High),
        "medium" => Ok(tasks::TaskPriority::Medium),
        "low" => Ok(tasks::TaskPriority::Low),
        "trivial" => Ok(tasks::TaskPriority::Trivial),
        _ => Err(AppError::BadRequest),
    }
}

/// 一覧のカーソル。並び順の第一キーを持ち、`sort` を跨いだ使い回しを弾くために
/// どの並びで作られたかも一緒に運ぶ。`id` は全変種で `DESC` のタイブレーカー。
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "sort")]
enum TaskCursor {
    #[serde(rename = "created_at_desc")]
    CreatedAtDesc {
        created_at: chrono::DateTime<chrono::Utc>,
        id: Uuid,
    },
    #[serde(rename = "updated_at_desc")]
    UpdatedAtDesc {
        updated_at: chrono::DateTime<chrono::Utc>,
        id: Uuid,
    },
    #[serde(rename = "numeric")]
    Numeric {
        field: String,
        desc: bool,
        value: i32,
        id: Uuid,
    },
    #[serde(rename = "title_asc")]
    TitleAsc { title: String, id: Uuid },
    #[serde(rename = "title_desc")]
    TitleDesc { title: String, id: Uuid },
    #[serde(rename = "assignee_asc")]
    AssigneeAsc { assignee: Option<String>, id: Uuid },
    #[serde(rename = "assignee_desc")]
    AssigneeDesc { assignee: Option<String>, id: Uuid },
    #[serde(rename = "priority_asc")]
    PriorityAsc { priority_rank: i32, id: Uuid },
    #[serde(rename = "priority_desc")]
    PriorityDesc { priority_rank: i32, id: Uuid },
    #[serde(rename = "deadline_asc")]
    DeadlineAsc {
        soft_deadline: Option<chrono::DateTime<chrono::Utc>>,
        id: Uuid,
    },
    #[serde(rename = "deadline_desc")]
    DeadlineDesc {
        soft_deadline: Option<chrono::DateTime<chrono::Utc>>,
        id: Uuid,
    },
}

/// 一覧の並び。`sort` の文字列を 1 度だけ解釈し、順序とカーソルの形を 1 か所に揃える。
#[derive(Clone, Copy, PartialEq, Eq)]
enum TaskSort {
    CreatedAtDesc,
    UpdatedAtDesc,
    KeyAsc,
    KeyDesc,
    StatusAsc,
    StatusDesc,
    TitleAsc,
    TitleDesc,
    AssigneeAsc,
    AssigneeDesc,
    PriorityAsc,
    PriorityDesc,
    DeadlineAsc,
    DeadlineDesc,
}

const ASSIGNEE_SORT_KEY_SQL: &str = "(SELECT MIN(LOWER(users.username)) FROM task_assignees JOIN users ON users.id = task_assignees.user_id WHERE task_assignees.task_id = tasks.id)";

fn priority_sort_key() -> SimpleExpr {
    let mut key = CaseStatement::new();
    for priority in tasks::TaskPriority::iter() {
        key = key.case(
            Expr::cust("tasks.priority::text").eq(priority.to_value()),
            priority_rank(priority),
        );
    }
    key.into()
}

fn assignee_sort_key() -> SimpleExpr {
    Expr::cust(ASSIGNEE_SORT_KEY_SQL)
}

async fn assignee_sort_cursor_key<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
) -> Result<Option<String>, AppError> {
    let value = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .join(JoinType::InnerJoin, task_assignees::Relation::Users.def())
        .select_only()
        .column_as(
            Expr::expr(Func::min(Func::lower(Expr::col(users::Column::Username)))),
            "assignee",
        )
        .into_tuple::<Option<String>>()
        .one(db)
        .await?;
    Ok(value.flatten())
}

fn priority_rank(priority: tasks::TaskPriority) -> i32 {
    match priority {
        tasks::TaskPriority::CriticalFire => 0,
        tasks::TaskPriority::Critical => 1,
        tasks::TaskPriority::High => 2,
        tasks::TaskPriority::Medium => 3,
        tasks::TaskPriority::Low => 4,
        tasks::TaskPriority::Trivial => 5,
    }
}

/// 応答はサーバー自身が行から作るので、優先度は既知の値に限る。
fn response_priority_rank(task: &TaskResponse) -> Result<i32, AppError> {
    let priority = task.priority.known().copied().ok_or_else(|| {
        anyhow::anyhow!("task {} has a priority this server does not know", task.id)
    })?;
    Ok(priority_rank(priority))
}

fn status_sort_key() -> SimpleExpr {
    Expr::cust("(SELECT s.position FROM project_statuses s WHERE s.id = tasks.status_id)")
}
impl TaskSort {
    fn from_spec(spec: parse::SortSpec) -> Self {
        use parse::SortField;
        let name = match spec.field {
            SortField::Created => "created_at",
            SortField::Updated => "updated_at",
            SortField::Title => "title",
            SortField::Assignee => "assignee",
            SortField::Priority => "priority",
            SortField::Due => "deadline",
            SortField::Key => "key",
            SortField::Status => "status",
        };
        Self::parse(Some(&format!(
            "{name}_{}",
            if spec.desc { "desc" } else { "asc" }
        )))
    }

    /// 知らない値は既定（作成日の新しい順）に倒す。既存の挙動を変えない
    fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("created_at_desc") {
            "updated_at_desc" => Self::UpdatedAtDesc,
            "key_asc" => Self::KeyAsc,
            "key_desc" => Self::KeyDesc,
            "status_asc" => Self::StatusAsc,
            "status_desc" => Self::StatusDesc,
            "title_asc" => Self::TitleAsc,
            "title_desc" => Self::TitleDesc,
            "assignee_asc" => Self::AssigneeAsc,
            "assignee_desc" => Self::AssigneeDesc,
            "priority_asc" => Self::PriorityAsc,
            "priority_desc" => Self::PriorityDesc,
            "deadline_asc" => Self::DeadlineAsc,
            "deadline_desc" => Self::DeadlineDesc,
            _ => Self::CreatedAtDesc,
        }
    }

    async fn cursor_of<C: ConnectionTrait>(
        self,
        db: &C,
        task: &TaskResponse,
    ) -> Result<String, AppError> {
        Ok(encode_cursor(&match self {
            Self::CreatedAtDesc => TaskCursor::CreatedAtDesc {
                created_at: task.created_at,
                id: task.id,
            },
            Self::UpdatedAtDesc => TaskCursor::UpdatedAtDesc {
                updated_at: task.updated_at,
                id: task.id,
            },
            Self::KeyAsc | Self::KeyDesc | Self::StatusAsc | Self::StatusDesc => {
                let status = matches!(self, Self::StatusAsc | Self::StatusDesc);
                let value = if status {
                    i32::from(
                        project_statuses::Entity::find_by_id(task.status_id)
                            .one(db)
                            .await?
                            .ok_or(AppError::NotFound)?
                            .position,
                    )
                } else {
                    task.seq_id
                };
                TaskCursor::Numeric {
                    field: if status { "status" } else { "key" }.into(),
                    desc: matches!(self, Self::KeyDesc | Self::StatusDesc),
                    value,
                    id: task.id,
                }
            }
            Self::TitleAsc => TaskCursor::TitleAsc {
                title: task.title.clone(),
                id: task.id,
            },
            Self::TitleDesc => TaskCursor::TitleDesc {
                title: task.title.clone(),
                id: task.id,
            },
            Self::AssigneeAsc => TaskCursor::AssigneeAsc {
                assignee: assignee_sort_cursor_key(db, task.id).await?,
                id: task.id,
            },
            Self::AssigneeDesc => TaskCursor::AssigneeDesc {
                assignee: assignee_sort_cursor_key(db, task.id).await?,
                id: task.id,
            },
            Self::PriorityAsc => TaskCursor::PriorityAsc {
                priority_rank: response_priority_rank(task)?,
                id: task.id,
            },
            Self::PriorityDesc => TaskCursor::PriorityDesc {
                priority_rank: response_priority_rank(task)?,
                id: task.id,
            },
            Self::DeadlineAsc => TaskCursor::DeadlineAsc {
                soft_deadline: task.soft_deadline,
                id: task.id,
            },
            Self::DeadlineDesc => TaskCursor::DeadlineDesc {
                soft_deadline: task.soft_deadline,
                id: task.id,
            },
        }))
    }

    /// 「このカーソルより後ろ」の条件。`ORDER BY` と同じ形にしないと行が飛ぶ。
    ///
    /// 並びを変えるとキーの意味が変わるので、別の並びで作られたカーソルは 400 で断る
    /// （黙って先頭へ戻すと、並び替えのたびに一覧が巻き戻る）。
    fn keyset_after(self, cursor: TaskCursor) -> Result<Condition, AppError> {
        Ok(match (self, cursor) {
            (Self::CreatedAtDesc, TaskCursor::CreatedAtDesc { created_at, id }) => {
                let at: DateTimeWithTimeZone = created_at.into();
                Condition::any().add(tasks::Column::CreatedAt.lt(at)).add(
                    Condition::all()
                        .add(tasks::Column::CreatedAt.eq(at))
                        .add(tasks::Column::Id.lt(id)),
                )
            }
            (Self::UpdatedAtDesc, TaskCursor::UpdatedAtDesc { updated_at, id }) => {
                let at: DateTimeWithTimeZone = updated_at.into();
                Condition::any().add(tasks::Column::UpdatedAt.lt(at)).add(
                    Condition::all()
                        .add(tasks::Column::UpdatedAt.eq(at))
                        .add(tasks::Column::Id.lt(id)),
                )
            }
            (
                sort @ (Self::KeyAsc | Self::KeyDesc | Self::StatusAsc | Self::StatusDesc),
                TaskCursor::Numeric {
                    field,
                    desc,
                    value,
                    id,
                },
            ) => {
                let status = matches!(sort, Self::StatusAsc | Self::StatusDesc);
                if field != if status { "status" } else { "key" }
                    || desc != matches!(sort, Self::KeyDesc | Self::StatusDesc)
                {
                    return Err(AppError::BadRequest);
                }
                let key = if status {
                    status_sort_key()
                } else {
                    Expr::col((tasks::Entity, tasks::Column::SeqId))
                };
                Condition::any()
                    .add(if desc {
                        key.clone().lt(value)
                    } else {
                        key.clone().gt(value)
                    })
                    .add(
                        Condition::all()
                            .add(key.eq(value))
                            .add(tasks::Column::Id.lt(id)),
                    )
            }
            (Self::TitleAsc, TaskCursor::TitleAsc { title, id }) => Condition::any()
                .add(tasks::Column::Title.gt(title.clone()))
                .add(
                    Condition::all()
                        .add(tasks::Column::Title.eq(title))
                        .add(tasks::Column::Id.lt(id)),
                ),
            (Self::TitleDesc, TaskCursor::TitleDesc { title, id }) => Condition::any()
                .add(tasks::Column::Title.lt(title.clone()))
                .add(
                    Condition::all()
                        .add(tasks::Column::Title.eq(title))
                        .add(tasks::Column::Id.lt(id)),
                ),
            (Self::AssigneeAsc, TaskCursor::AssigneeAsc { assignee, id }) => {
                nullable_text_keyset_after(assignee_sort_key, assignee, id, Order::Asc)
            }
            (Self::AssigneeDesc, TaskCursor::AssigneeDesc { assignee, id }) => {
                nullable_text_keyset_after(assignee_sort_key, assignee, id, Order::Desc)
            }
            (Self::PriorityAsc, TaskCursor::PriorityAsc { priority_rank, id }) => Condition::any()
                .add(priority_sort_key().gt(priority_rank))
                .add(
                    Condition::all()
                        .add(priority_sort_key().eq(priority_rank))
                        .add(tasks::Column::Id.lt(id)),
                ),
            (Self::PriorityDesc, TaskCursor::PriorityDesc { priority_rank, id }) => {
                Condition::any()
                    .add(priority_sort_key().lt(priority_rank))
                    .add(
                        Condition::all()
                            .add(priority_sort_key().eq(priority_rank))
                            .add(tasks::Column::Id.lt(id)),
                    )
            }
            (
                Self::DeadlineAsc,
                TaskCursor::DeadlineAsc {
                    soft_deadline: Some(deadline),
                    id,
                },
            ) => {
                let at: DateTimeWithTimeZone = deadline.into();
                nullable_datetime_keyset_after(Some(at), id, Order::Asc)
            }
            (
                Self::DeadlineAsc,
                TaskCursor::DeadlineAsc {
                    soft_deadline: None,
                    id,
                },
            ) => nullable_datetime_keyset_after(None, id, Order::Asc),
            (
                Self::DeadlineDesc,
                TaskCursor::DeadlineDesc {
                    soft_deadline: Some(deadline),
                    id,
                },
            ) => {
                let at: DateTimeWithTimeZone = deadline.into();
                nullable_datetime_keyset_after(Some(at), id, Order::Desc)
            }
            (
                Self::DeadlineDesc,
                TaskCursor::DeadlineDesc {
                    soft_deadline: None,
                    id,
                },
            ) => nullable_datetime_keyset_after(None, id, Order::Desc),
            _ => return Err(AppError::BadRequest),
        })
    }
}

fn nullable_text_keyset_after(
    key: fn() -> SimpleExpr,
    value: Option<String>,
    id: Uuid,
    order: Order,
) -> Condition {
    match value {
        Some(value) => Condition::any()
            .add(match order {
                Order::Asc => key().gt(value.clone()),
                Order::Desc => key().lt(value.clone()),
                _ => unreachable!("only ascending and descending task sorts are supported"),
            })
            .add(key().is_null())
            .add(
                Condition::all()
                    .add(key().eq(value))
                    .add(tasks::Column::Id.lt(id)),
            ),
        None => Condition::all()
            .add(key().is_null())
            .add(tasks::Column::Id.lt(id)),
    }
}

fn nullable_datetime_keyset_after(
    value: Option<DateTimeWithTimeZone>,
    id: Uuid,
    order: Order,
) -> Condition {
    match value {
        Some(value) => Condition::any()
            .add(match order {
                Order::Asc => tasks::Column::SoftDeadline.gt(value),
                Order::Desc => tasks::Column::SoftDeadline.lt(value),
                _ => unreachable!("only ascending and descending task sorts are supported"),
            })
            .add(tasks::Column::SoftDeadline.is_null())
            .add(
                Condition::all()
                    .add(tasks::Column::SoftDeadline.eq(value))
                    .add(tasks::Column::Id.lt(id)),
            ),
        None => Condition::all()
            .add(tasks::Column::SoftDeadline.is_null())
            .add(tasks::Column::Id.lt(id)),
    }
}

async fn build_task_detail_response(
    state: &AppState,
    project_id: Uuid,
    task: tasks::Model,
    viewer_id: Uuid,
) -> Result<TaskDetailResponse, AppError> {
    let mut responses =
        build_task_detail_responses(state, project_id, vec![task], viewer_id).await?;
    responses
        .pop()
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("empty task detail batch")))
}

/// 複数タスクの詳細を、タスクの数によらない回数の問い合わせでまとめて組む（入力と同じ並び）。
async fn build_task_detail_responses(
    state: &AppState,
    project_id: Uuid,
    tasks: Vec<tasks::Model>,
    viewer_id: Uuid,
) -> Result<Vec<TaskDetailResponse>, AppError> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let task_ids: Vec<Uuid> = tasks.iter().map(|task| task.id).collect();
    let descriptions: Vec<Option<String>> =
        tasks.iter().map(|task| task.description.clone()).collect();
    let description_refs: Vec<Option<&str>> = descriptions.iter().map(Option::as_deref).collect();
    // 互いに独立なので並べて引く
    let (mut custom_field_values, mentions, mut reactions, mut attachments, task_responses) = tokio::try_join!(
        service::custom_fields::load_tasks_custom_field_values(&state.db, project_id, &task_ids),
        // 説明文の印（`<@利用者ID>`）から id → 表示情報を引く（コメントの `mentions` と同じ形）
        service::mentions::resolve_per_body(&state.db, project_id, &description_refs),
        service::reactions::summaries_for_tasks(&state.db, &task_ids, viewer_id),
        service::task_attachments::list_for_tasks(&state.db, &task_ids),
        build_task_responses(&state.db, tasks),
    )?;
    Ok(task_responses
        .into_iter()
        .zip(mentions)
        .map(|(task, mentions)| TaskDetailResponse {
            custom_field_values: custom_field_values.remove(&task.id).unwrap_or_default(),
            reactions: reactions.remove(&task.id).unwrap_or_default(),
            attachments: attachments.remove(&task.id).unwrap_or_default(),
            mentions,
            task,
        })
        .collect())
}

// ─── Tasks ───────────────────────────────────────────────────────────────

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/",
    tag = "Tasks",
    summary = "タスク一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ListTasksQuery,
    ),
    responses(
        (status = 200, description = "タスク一覧", body = TaskListResponse),
        (status = 400, description = "条件式が不正", body = TaskQueryErrorResponse),
        CrudErrors,
    )
)]
pub async fn list_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<ListTasksQuery>,
) -> Result<Response, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let timezone = q.timezone.as_deref().unwrap_or("UTC");
    if timezone.len() > 100 || !service::timezone::exists(&state.db, timezone).await? {
        return Err(AppError::BadRequest);
    }
    let invalid = |errors| {
        (
            StatusCode::BAD_REQUEST,
            Json(TaskQueryErrorResponse {
                message: INVALID_TASK_QUERY.into(),
                errors,
            }),
        )
            .into_response()
    };
    let parsed = match parse::parse(q.q.as_deref().unwrap_or("")) {
        Ok(p) => p,
        Err(errors) => return Ok(invalid(errors)),
    };
    let resolved = match resolve::resolve(
        &state.db,
        &resolve::ResolveContext {
            project_id,
            viewer_id: auth.user_id,
        },
        parsed,
    )
    .await?
    {
        Ok(r) => r,
        Err(errors) => return Ok(invalid(errors)),
    };
    if resolved.sort.is_some() && q.sort.is_some() {
        return Ok(invalid(vec![parse::error(
            TaskQueryErrorCode::ConflictingSort,
            Some(service::task_query::lex::Key::Sort),
            None,
            q.q.clone().unwrap_or_default(),
        )]));
    }
    let mut query = tasks::Entity::find()
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null());
    // `is:archived` / `-is:archived` は書かれた分すべてを AND で満たす（互いに矛盾すれば 0 件）。
    // 式に無いときだけ従来の `is_archived` パラメーターに従う。
    if resolved.archived.is_empty() {
        query = query.filter(tasks::Column::IsArchived.eq(q.is_archived));
    }
    for archived in &resolved.archived {
        query = query.filter(tasks::Column::IsArchived.eq(*archived));
    }

    if let Some(sid) = q.status_id {
        query = query.filter(tasks::Column::StatusId.eq(sid));
    }
    if let Some(ref priority) = q.priority {
        let priority = parse_task_priority(priority)?;
        query = query.filter(tasks::Column::Priority.eq(priority));
    }
    if let Some(mid) = q.milestone_id {
        query = query.filter(tasks::Column::MilestoneId.eq(mid));
    }
    if let Some(tid) = q.task_type_id {
        query = query.filter(tasks::Column::TaskTypeId.eq(tid));
    }
    if let Some(sid) = q.sprint_id {
        query = query.filter(tasks::Column::SprintId.eq(sid));
    }
    if let Some(pid) = q.parent_task_id {
        query = query.filter(tasks::Column::ParentTaskId.eq(pid));
    }
    if let Some(uid) = q.created_by {
        query = query.filter(tasks::Column::CreatedBy.eq(uid));
    }
    if let (Some(from), Some(to)) = (q.planned_start_from, q.planned_start_to)
        && from > to
    {
        return Err(AppError::BadRequest);
    }
    if let Some(from) = q.planned_start_from {
        query = query.filter(tasks::Column::PlannedStartOn.gte(from));
    }
    if let Some(to) = q.planned_start_to {
        query = query.filter(tasks::Column::PlannedStartOn.lte(to));
    }
    // 「この人が担当」と「誰も担当していない」は同時に成り立たない。
    // 黙って片方を捨てると呼び出し側の間違いが表に出ないので弾く
    if q.unassigned && q.assignee_id.is_some() {
        return Err(AppError::BadRequest);
    }
    if let Some(uid) = q.assignee_id {
        query = query.filter(Expr::cust_with_values(
            "EXISTS (SELECT 1 FROM task_assignees WHERE task_assignees.task_id = tasks.id AND task_assignees.user_id = $1)",
            vec![sea_orm::Value::from(uid)],
        ));
    }
    if q.unassigned {
        query = query.filter(Expr::cust(
            "NOT EXISTS (SELECT 1 FROM task_assignees WHERE task_assignees.task_id = tasks.id)",
        ));
    }
    if let Some(lid) = q.label_id {
        query = query.filter(Expr::cust_with_values(
            "EXISTS (SELECT 1 FROM task_labels WHERE task_labels.task_id = tasks.id AND task_labels.label_id = $1)",
            vec![sea_orm::Value::from(lid)],
        ));
    }

    query = query.filter(filter::condition(&resolved, timezone));
    if q.root_only {
        // ページング前の同じ絞り込み条件を満たす親だけを存在扱いにする。
        // 親が条件外で子だけが条件内なら、その子をルートとして返す。
        let visible_parent_ids = query
            .clone()
            .select_only()
            .column(tasks::Column::Id)
            .into_query();
        query = query.filter(
            Condition::any()
                .add(tasks::Column::ParentTaskId.is_null())
                .add(tasks::Column::ParentTaskId.not_in_subquery(visible_parent_ids)),
        );
    }

    let sort = resolved
        .sort
        .map(TaskSort::from_spec)
        .unwrap_or_else(|| TaskSort::parse(q.sort.as_deref()));
    let limit = q.limit.clamp(1, 200);
    let total = query.clone().count(&state.db);

    // カーソルは並びのキーを持ち回るので、`offset` と混ぜると起点が二重になる。
    // 黙って片方を捨てると呼び出し側の間違いが表に出ないので弾く
    if q.cursor.is_some() && q.offset != 0 {
        return Err(AppError::BadRequest);
    }
    if let Some(raw) = &q.cursor {
        query = query.filter(sort.keyset_after(decode_cursor(raw)?)?);
    }

    query = match sort {
        TaskSort::UpdatedAtDesc => query.order_by_desc(tasks::Column::UpdatedAt),
        TaskSort::KeyAsc => query.order_by_asc(tasks::Column::SeqId),
        TaskSort::KeyDesc => query.order_by_desc(tasks::Column::SeqId),
        TaskSort::StatusAsc => query.order_by(status_sort_key(), Order::Asc),
        TaskSort::StatusDesc => query.order_by(status_sort_key(), Order::Desc),
        TaskSort::CreatedAtDesc => query.order_by_desc(tasks::Column::CreatedAt),
        TaskSort::TitleAsc => query.order_by_asc(tasks::Column::Title),
        TaskSort::TitleDesc => query.order_by_desc(tasks::Column::Title),
        TaskSort::AssigneeAsc => {
            query.order_by_with_nulls(assignee_sort_key(), Order::Asc, NullOrdering::Last)
        }
        TaskSort::AssigneeDesc => {
            query.order_by_with_nulls(assignee_sort_key(), Order::Desc, NullOrdering::Last)
        }
        TaskSort::PriorityAsc => query.order_by(priority_sort_key(), Order::Asc),
        TaskSort::PriorityDesc => query.order_by(priority_sort_key(), Order::Desc),
        TaskSort::DeadlineAsc => {
            query.order_by_with_nulls(tasks::Column::SoftDeadline, Order::Asc, NullOrdering::Last)
        }
        TaskSort::DeadlineDesc => {
            query.order_by_with_nulls(tasks::Column::SoftDeadline, Order::Desc, NullOrdering::Last)
        }
    };
    // 同じ値を持つ行の順序は Postgres 上で未定義。タイブレーカーが無いと、同じデータでも
    // ページ境界に同値の行があるだけで重複・欠落が出る。カーソルの不等式もこの並びと
    // 同じ形にする（priority / deadline は同値がもっと多い）
    query = query.order_by_desc(tasks::Column::Id);

    // 「まだ残っているか」は総数との比較ではなく 1 件多く引いて確かめる。
    // 総数は取得中に動くので、比較では終わらない「もっと見る」が残る
    let page = query.offset(q.offset).limit(limit + 1).all(&state.db);
    // 総数とページは独立なので並べる
    let (total, mut rows) = tokio::try_join!(total, page)?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let tasks = build_task_responses(&state.db, rows).await?;
    let next_cursor = if has_more {
        match tasks.last() {
            Some(task) => Some(sort.cursor_of(&state.db, task).await?),
            None => None,
        }
    } else {
        None
    };
    let matches = if resolved.has_positive_text() {
        matches::for_tasks(&state.db, project_id, &resolved, &tasks).await?
    } else {
        HashMap::new()
    };
    Ok(Json(TaskListResponse {
        matches,
        tasks,
        total,
        next_cursor,
    })
    .into_response())
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/",
    tag = "Tasks",
    summary = "タスク作成",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = CreateTaskRequest,
    responses(
        (status = 201, description = "作成されたタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn create_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<CreateTaskRequest>>,
) -> Result<(StatusCode, Json<TaskDetailResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let ctx = service::tasks::CreateTaskContext {
        tenant_id,
        project_id,
        actor_id: auth.user_id,
    };
    let txn = state.db.begin().await?;
    let model = service::tasks::create_task_in_txn(&txn, &ctx, payload).await?;
    txn.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(build_task_detail_response(&state, project_id, model, auth.user_id).await?),
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/bulk-create",
    tag = "Tasks",
    summary = "タスク一括作成",
    description = "1〜100 件を 1 トランザクションで作成する。1 件でも失敗したら全件ロールバックし、\
        400 で `tasks[i]: 理由` を返す。検証・通知・アクティビティ・Webhook は単体作成と同じで件数分出る。\
        同一リクエスト内のタスクは互いに参照できない。",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
    ),
    request_body = BulkCreateTasksRequest,
    responses(
        (status = 201, description = "作成されたタスク（入力と同じ順）", body = BulkCreateTasksResponse),
        CrudErrors,
    )
)]
pub async fn bulk_create_tasks(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id)): Path<(Uuid, Uuid)>,
    Valid(Json(payload)): Valid<Json<BulkCreateTasksRequest>>,
) -> Result<(StatusCode, Json<BulkCreateTasksResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;

    let ctx = service::tasks::CreateTaskContext {
        tenant_id,
        project_id,
        actor_id: auth.user_id,
    };
    let txn = state.db.begin().await?;
    // ロック順は単体作成と同じ「カウンター → sprint」。sprint は UUID 昇順でまとめて取り、
    // スプリント完了処理（UUID 昇順）と逆順にならないようにする。
    service::tasks::lock_task_counter(&txn, project_id).await?;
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
    let mut models = Vec::with_capacity(payload.tasks.len());
    for (i, item) in payload.tasks.into_iter().enumerate() {
        let model = service::tasks::create_task_in_txn(&txn, &ctx, item)
            .await
            .map_err(|e| match e {
                AppError::Internal(_) => e,
                other => AppError::BadRequestDetail(format!(
                    "tasks[{i}]: {}",
                    crate::handlers::task_extensions::bulk_error_reason(&other)
                )),
            })?;
        models.push(model);
    }
    txn.commit().await?;

    let tasks = build_task_detail_responses(&state, project_id, models, auth.user_id).await?;
    Ok((StatusCode::CREATED, Json(BulkCreateTasksResponse { tasks })))
}

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}",
    tag = "Tasks",
    summary = "タスク取得",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID（UUID または ENG-42 形式）"),
    ),
    responses(
        (status = 200, description = "タスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn get_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    Ok(Json(
        build_task_detail_response(&state, project_id, task, auth.user_id).await?,
    ))
}

/// 表示用 ID（テナントの `display_id`・プロジェクトのキー）と、タスクの ID から一度でタスクを引く。
///
/// テナント一覧・プロジェクト一覧・タスク取得の三本を直列に撃つ代わりの口。見えるかは三本と同じに
/// なるよう、プロジェクトは一覧と同じ [`service::access::listable_projects`] から引き、所属の判定は
/// タスク取得と同じ `ensure_tenant_access` と `resolve_task` に任せる。
#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/by-display-id/{display_id}/projects/by-key/{project_key}/tasks/{id}",
    tag = "Tasks",
    summary = "表示用 ID でタスク取得",
    description = "テナントの表示用 ID・プロジェクトのキー・タスクの ID（UUID または ENG-42 形式）から、一度でタスクを返す。\
入れない・見えない・存在しないは、どれも 404 で返し、表示用 ID が存在するかを漏らさない。\
プロジェクト一覧に出ないプロジェクト（個人プロジェクト）は対象外で 404。\
scope はテナント一覧・プロジェクト一覧・タスク取得と同じく `read:tenant`・`read:project`・`read:task` を求める。",
    params(
        ("display_id" = String, Path, description = "テナントの表示用 ID"),
        ("project_key" = String, Path, description = "プロジェクトのキー"),
        ("id" = String, Path, description = "タスクID（UUID または ENG-42 形式）"),
    ),
    responses(
        (status = 200, description = "タスクと、解決したテナントの ID", body = TaskByDisplayIdsResponse),
        CrudErrors,
    )
)]
pub async fn get_task_by_display_ids(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((display_id, project_key, id)): Path<(String, String, String)>,
) -> Result<Json<TaskByDisplayIdsResponse>, AppError> {
    // 三本（テナント一覧・プロジェクト一覧・タスク取得）が求める scope をすべて求める。
    // scope は表示用 ID を引く前に見るので、403 から存在は分からない
    auth.require_scope(entity::scopes::Scope::ReadTenant)?;
    auth.require_scope(entity::scopes::Scope::ReadProject)?;
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    let (tenant_id, project_id, task) =
        find_task_by_display_ids(&state, &auth, &display_id, &project_key, &id)
            .await
            .map_err(hide_existence)?;
    Ok(Json(TaskByDisplayIdsResponse {
        tenant_id,
        task: build_task_detail_response(&state, project_id, task, auth.user_id).await?,
    }))
}

/// 入れない（403）も 404 に揃え、表示用 ID が存在するかを漏らさない。
fn hide_existence(error: AppError) -> AppError {
    match error {
        AppError::Forbidden | AppError::ForbiddenDetail(_) => AppError::NotFound,
        other => other,
    }
}

async fn find_task_by_display_ids(
    state: &AppState,
    auth: &AuthUser,
    display_id: &str,
    project_key: &str,
    id: &str,
) -> Result<(Uuid, Uuid, tasks::Model), AppError> {
    let tenant = entity::tenants::Entity::find()
        .filter(entity::tenants::Column::DisplayId.eq(display_id))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let project = service::access::listable_projects(tenant.id)
        .filter(entity::projects::Column::Key.eq(project_key))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    // タスク取得（`get_task`）と同じ判定を、同じ引数で
    auth.ensure_tenant_access(state, tenant.id, Some(project.id))
        .await?;
    let task = resolve_task(state, tenant.id, project.id, id).await?;
    Ok((tenant.id, project.id, task))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}",
    tag = "Tasks",
    summary = "タスク更新",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = UpdateTaskRequest,
    responses(
        (status = 200, description = "更新後のタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn update_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(payload)): Valid<Json<UpdateTaskRequest>>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let task_id = task.id;
    let parent_changes = payload.clear_parent_task_id || payload.parent_task_id.is_some();
    let txn = if parent_changes {
        state
            .db
            .begin_with_config(Some(IsolationLevel::Serializable), None)
            .await?
    } else {
        state.db.begin().await?
    };

    // 種別は確かめるだけで、ロックは取らない（`milestone_id` と同じ。service::task_types の方針）。確認のあとに
    // 削除されたら FK が更新を弾き、assignment_error が 404 にする
    if !payload.clear_task_type_id
        && let Some(type_id) = payload.task_type_id
    {
        task_types::find_in_project(&txn, project_id, type_id).await?;
    }

    // スプリント完了・一括割り当てと同じく、スプリント → タスクの順にロックする。
    if !payload.clear_sprint_id
        && let Some(sprint_id) = payload.sprint_id
    {
        let sprint = sprints::Entity::find_by_id(sprint_id)
            .filter(sprints::Column::ProjectId.eq(project_id))
            .lock(LockType::Update)
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
        if sprint.status == sprints::SprintStatus::Completed {
            return Err(AppError::Conflict);
        }
    }

    // 本体・ラベル・担当者のスナップショットを同じロックの下で取得する。
    let task = tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let task_snapshot = task.clone();
    let existing_soft = task.soft_deadline.map(|dt| dt.with_timezone(&Utc));
    let existing_hard = task.hard_deadline.map(|dt| dt.with_timezone(&Utc));
    if let Some(ref assignees) = payload.assignees {
        for assignee in assignees {
            if assignee.role.is_empty() {
                return Err(AppError::BadRequest);
            }
            require_project_access(&txn, tenant_id, project_id, assignee.user_id).await?;
        }
    }

    let mut active: tasks::ActiveModel = task.into();
    // ステータスが変わるときの (変更前が完了, 変更後が完了)。担当者ごとの完了の判定に使う
    let mut status_move: Option<(bool, bool)> = None;
    if let Some(ref v) = payload.title {
        active.title = Set(v.clone());
    }
    if payload.clear_description {
        active.description = Set(None);
    } else if let Some(ref v) = payload.description {
        active.description = Set(Some(v.clone()));
    }
    if let Some(v) = payload.status_id {
        let status = project_statuses::Entity::find_by_id(v)
            .filter(project_statuses::Column::ProjectId.eq(project_id))
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
        if v != task_snapshot.status_id {
            let was_done = project_statuses::Entity::find_by_id(task_snapshot.status_id)
                .one(&txn)
                .await?
                .is_some_and(|old| old.is_done());
            status_move = Some((was_done, status.is_done()));
        }
        if status.is_done() {
            ensure_required_custom_fields(
                &txn,
                project_id,
                task_id,
                payload.custom_field_values.as_deref(),
            )
            .await?;
        }
        active.completed_at = if status.is_done() {
            match active.completed_at.clone() {
                sea_orm::ActiveValue::Set(Some(completed_at))
                | sea_orm::ActiveValue::Unchanged(Some(completed_at)) => Set(Some(completed_at)),
                _ => Set(Some(chrono::Utc::now().into())),
            }
        } else {
            Set(None)
        };
        active.status_id = Set(v);
    }
    if let Some(v) = payload.require_all_assignees_done {
        active.require_all_assignees_done = Set(v);
    }
    if let Some(v) = payload.priority {
        active.priority = Set(v);
    }
    if let Some(v) = payload.progress_pct {
        active.progress_pct = Set(v);
    }
    if payload.clear_milestone_id {
        active.milestone_id = Set(None);
    } else if let Some(v) = payload.milestone_id {
        milestones::Entity::find_by_id(v)
            .filter(milestones::Column::ProjectId.eq(project_id))
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
        active.milestone_id = Set(Some(v));
    }
    // 外す指定が値の指定より優先される（`clear_*` の他の項目と同じ）
    if payload.clear_task_type_id {
        active.task_type_id = Set(None);
    } else if let Some(v) = payload.task_type_id {
        // 確認は、タスク行を取る前に済ませている
        active.task_type_id = Set(Some(v));
    }
    if payload.clear_sprint_id {
        active.sprint_id = Set(None);
    } else if let Some(v) = payload.sprint_id {
        active.sprint_id = Set(Some(v));
    }
    if payload.clear_soft_deadline {
        active.soft_deadline = Set(None);
    } else if let Some(v) = payload.soft_deadline {
        active.soft_deadline = Set(Some(v.into()));
    }
    if payload.clear_hard_deadline {
        active.hard_deadline = Set(None);
    } else if let Some(v) = payload.hard_deadline {
        active.hard_deadline = Set(Some(v.into()));
    }
    if payload.clear_planned_start_on {
        active.planned_start_on = Set(None);
    } else if let Some(v) = payload.planned_start_on {
        active.planned_start_on = Set(Some(v));
    }

    let effective_soft = if payload.clear_soft_deadline {
        None
    } else if let Some(v) = payload.soft_deadline {
        Some(v)
    } else {
        existing_soft
    };
    let effective_hard = if payload.clear_hard_deadline {
        None
    } else if let Some(v) = payload.hard_deadline {
        Some(v)
    } else {
        existing_hard
    };
    if let (Some(s), Some(h)) = (effective_soft, effective_hard)
        && s >= h
    {
        return Err(AppError::BadRequest);
    }

    if payload.clear_estimated_minutes {
        active.estimated_minutes = Set(None);
    } else if let Some(v) = payload.estimated_minutes {
        active.estimated_minutes = Set(Some(v));
    }
    if let Some(v) = payload.is_archived {
        active.is_archived = Set(v);
    }
    active.updated_at = Set(chrono::Utc::now().into());

    if payload.label_ids.is_some()
        || !payload.add_label_ids.is_empty()
        || !payload.remove_label_ids.is_empty()
    {
        let before_labels = task_label_entries(&txn, task_id).await?;
        let mut unique = payload
            .label_ids
            .clone()
            .unwrap_or_else(|| before_labels.iter().map(|(id, _)| *id).collect());
        unique.extend(&payload.add_label_ids);
        unique.sort();
        unique.dedup();
        // 除去が最後。同じ ID を追加・除去した場合は除去を優先する。
        unique.retain(|id| !payload.remove_label_ids.contains(id));
        if !unique.is_empty() {
            let in_project = labels::Entity::find()
                .filter(labels::Column::Id.is_in(unique.clone()))
                .filter(labels::Column::ProjectId.eq(project_id))
                .all(&txn)
                .await?;
            if in_project.len() != unique.len() {
                return Err(AppError::BadRequest);
            }
        }
        task_labels::Entity::delete_many()
            .filter(task_labels::Column::TaskId.eq(task_id))
            .exec(&txn)
            .await?;
        for lid in unique {
            task_labels::ActiveModel {
                task_id: Set(task_id),
                label_id: Set(lid),
            }
            .insert(&txn)
            .await?;
        }
        let after_labels = task_label_entries(&txn, task_id).await?;
        record_label_diff(
            &txn,
            task_id,
            Some(auth.user_id),
            &before_labels,
            &after_labels,
        )
        .await?;
    }

    if parent_changes {
        let fresh = tasks::Entity::find_by_id(task_id)
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;

        if payload.clear_parent_task_id {
            active.parent_task_id = Set(None);
        } else if let Some(new_parent_id) = payload.parent_task_id {
            if new_parent_id == fresh.id {
                return Err(AppError::Conflict);
            }
            if is_ancestor_of(&txn, project_id, fresh.id, new_parent_id).await? {
                return Err(AppError::Conflict);
            }
            tasks::Entity::find_by_id(new_parent_id)
                .filter(tasks::Column::ProjectId.eq(project_id))
                .filter(tasks::Column::DeletedAt.is_null())
                .one(&txn)
                .await?
                .ok_or(AppError::NotFound)?;
            active.parent_task_id = Set(Some(new_parent_id));
        }
    }
    let updated = active
        .update(&txn)
        .await
        .map_err(task_types::assignment_error)?;
    if let Some(ref desired) = payload.assignees {
        let current = task_assignees::Entity::find()
            .filter(task_assignees::Column::TaskId.eq(task_id))
            .all(&txn)
            .await?;
        let mut seen = HashSet::new();
        for assignee in desired {
            if !seen.insert(assignee.user_id)
                || current.iter().any(|old| old.user_id == assignee.user_id)
            {
                continue;
            }
            task_assignees::ActiveModel {
                id: Set(Uuid::new_v4()),
                task_id: Set(task_id),
                user_id: Set(assignee.user_id),
                role: Set(assignee.role.clone()),
                assigned_at: Set(chrono::Utc::now().into()),
                completed_at: Set(None),
            }
            .insert(&txn)
            .await?;
            record_activity(
                &txn,
                task_id,
                Some(auth.user_id),
                "assignee_added",
                serde_json::json!({ "user_id": assignee.user_id, "role": assignee.role }),
            )
            .await?;
            notify_assigned(
                &txn,
                project_id,
                task_id,
                assignee.user_id,
                auth.user_id,
                &assignee.role,
            )
            .await?;
        }
        for assignee in current {
            if !seen.contains(&assignee.user_id) {
                task_assignees::Entity::delete_by_id(assignee.id)
                    .exec(&txn)
                    .await?;
                record_activity(
                    &txn,
                    task_id,
                    Some(auth.user_id),
                    "assignee_removed",
                    serde_json::json!({ "user_id": assignee.user_id }),
                )
                .await?;
            }
        }
    }

    // 担当者ごとの完了。担当者の置き換えと同じ要求で完了へ移す場合に、置き換え後の担当者で判定する
    if status_move == Some((false, true)) {
        service::task_completion::ensure_can_enter_done(&txn, &updated).await?;
    }
    if status_move == Some((true, false))
        || (task_snapshot.require_all_assignees_done && !updated.require_all_assignees_done)
    {
        service::task_completion::reset_assignee_completions(&txn, task_id).await?;
    }

    // 説明文のメンション。編集では、編集前に無く新しく増えた印の者だけに通知する
    if !payload.clear_description
        && let Some(ref description) = payload.description
    {
        let old_mentioned = match task_snapshot.description.as_deref() {
            Some(old) => extract_mentions(&txn, old, project_id).await?,
            None => vec![],
        };
        let added: Vec<Uuid> = extract_mentions(&txn, description, project_id)
            .await?
            .into_iter()
            .filter(|id| !old_mentioned.contains(id))
            .collect();
        notify_description_mentioned(&txn, project_id, task_id, &added, auth.user_id).await?;
    }

    record_task_field_activities(
        &txn,
        task_id,
        auth.user_id,
        project_id,
        &task_snapshot,
        &payload,
    )
    .await?;
    service::task_description_revisions::record(
        &txn,
        task_id,
        task_snapshot.description.as_deref(),
        task_snapshot.updated_at,
        updated.description.as_deref(),
        Some(auth.user_id),
    )
    .await?;
    if let Some(ref values) = payload.custom_field_values {
        upsert_task_custom_field_values(&txn, project_id, task_id, values).await?;
    }
    let linked = service::github::sync::mark_pending_push(&txn, task_id).await?;
    txn.commit().await?;
    if linked {
        crate::handlers::github::enqueue_issue_push(&state, task_id).await;
    }
    Ok(Json(
        build_task_detail_response(&state, project_id, updated, auth.user_id).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}",
    tag = "Tasks",
    summary = "タスク削除（ソフト）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn delete_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    if task.created_by != auth.user_id
        && !is_tenant_owner(&state.db, tenant_id, auth.user_id).await?
    {
        return Err(AppError::Forbidden);
    }
    let mut active: tasks::ActiveModel = task.into();
    active.deleted_at = Set(Some(chrono::Utc::now().into()));
    active.update(&state.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/archive",
    tag = "Tasks",
    summary = "タスクをアーカイブ",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "アーカイブ後のタスク", body = TaskResponse),
        CrudErrors,
    )
)]
pub async fn archive_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let task_id = task.id;
    let txn = state.db.begin().await?;
    let mut active: tasks::ActiveModel = task.into();
    active.is_archived = Set(true);
    active.updated_at = Set(chrono::Utc::now().into());
    let updated = active.update(&txn).await?;
    record_activity(
        &txn,
        task_id,
        Some(auth.user_id),
        "archived",
        serde_json::json!({}),
    )
    .await?;
    txn.commit().await?;
    Ok(Json(build_task_response(&state.db, updated).await?))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/unarchive",
    tag = "Tasks",
    summary = "タスクのアーカイブ解除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "アーカイブ解除後のタスク", body = TaskResponse),
        CrudErrors,
    )
)]
pub async fn unarchive_task(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let task_id = task.id;
    let txn = state.db.begin().await?;
    let mut active: tasks::ActiveModel = task.into();
    active.is_archived = Set(false);
    active.updated_at = Set(chrono::Utc::now().into());
    let updated = active.update(&txn).await?;
    record_activity(
        &txn,
        task_id,
        Some(auth.user_id),
        "unarchived",
        serde_json::json!({}),
    )
    .await?;
    txn.commit().await?;
    Ok(Json(build_task_response(&state.db, updated).await?))
}

// ─── Assignees ───────────────────────────────────────────────────────────

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/assignees",
    tag = "Tasks",
    summary = "担当者一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "担当者一覧", body = [TaskAssigneeResponse]),
        CrudErrors,
    )
)]
pub async fn list_assignees(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<Vec<TaskAssigneeResponse>>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let assignees = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .all(&state.db)
        .await?;
    Ok(Json(assignees.into_iter().map(Into::into).collect()))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/assignees",
    tag = "Tasks",
    summary = "担当者追加",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = AddAssigneeRequest,
    responses(
        (status = 201, description = "追加された担当者", body = TaskAssigneeResponse),
        CrudErrors,
    )
)]
pub async fn add_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Valid(Json(payload)): Valid<Json<AddAssigneeRequest>>,
) -> Result<(StatusCode, Json<TaskAssigneeResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    require_project_access(&state.db, tenant_id, project_id, payload.user_id).await?;
    let role = payload.role.clone();
    let txn = state.db.begin().await?;
    // 「自分の分の完了」と重なっても判定がずれないよう、先にタスク行をロックする
    service::task_completion::lock_task(&txn, project_id, task.id).await?;
    let duplicate = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .filter(task_assignees::Column::UserId.eq(payload.user_id))
        .one(&txn)
        .await?;
    if duplicate.is_some() {
        return Err(AppError::Conflict);
    }
    let assignee = task_assignees::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task.id),
        user_id: Set(payload.user_id),
        role: Set(role.clone()),
        assigned_at: Set(chrono::Utc::now().into()),
        completed_at: Set(None),
    }
    .insert(&txn)
    .await?;
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "assignee_added",
        serde_json::json!({
            "user_id": payload.user_id,
            "role": role,
        }),
    )
    .await?;
    notify_assigned(
        &txn,
        project_id,
        task.id,
        payload.user_id,
        auth.user_id,
        &role,
    )
    .await?;
    txn.commit().await?;
    Ok((StatusCode::CREATED, Json(assignee.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    put,
    path = "/{id}/assignees/{user_id}",
    tag = "Tasks",
    summary = "担当者ロール変更",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    request_body = UpdateAssigneeRequest,
    responses(
        (status = 200, description = "更新後の担当者", body = TaskAssigneeResponse),
        CrudErrors,
    )
)]
pub async fn update_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
    Valid(Json(payload)): Valid<Json<UpdateAssigneeRequest>>,
) -> Result<Json<TaskAssigneeResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let txn = state.db.begin().await?;
    service::task_completion::lock_task(&txn, project_id, task.id).await?;
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .filter(task_assignees::Column::UserId.eq(user_id))
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut active: task_assignees::ActiveModel = assignee.into();
    active.role = Set(payload.role);
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok(Json(updated.into()))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/assignees/{user_id}",
    tag = "Tasks",
    summary = "担当者削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn remove_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let txn = state.db.begin().await?;
    // 完了処理と同じ順（タスク行 → 担当者行）でロックする
    service::task_completion::lock_task(&txn, project_id, task.id).await?;
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .filter(task_assignees::Column::UserId.eq(user_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    task_assignees::Entity::delete_by_id(assignee.id)
        .exec(&txn)
        .await?;
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "assignee_removed",
        serde_json::json!({ "user_id": user_id }),
    )
    .await?;
    txn.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/assignees/{user_id}/complete",
    tag = "Tasks",
    summary = "自分の担当分を完了にする",
    description = "`require_all_assignees_done` が on のタスクで、本人だけが自分の分を完了にできる。\
        最後の 1 人が完了にすると、タスクを既定の完了ステータスへ移す。off のタスクは 409 `completion-not-required`",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID（本人のみ）"),
    ),
    responses(
        (status = 200, description = "更新後のタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn complete_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    if user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    let txn = state.db.begin().await?;
    let outcome =
        service::task_completion::complete_assignee(&txn, project_id, task.id, user_id).await?;
    txn.commit().await?;
    if outcome.pending_push {
        crate::handlers::github::enqueue_issue_push(&state, task.id).await;
    }
    Ok(Json(
        build_task_detail_response(&state, project_id, outcome.task, auth.user_id).await?,
    ))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/assignees/{user_id}/reopen",
    tag = "Tasks",
    summary = "自分の担当分の完了を取り消す",
    description = "本人だけが取り消せる。タスクが完了済みの間は 409 `task-already-done`（先にステータスを戻す）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("user_id" = Uuid, Path, description = "ユーザーID（本人のみ）"),
    ),
    responses(
        (status = 200, description = "更新後のタスク", body = TaskDetailResponse),
        CrudErrors,
    )
)]
pub async fn reopen_assignee(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, user_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<Json<TaskDetailResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    if user_id != auth.user_id {
        return Err(AppError::Forbidden);
    }
    let txn = state.db.begin().await?;
    let task =
        service::task_completion::reopen_assignee(&txn, project_id, task.id, user_id).await?;
    txn.commit().await?;
    Ok(Json(
        build_task_detail_response(&state, project_id, task, auth.user_id).await?,
    ))
}

// ─── Relations ───────────────────────────────────────────────────────────

#[axum::debug_handler]
#[utoipa::path(
    get,
    path = "/{id}/relations",
    tag = "Tasks",
    summary = "依存関係一覧",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    responses(
        (status = 200, description = "依存関係", body = TaskRelationsResponse),
        CrudErrors,
    )
)]
pub async fn list_relations(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
) -> Result<Json<TaskRelationsResponse>, AppError> {
    auth.require_scope(entity::scopes::Scope::ReadTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;

    let parent = if let Some(parent_id) = task.parent_task_id {
        tasks::Entity::find_by_id(parent_id)
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .one(&state.db)
            .await?
    } else {
        None
    };

    let subtasks = tasks::Entity::find()
        .filter(tasks::Column::ParentTaskId.eq(task.id))
        .filter(tasks::Column::DeletedAt.is_null())
        .order_by_asc(tasks::Column::CreatedAt)
        .order_by_asc(tasks::Column::Id)
        .all(&state.db)
        .await?;

    let blocks_rels = task_relations::Entity::find()
        .filter(task_relations::Column::BlockerTaskId.eq(task.id))
        .all(&state.db)
        .await?;
    let blocked_ids: Vec<Uuid> = blocks_rels.iter().map(|r| r.blocked_task_id).collect();
    let blocked_models = if blocked_ids.is_empty() {
        vec![]
    } else {
        tasks::Entity::find()
            .filter(tasks::Column::Id.is_in(blocked_ids))
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .all(&state.db)
            .await?
    };
    let blocked_tasks: HashMap<Uuid, TaskResponse> =
        build_task_responses(&state.db, blocked_models)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
    let mut blocks: Vec<RelationEntry> = blocks_rels
        .into_iter()
        .filter_map(|rel| {
            blocked_tasks
                .get(&rel.blocked_task_id)
                .map(|t| RelationEntry {
                    relation_id: rel.id,
                    task: t.clone(),
                })
        })
        .collect();

    let blocked_rels = task_relations::Entity::find()
        .filter(task_relations::Column::BlockedTaskId.eq(task.id))
        .all(&state.db)
        .await?;
    let blocker_ids: Vec<Uuid> = blocked_rels.iter().map(|r| r.blocker_task_id).collect();
    let blocker_models = if blocker_ids.is_empty() {
        vec![]
    } else {
        tasks::Entity::find()
            .filter(tasks::Column::Id.is_in(blocker_ids))
            .filter(tasks::Column::ProjectId.eq(project_id))
            .filter(tasks::Column::DeletedAt.is_null())
            .all(&state.db)
            .await?
    };
    let blocker_tasks: HashMap<Uuid, TaskResponse> =
        build_task_responses(&state.db, blocker_models)
            .await?
            .into_iter()
            .map(|t| (t.id, t))
            .collect();
    let mut blocked_by: Vec<RelationEntry> = blocked_rels
        .into_iter()
        .filter_map(|rel| {
            blocker_tasks
                .get(&rel.blocker_task_id)
                .map(|t| RelationEntry {
                    relation_id: rel.id,
                    task: t.clone(),
                })
        })
        .collect();

    // 一覧の行の blockers（seq_id 昇順）とホバーカードの並びを揃える
    for entries in [&mut blocks, &mut blocked_by] {
        entries.sort_by(|a, b| {
            a.task
                .seq_id
                .cmp(&b.task.seq_id)
                .then(a.relation_id.cmp(&b.relation_id))
        });
    }

    Ok(Json(TaskRelationsResponse {
        parent: match parent {
            Some(parent) => Some(build_task_response(&state.db, parent).await?),
            None => None,
        },
        subtasks: build_task_responses(&state.db, subtasks).await?,
        blocks,
        blocked_by,
    }))
}

#[axum::debug_handler]
#[utoipa::path(
    post,
    path = "/{id}/relations",
    tag = "Tasks",
    summary = "依存関係追加（循環検出あり）",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
    ),
    request_body = AddRelationRequest,
    responses(
        (status = 201, description = "追加された依存関係", body = TaskRelationResponse),
        CrudErrors,
    )
)]
pub async fn add_relation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id)): Path<(Uuid, Uuid, String)>,
    Json(payload): Json<AddRelationRequest>,
) -> Result<(StatusCode, Json<TaskRelationResponse>), AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    resolve_task(
        &state,
        tenant_id,
        project_id,
        &payload.target_task_id.to_string(),
    )
    .await?;

    let (blocker, blocked) = match payload.relation_type.as_str() {
        "blocks" => (task.id, payload.target_task_id),
        "blocked_by" => (payload.target_task_id, task.id),
        _ => return Err(AppError::BadRequest),
    };

    // SERIALIZABLE: prevent concurrent inverse relations from bypassing cycle detection
    // (READ COMMITTED allows both T1/T2 to pass would_create_cycle before either commits).
    let txn = state
        .db
        .begin_with_config(Some(IsolationLevel::Serializable), None)
        .await?;
    if would_create_cycle(&txn, project_id, blocker, blocked).await? {
        return Err(AppError::Conflict);
    }

    let rel = match (task_relations::ActiveModel {
        id: Set(Uuid::new_v4()),
        blocker_task_id: Set(blocker),
        blocked_task_id: Set(blocked),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&txn)
    .await)
    {
        Ok(rel) => rel,
        Err(e) if is_postgres_unique_violation(&e) => return Err(AppError::Conflict),
        Err(e) => return Err(e.into()),
    };
    let target_task = tasks::Entity::find_by_id(payload.target_task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let relation_type = if payload.relation_type == "blocked_by" {
        "blocks"
    } else {
        payload.relation_type.as_str()
    };
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "relation_added",
        serde_json::json!({
            "type": relation_type,
            "target_seq_id": target_task.seq_id,
        }),
    )
    .await?;
    txn.commit().await?;

    Ok((StatusCode::CREATED, Json(rel.into())))
}

#[axum::debug_handler]
#[utoipa::path(
    delete,
    path = "/{id}/relations/{relation_id}",
    tag = "Tasks",
    summary = "依存関係削除",
    params(
        ("tenant_id" = Uuid, Path, description = "テナントID"),
        ("project_id" = Uuid, Path, description = "プロジェクトID"),
        ("id" = String, Path, description = "タスクID"),
        ("relation_id" = Uuid, Path, description = "依存関係ID"),
    ),
    responses(
        (status = 204, description = "削除しました"),
        CrudErrors,
    )
)]
pub async fn remove_relation(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((tenant_id, project_id, id, relation_id)): Path<(Uuid, Uuid, String, Uuid)>,
) -> Result<StatusCode, AppError> {
    auth.require_scope(entity::scopes::Scope::WriteTask)?;
    auth.ensure_tenant_access(&state, tenant_id, Some(project_id))
        .await?;
    let task = resolve_task(&state, tenant_id, project_id, &id).await?;
    let rel = task_relations::Entity::find_by_id(relation_id)
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    if rel.blocker_task_id != task.id && rel.blocked_task_id != task.id {
        return Err(AppError::NotFound);
    }
    let other_task_id = if rel.blocker_task_id == task.id {
        rel.blocked_task_id
    } else {
        rel.blocker_task_id
    };
    let other_task = tasks::Entity::find_by_id(other_task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .one(&state.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let relation_type = if rel.blocker_task_id == task.id {
        "blocks"
    } else {
        "blocked_by"
    };
    let txn = state.db.begin().await?;
    task_relations::Entity::delete_by_id(relation_id)
        .exec(&txn)
        .await?;
    record_activity(
        &txn,
        task.id,
        Some(auth.user_id),
        "relation_removed",
        serde_json::json!({
            "type": relation_type,
            "target_seq_id": other_task.seq_id,
        }),
    )
    .await?;
    txn.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod task_query_cursor_tests {
    use super::*;
    #[test]
    fn updated_cursor_rejects_a_different_sort() {
        let cursor = TaskCursor::UpdatedAtDesc {
            updated_at: Utc::now(),
            id: Uuid::new_v4(),
        };
        assert!(TaskSort::TitleAsc.keyset_after(cursor).is_err());
        let cursor = TaskCursor::UpdatedAtDesc {
            updated_at: Utc::now(),
            id: Uuid::new_v4(),
        };
        assert!(TaskSort::UpdatedAtDesc.keyset_after(cursor).is_ok());
    }
}
