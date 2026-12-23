use crate::db_handle::DbConn;
use std::collections::{HashMap, HashSet};

use chrono::Utc;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, Statement,
    prelude::Uuid,
};

use crate::error::AppError;
use entity::{labels, project_task_types, task_assignees, task_labels, tasks, users};
use payload::labels::LabelResponse;
use payload::task_types::TaskTypeResponse;
use payload::tasks::{TaskAssigneeSummary, TaskBlockerRef, TaskDetailResponse, TaskResponse};
use payload::users::UserSummary;

fn sort_task_labels(task_labels: &mut [LabelResponse]) {
    task_labels.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
}

/// tasks::Model の集合からユーザー情報（作成者・担当者）とラベル・種別を埋め込んだ
/// TaskResponse を組み立てる。関連はバッチ取得で、互いに独立な取得は 2 波に分けて並べる
/// （第 1 波: 担当・ラベル付け・種別・blocker・blocking 数、第 2 波: ラベル・利用者）。
/// 空の ID 集合では問い合わせない。同じ接続（トランザクション）の上で動き、別の接続を使わない。
pub async fn build_task_responses<C: ConnectionTrait>(
    db: &C,
    task_models: Vec<tasks::Model>,
) -> Result<Vec<TaskResponse>, AppError> {
    build_task_responses_inner(db, task_models, false).await
}

/// 読み取り権限つきで応答を組む。公開時は隠れた親を外し、blocker の参照と件数も
/// 可視のタスクだけに絞る。所属時は [`build_task_responses`] と同じ。
pub async fn build_task_responses_read<C: ConnectionTrait>(
    db: &C,
    task_models: Vec<tasks::Model>,
    read: &crate::access::ProjectRead,
) -> Result<Vec<TaskResponse>, AppError> {
    build_task_responses_inner(db, task_models, read.is_public()).await
}

