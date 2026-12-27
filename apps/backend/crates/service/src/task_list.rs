//! タスク一覧（絞り込み・並び・keyset ページング）。

use crate::db_handle::DbConn;
use sea_orm::sea_query::{CaseStatement, Expr, ExprTrait, Func, NullOrdering, SimpleExpr};
use sea_orm::{
    ActiveEnum, ColumnTrait, Condition, ConnectionTrait, EntityTrait, Iterable, JoinType, Order,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, RelationTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
};
use std::collections::HashMap;

use common::cursor::{decode_cursor, encode_cursor};
use common::error::AppError;
use entity::{project_statuses, task_assignees, tasks, users};
use payload::task_query::*;
use payload::tasks::*;

use crate::task_query::{filter, matches, parse, resolve};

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

/// タスクの一覧を 1 ページぶん返す。条件式（`q`）の誤りは内側の `Err` で返す
/// （呼び出し側が 400 の応答に直す）。
pub async fn list_tasks<C: DbConn>(
    db: &C,
    project_id: Uuid,
    read: &crate::access::ProjectRead,
    q: ListTasksQuery,
) -> Result<Result<TaskListResponse, Vec<TaskQueryError>>, AppError> {
    let db = db.conn();
    let public = read.is_public();
    let timezone = q.timezone.as_deref().unwrap_or("UTC");
    if timezone.len() > 100 || !crate::timezone::exists(db, timezone).await? {
        return Err(AppError::BadRequest);
    }
    let parsed = match parse::parse(q.q.as_deref().unwrap_or("")) {
        Ok(p) => p,
        Err(errors) => return Ok(Err(errors)),
    };
    let resolved = match resolve::resolve(
        db,
        &resolve::ResolveContext {
            project_id,
            viewer_id: read.user_id(),
            public,
        },
        parsed,
    )
    .await?
    {
        Ok(r) => r,
        Err(errors) => return Ok(Err(errors)),
    };
    if resolved.sort.is_some() && q.sort.is_some() {
        return Ok(Err(vec![parse::error(
            TaskQueryErrorCode::ConflictingSort,
            Some(crate::task_query::lex::Key::Sort),
            None,
            q.q.clone().unwrap_or_default(),
        )]));
    }
    let mut query = tasks::Entity::find()
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null());
    if public {
        query = query.filter(tasks::Column::MembersOnly.eq(false));
    }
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
        if public {
            // 隠れた親の UUID を指定しても子が返らないよう、親の可視性も照合する
            query = query.filter(Expr::cust_with_values(
                "EXISTS (SELECT 1 FROM tasks parent WHERE parent.id = tasks.parent_task_id AND parent.id = $1 AND parent.project_id = tasks.project_id AND parent.deleted_at IS NULL AND parent.members_only = false)",
                vec![sea_orm::Value::from(pid)],
            ));
        }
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

    query = query.filter(filter::condition(&resolved, timezone, public));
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
    let total = query.clone().count(db);

    // sea-query の Postgres バインダーは u64 を i64 へ unwrap で変換するので、越える値は先に弾く
    if i64::try_from(q.offset).is_err() {
        return Err(AppError::BadRequest);
    }
    // カーソルは並びのキーを持ち回るので、`offset` と混ぜると起点が二重になる。
    // 黙って片方を捨てると呼び出し側の間違いが表に出ないので弾く
    if q.cursor.is_some() && q.offset != 0 {
        return Err(AppError::BadRequest);
    }
    // 公開読み取りは匿名でも届くので、深い offset で重い走査を繰り返させない（search_tasks と同じ上限）。
    // 深いページは cursor で読む
    if public && q.offset > 10_000 {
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
    let page = query.offset(q.offset).limit(limit + 1).all(db);
    // 総数とページは独立なので並べる
    let (total, mut rows) = tokio::try_join!(total, page)?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let tasks = crate::task_responses::build_task_responses_read(db, rows, read).await?;
    let next_cursor = if has_more {
        match tasks.last() {
            Some(task) => Some(sort.cursor_of(db, task).await?),
            None => None,
        }
    } else {
        None
    };
    let matches = if resolved.has_positive_text() {
        matches::for_tasks(db, project_id, &resolved, &tasks, public).await?
    } else {
        HashMap::new()
    };
    Ok(Ok(TaskListResponse {
        matches,
        tasks,
        total,
        next_cursor,
    }))
}

#[cfg(test)]
mod task_query_cursor_tests {
    use super::*;
    use chrono::Utc;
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