async fn build_task_responses_inner<C: ConnectionTrait>(
    db: &C,
    mut task_models: Vec<tasks::Model>,
    public: bool,
) -> Result<Vec<TaskResponse>, AppError> {
    if task_models.is_empty() {
        return Ok(Vec::new());
    }
    if public {
        let parent_ids: HashSet<Uuid> = task_models
            .iter()
            .filter_map(|t| t.parent_task_id)
            .collect();
        if !parent_ids.is_empty() {
            let project_ids: HashSet<Uuid> = task_models.iter().map(|t| t.project_id).collect();
            let visible: HashSet<Uuid> = tasks::Entity::find()
                .filter(tasks::Column::Id.is_in(parent_ids))
                .filter(tasks::Column::ProjectId.is_in(project_ids))
                .filter(tasks::Column::DeletedAt.is_null())
                .filter(tasks::Column::MembersOnly.eq(false))
                .all(db)
                .await?
                .into_iter()
                .map(|t| t.id)
                .collect();
            for task in &mut task_models {
                if task.parent_task_id.is_some_and(|id| !visible.contains(&id)) {
                    task.parent_task_id = None;
                }
            }
        }
    }

    let task_ids: Vec<Uuid> = task_models.iter().map(|t| t.id).collect();
    let task_type_ids: HashSet<Uuid> = task_models.iter().filter_map(|t| t.task_type_id).collect();
    let (assignee_rows, task_label_rows, task_type_map, (mut blockers_by_task, blocking_counts)) =
        tokio::try_join!(
            async {
                Ok::<_, AppError>(
                    task_assignees::Entity::find()
                        .filter(task_assignees::Column::TaskId.is_in(task_ids.clone()))
                        .all(db)
                        .await?,
                )
            },
            async {
                Ok::<_, AppError>(
                    task_labels::Entity::find()
                        .filter(task_labels::Column::TaskId.is_in(task_ids.clone()))
                        .all(db)
                        .await?,
                )
            },
            async {
                if task_type_ids.is_empty() {
                    return Ok(HashMap::new());
                }
                Ok::<_, AppError>(
                    project_task_types::Entity::find()
                        .filter(project_task_types::Column::Id.is_in(task_type_ids))
                        .all(db)
                        .await?
                        .into_iter()
                        .map(|t| (t.id, TaskTypeResponse::from(t)))
                        .collect::<HashMap<_, _>>(),
                )
            },
            block_relations(db, &task_ids, public),
        )?;

    let label_ids: HashSet<Uuid> = task_label_rows.iter().map(|tl| tl.label_id).collect();
    let mut user_ids: HashSet<Uuid> = task_models.iter().map(|t| t.created_by).collect();
    user_ids.extend(assignee_rows.iter().map(|a| a.user_id));
    let (label_map, user_map) = tokio::try_join!(
        async {
            if label_ids.is_empty() {
                return Ok(HashMap::new());
            }
            Ok::<_, AppError>(
                labels::Entity::find()
                    .filter(labels::Column::Id.is_in(label_ids))
                    .all(db)
                    .await?
                    .into_iter()
                    .map(|l| (l.id, LabelResponse::from(l)))
                    .collect::<HashMap<_, _>>(),
            )
        },
        async {
            Ok::<_, AppError>(
                users::Entity::find()
                    .filter(users::Column::Id.is_in(user_ids))
                    .all(db)
                    .await?
                    .into_iter()
                    .map(|u| (u.id, UserSummary::from(u)))
                    .collect::<HashMap<_, _>>(),
            )
        },
    )?;

    let mut labels_by_task: HashMap<Uuid, Vec<LabelResponse>> = HashMap::new();
    for tl in task_label_rows {
        if let Some(label) = label_map.get(&tl.label_id) {
            labels_by_task
                .entry(tl.task_id)
                .or_default()
                .push(label.clone());
        }
    }
    // task_labels の行順は不定なので、名前順（同名時は ID 順）で決定的にする。
    for task_labels in labels_by_task.values_mut() {
        sort_task_labels(task_labels);
    }

    let mut assignees_by_task: HashMap<Uuid, Vec<TaskAssigneeSummary>> = HashMap::new();
    for a in assignee_rows {
        if let Some(user) = user_map.get(&a.user_id) {
            assignees_by_task
                .entry(a.task_id)
                .or_default()
                .push(TaskAssigneeSummary {
                    role: a.role,
                    user: user.clone(),
                    completed_at: a.completed_at.map(|dt| dt.with_timezone(&Utc)),
                });
        }
    }

    Ok(task_models
        .into_iter()
        .map(|t| {
            // created_by は users への FK なので通常必ず解決できるが、FK 制約外の経路
            // （直接 DB 操作等）で作成者行だけ欠損しても一覧全体を落とさず null に
            // 縮退する（担当者欠損のスキップと同方針で可用性を優先）。
            let created_by = user_map.get(&t.created_by).cloned();
            let assignees = assignees_by_task.remove(&t.id).unwrap_or_default();
            let task_labels = labels_by_task.remove(&t.id).unwrap_or_default();
            let task_type = t
                .task_type_id
                .and_then(|id| task_type_map.get(&id).cloned());
            let blockers = blockers_by_task.remove(&t.id).unwrap_or_default();
            let blocking_count = blocking_counts.get(&t.id).copied().unwrap_or(0);
            TaskResponse::from_parts(
                t,
                created_by,
                assignees,
                task_labels,
                task_type,
                blockers,
                blocking_count,
            )
        })
        .collect())
}

#[derive(FromQueryResult)]
struct BlockerRow {
    blocked_task_id: Uuid,
    id: Uuid,
    seq_id: i32,
}

#[derive(FromQueryResult)]
struct BlockingCountRow {
    blocker_task_id: Uuid,
    total: i64,
}

/// 条件式の `is:blocked` / `is:blocking`（task_query::filter）と同じ定義で、
/// 未完了の blocker の参照と、止めている未完了タスクの件数を数える。
async fn block_relations<C: ConnectionTrait>(
    db: &C,
    task_ids: &[Uuid],
    public: bool,
) -> Result<(HashMap<Uuid, Vec<TaskBlockerRef>>, HashMap<Uuid, u64>), AppError> {
    let visibility = if public {
        " AND o.members_only = false"
    } else {
        ""
    };
    let blocker_sql = format!(
        "SELECT r.blocked_task_id, o.id, o.seq_id
         FROM task_relations r
         JOIN tasks t ON t.id = r.blocked_task_id
         JOIN project_statuses ts ON ts.id = t.status_id
         JOIN tasks o ON o.id = r.blocker_task_id
         JOIN project_statuses os ON os.id = o.status_id
         WHERE r.blocked_task_id = ANY($1) AND ts.category <> 'done'
           AND t.is_archived = false AND t.deleted_at IS NULL
           AND o.project_id = t.project_id AND o.deleted_at IS NULL
           AND o.is_archived = false AND os.category <> 'done'{visibility}
         ORDER BY r.blocked_task_id ASC, o.seq_id ASC, o.id ASC"
    );
    let blocker_rows = BlockerRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        blocker_sql,
        [task_ids.to_vec().into()],
    ))
    .all(db);
    let count_sql = format!(
        "SELECT r.blocker_task_id, COUNT(*) AS total
         FROM task_relations r
         JOIN tasks t ON t.id = r.blocker_task_id
         JOIN project_statuses ts ON ts.id = t.status_id
         JOIN tasks o ON o.id = r.blocked_task_id
         JOIN project_statuses os ON os.id = o.status_id
         WHERE r.blocker_task_id = ANY($1) AND ts.category <> 'done'
           AND t.is_archived = false AND t.deleted_at IS NULL
           AND o.project_id = t.project_id AND o.deleted_at IS NULL
           AND o.is_archived = false AND os.category <> 'done'{visibility}
         GROUP BY r.blocker_task_id"
    );
    let count_rows = BlockingCountRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        count_sql,
        [task_ids.to_vec().into()],
    ))
    .all(db);
    let (blocker_rows, count_rows) = tokio::try_join!(blocker_rows, count_rows)?;
    let mut blockers: HashMap<Uuid, Vec<TaskBlockerRef>> = HashMap::new();
    for row in blocker_rows {
        blockers
            .entry(row.blocked_task_id)
            .or_default()
            .push(TaskBlockerRef {
                id: row.id,
                seq_id: row.seq_id,
            });
    }

    let counts = count_rows
        .into_iter()
        .map(|row| (row.blocker_task_id, row.total.max(0) as u64))
        .collect();
    Ok((blockers, counts))
}

pub async fn build_task_response<C: DbConn>(
    db: &C,
    task: tasks::Model,
) -> Result<TaskResponse, AppError> {
    let db = db.conn();
    let mut responses = build_task_responses(db, vec![task]).await?;
    responses
        .pop()
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("empty task response batch")))
}

pub async fn build_task_detail_response<C: DbConn>(
    db: &C,
    project_id: Uuid,
    task: tasks::Model,
    viewer_id: Uuid,
) -> Result<TaskDetailResponse, AppError> {
    let db = db.conn();
    let mut responses = build_task_detail_responses(db, project_id, vec![task], viewer_id).await?;
    responses
        .pop()
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("empty task detail batch")))
}

/// 読み取り権限つきでタスク詳細を組む。公開時は添付を `public_attachments` の
/// 有効なときだけ載せ、リアクションは本人反応なし、隠れた親・依存先を外す。
pub async fn build_task_detail_response_read<C: DbConn>(
    db: &C,
    project_id: Uuid,
    task: tasks::Model,
    read: &crate::access::ProjectRead,
) -> Result<TaskDetailResponse, AppError> {
    let db = db.conn();
    let task_id = task.id;
    let task_ids = [task_id];
    let description = task.description.clone();
    let description_refs = [description.as_deref()];
    let (mut custom_field_values, mentions, reactions, attachments, task_responses) = tokio::try_join!(
        crate::custom_fields::load_tasks_custom_field_values(db, project_id, &task_ids),
        crate::mentions::resolve_per_body(db, project_id, &description_refs),
        crate::reactions::summaries_for_tasks(db, &task_ids, read.user_id()),
        async {
            if read.can_read_attachments() {
                crate::task_attachments::list_for_tasks(db, &task_ids).await
            } else {
                Ok(HashMap::new())
            }
        },
        build_task_responses_read(db, vec![task], read),
    )?;
    let task = task_responses
        .into_iter()
        .next()
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("empty task detail response")))?;
    let mut mentions = mentions.into_iter().next().unwrap_or_default();
    let _ = &mut mentions;
    Ok(TaskDetailResponse {
        custom_field_values: custom_field_values.remove(&task_id).unwrap_or_default(),
        reactions: reactions.into_values().next().unwrap_or_default(),
        attachments: attachments.into_values().next().unwrap_or_default(),
        mentions,
        can_manage_visibility: None,
        task,
    })
}

/// 複数タスクの詳細を、タスクの数によらない回数の問い合わせでまとめて組む（入力と同じ並び）。
pub async fn build_task_detail_responses<C: DbConn>(
    db: &C,
    project_id: Uuid,
    tasks: Vec<tasks::Model>,
    viewer_id: Uuid,
) -> Result<Vec<TaskDetailResponse>, AppError> {
    let db = db.conn();
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    let task_ids: Vec<Uuid> = tasks.iter().map(|task| task.id).collect();
    let descriptions: Vec<Option<String>> =
        tasks.iter().map(|task| task.description.clone()).collect();
    let description_refs: Vec<Option<&str>> = descriptions.iter().map(Option::as_deref).collect();
    // 互いに独立なので並べて引く
    let (mut custom_field_values, mentions, mut reactions, mut attachments, task_responses) = tokio::try_join!(
        crate::custom_fields::load_tasks_custom_field_values(db, project_id, &task_ids),
        // 説明文の印（`<@利用者ID>`）から id → 表示情報を引く（コメントの `mentions` と同じ形）
        crate::mentions::resolve_per_body(db, project_id, &description_refs),
        crate::reactions::summaries_for_tasks(db, &task_ids, Some(viewer_id)),
        crate::task_attachments::list_for_tasks(db, &task_ids),
        build_task_responses(db, tasks),
    )?;
    Ok(task_responses
        .into_iter()
        .zip(mentions)
        .map(|(task, mentions)| TaskDetailResponse {
            custom_field_values: custom_field_values.remove(&task.id).unwrap_or_default(),
            reactions: reactions.remove(&task.id).unwrap_or_default(),
            attachments: attachments.remove(&task.id).unwrap_or_default(),
            mentions,
            can_manage_visibility: None,
            task,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(id: u128, name: &str) -> LabelResponse {
        LabelResponse {
            id: Uuid::from_u128(id),
            name: name.into(),
            description: String::new(),
            color: "#000000".into(),
            icon_url: None,
            project_id: None,
            icon_emoji: None,
        }
    }

    #[test]
    fn task_labels_are_sorted_by_name_then_id() {
        let mut labels = vec![label(3, "beta"), label(2, "alpha"), label(1, "alpha")];

        sort_task_labels(&mut labels);

        assert_eq!(
            labels
                .iter()
                .map(|label| (label.name.as_str(), label.id))
                .collect::<Vec<_>>(),
            vec![
                ("alpha", Uuid::from_u128(1)),
                ("alpha", Uuid::from_u128(2)),
                ("beta", Uuid::from_u128(3)),
            ]
        );
    }
}
