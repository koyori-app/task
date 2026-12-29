//! タスクの更新（単体・一括の 1 件）。

use crate::db_handle::DbConn;
use chrono::Utc;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, IsolationLevel, QueryFilter, QuerySelect, TransactionTrait, prelude::Uuid,
};
use std::collections::HashSet;

use common::error::AppError;
use entity::{
    labels, milestones, project_statuses, project_task_types, sprints, task_assignees, task_labels,
    tasks,
};
use payload::task_extensions::BulkUpdateFields;
use payload::tasks::UpdateTaskRequest;

use crate::access::require_assignable_locked;
use crate::custom_fields::{ensure_required_custom_fields, upsert_task_custom_field_values};
use crate::events::task::{TaskEvent, TaskEventContext, dispatch, dispatch_label_diff};
use crate::task_activities::{extract_mentions, priority_label, status_name, task_label_entries};
use crate::task_types;
use crate::user_guard::lock_user_refs;

async fn record_task_field_activities<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Uuid,
    project_id: Uuid,
    before: &tasks::Model,
    payload: &UpdateTaskRequest,
) -> Result<(), AppError> {
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(user_id),
        notify: true,
    };
    if let Some(new_status_id) = payload.status_id
        && new_status_id != before.status_id
    {
        let from = status_name(db, before.status_id).await?;
        let to = status_name(db, new_status_id).await?;
        dispatch(db, &ctx, TaskEvent::StatusChanged { from, to }).await?;
    }
    if let Some(new_rule) = payload.require_all_assignees_done
        && new_rule != before.require_all_assignees_done
    {
        let event = TaskEvent::CompletionRuleChanged {
            require_all_assignees_done: new_rule,
        };
        dispatch(db, &ctx, event).await?;
    }
    if let Some(new_priority) = payload.priority
        && new_priority != before.priority
    {
        let event = TaskEvent::PriorityChanged {
            from: priority_label(before.priority).to_string(),
            to: priority_label(new_priority).to_string(),
        };
        dispatch(db, &ctx, event).await?;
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
            dispatch(db, &ctx, TaskEvent::TaskTypeChanged { from, to }).await?;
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
            let event = TaskEvent::DeadlineChanged {
                field: "soft_deadline",
                from: before_soft,
                to: new_soft,
            };
            dispatch(db, &ctx, event).await?;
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
            let event = TaskEvent::DeadlineChanged {
                field: "hard_deadline",
                from: before_hard,
                to: new_hard,
            };
            dispatch(db, &ctx, event).await?;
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
            let event = TaskEvent::PlannedStartChanged {
                from: before.planned_start_on,
                to: new_start,
            };
            dispatch(db, &ctx, event).await?;
        }
    }
    if let Some(archived) = payload.is_archived
        && archived != before.is_archived
    {
        let event = if archived {
            TaskEvent::Archived
        } else {
            TaskEvent::Unarchived
        };
        dispatch(db, &ctx, event).await?;
    }
    Ok(())
}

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

/// タスクを 1 件更新する。戻り値の bool は「Issue への書き戻しの印を立てた」
/// （呼び出し側がコミット後にジョブを積む）。
///
/// 親を変える更新は循環の検査のために SERIALIZABLE で走り、重なった更新・削除・改名と直列化の失敗（40001）や
/// デッドロック（40P01）になりうる。そのときは全部巻き戻して最初からやり直す（書き込みは確定した 1 回分だけ残る）
pub async fn update_task(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    actor_id: Uuid,
    payload: &UpdateTaskRequest,
) -> Result<(tasks::Model, bool), AppError> {
    let db = db.conn();
    let once = || update_task_once(db, tenant_id, project_id, task_id, actor_id, payload);
    if payload.clear_parent_task_id || payload.parent_task_id.is_some() {
        crate::projects::retry_serializable("change parent task", task_id, once).await
    } else {
        once().await
    }
}

async fn update_task_once(
    db: &DatabaseConnection,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    actor_id: Uuid,
    payload: &UpdateTaskRequest,
) -> Result<(tasks::Model, bool), AppError> {
    let parent_changes = payload.clear_parent_task_id || payload.parent_task_id.is_some();
    let txn = if parent_changes {
        db.begin_with_config(Some(IsolationLevel::Serializable), None)
            .await?
    } else {
        db.begin().await?
    };
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(actor_id),
        notify: true,
    };

    // 担当に書かれた利用者と操作者の行は、タスク行より先に取る（強制削除の「利用者の行 → タスク行」と同じ向き）。
    // 操作者は活動の記録の外部キーの検査でも取るので、後に回すと自分の作ったタスクの更新が強制削除と互いを待つ
    let user_ids: Vec<Uuid> = payload
        .assignees
        .iter()
        .flatten()
        .map(|a| a.user_id)
        .chain([actor_id])
        .collect();
    let locked_users = lock_user_refs(&txn, &user_ids).await?;
    // 認証の後に停止・強制削除された操作者には書かせない（作成の `ensure_active_actor` と同じ判定）
    if locked_users
        .get(&actor_id)
        .is_none_or(|actor| actor.is_suspended)
    {
        return Err(AppError::Forbidden);
    }

    // 付ける種別・マイルストーンの行はタスク行より先に `FOR KEY SHARE` で取る（削除の「消す行 → タスク行」と
    // 同じ向き。service::task_types の方針）。親を変える SERIALIZABLE の更新では、待った後に 40001 になり、
    // やり直して消えていれば 404
    if !payload.clear_task_type_id
        && let Some(type_id) = payload.task_type_id
    {
        project_task_types::Entity::find_by_id(type_id)
            .filter(project_task_types::Column::ProjectId.eq(project_id))
            .lock(LockType::KeyShare)
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
    }
    if !payload.clear_milestone_id
        && let Some(milestone_id) = payload.milestone_id
    {
        milestones::Entity::find_by_id(milestone_id)
            .filter(milestones::Column::ProjectId.eq(project_id))
            .lock(LockType::KeyShare)
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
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

    // 移す先のステータス行はタスク行より先に取る（分類の変更と同じ向き）。今と同じ `status_id` でも取る
    let target_status = match payload.status_id {
        Some(v) => crate::statuses::lock_status(&txn, project_id, v).await?,
        None => None,
    };

    // 本体・ラベル・担当者のスナップショットを同じロックの下で取得する。
    let task = tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let task_snapshot = task.clone();
    let existing_soft = task.soft_deadline.map(|dt| dt.with_timezone(&Utc));
    let existing_hard = task.hard_deadline.map(|dt| dt.with_timezone(&Utc));
    if let Some(ref assignees) = payload.assignees
        && assignees.iter().any(|assignee| assignee.role.is_empty())
    {
        return Err(AppError::BadRequest);
    }

    let mut active: tasks::ActiveModel = task.into();
    // ステータスが変わるときの (変更前が完了, 変更後が完了)。担当者ごとの完了の判定に使う
    let mut status_move: Option<(bool, bool)> = None;
    // 進捗の判定に使う。今と同じステータスの再送も、指定ありとして区別する
    let mut progress_move: Option<(bool, bool)> = None;
    if let Some(ref v) = payload.title {
        active.title = Set(v.clone());
    }
    if payload.clear_description {
        active.description = Set(None);
    } else if let Some(ref v) = payload.description {
        active.description = Set(Some(v.clone()));
    }
    if let Some(v) = payload.status_id {
        let status = target_status.ok_or(AppError::NotFound)?;
        if v != task_snapshot.status_id {
            let was_done = project_statuses::Entity::find_by_id(task_snapshot.status_id)
                .one(&txn)
                .await?
                .is_some_and(|old| old.is_done());
            status_move = Some((was_done, status.is_done()));
        }
        progress_move = status_move.or(Some((status.is_done(), status.is_done())));
        if status.is_done() {
            ensure_required_custom_fields(
                &txn,
                project_id,
                task_id,
                payload.custom_field_values.as_deref(),
            )
            .await?;
        }
        active.completed_at = Set(crate::statuses::completed_at_in(
            &status,
            task_snapshot.completed_at,
        ));
        active.status_id = Set(v);
    }
    if let Some(v) = payload.require_all_assignees_done {
        active.require_all_assignees_done = Set(v);
    }
    if let Some(v) = payload.priority {
        active.priority = Set(v);
    }
    let auto_progress = progress_move == Some((false, true))
        && crate::task_progress::enabled(&txn, project_id).await?;
    crate::task_progress::apply(
        &mut active,
        progress_move,
        auto_progress,
        payload.progress_pct,
    );
    if payload.clear_milestone_id {
        active.milestone_id = Set(None);
    } else if let Some(v) = payload.milestone_id {
        // 確認とロックは、タスク行を取る前に済ませている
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
        // 残す行には触れない。全部消して入れ直すと、残すラベルの削除の連鎖削除と
        // 入れ直しの外部キーの検査が互いを待ってデッドロックする（TASK-807）。
        let before_ids: Vec<Uuid> = before_labels.iter().map(|(id, _)| *id).collect();
        let removed: Vec<Uuid> = before_ids
            .iter()
            .filter(|id| !unique.contains(id))
            .copied()
            .collect();
        if !removed.is_empty() {
            task_labels::Entity::delete_many()
                .filter(task_labels::Column::TaskId.eq(task_id))
                .filter(task_labels::Column::LabelId.is_in(removed))
                .exec(&txn)
                .await?;
        }
        for lid in unique.into_iter().filter(|id| !before_ids.contains(id)) {
            insert_task_label(&txn, task_id, lid).await?;
        }
        let after_labels = task_label_entries(&txn, task_id).await?;
        dispatch_label_diff(&txn, &ctx, &before_labels, &after_labels).await?;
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
            // 新しく足す人だけを、先頭で取った行で確かめる。残る担当者は確かめないので、プロジェクトに
            // 入れなくなった人が残っていても、ほかの人を足し外しできる
            let user = locked_users.get(&assignee.user_id);
            require_assignable_locked(&txn, tenant_id, project_id, user).await?;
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
            let event = TaskEvent::AssigneeAdded {
                user_id: assignee.user_id,
                role: Some(assignee.role.clone()),
            };
            dispatch(&txn, &ctx, event).await?;
        }
        for assignee in current {
            if !seen.contains(&assignee.user_id) {
                task_assignees::Entity::delete_by_id(assignee.id)
                    .exec(&txn)
                    .await?;
                let event = TaskEvent::AssigneeRemoved {
                    user_id: assignee.user_id,
                };
                dispatch(&txn, &ctx, event).await?;
            }
        }
    }

    // 担当者ごとの完了。担当者の置き換えと同じ要求で完了へ移す場合に、置き換え後の担当者で判定する
    if status_move == Some((false, true)) {
        crate::task_completion::ensure_can_enter_done(&txn, &updated).await?;
    }
    if status_move == Some((true, false))
        || (task_snapshot.require_all_assignees_done && !updated.require_all_assignees_done)
    {
        crate::task_completion::reset_assignee_completions(&txn, task_id).await?;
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
        let event = TaskEvent::DescriptionMentioned { mentioned: &added };
        dispatch(&txn, &ctx, event).await?;
    }

    record_task_field_activities(&txn, task_id, actor_id, project_id, &task_snapshot, payload)
        .await?;
    crate::task_description_revisions::record(
        &txn,
        task_id,
        task_snapshot.description.as_deref(),
        task_snapshot.updated_at,
        updated.description.as_deref(),
        Some(actor_id),
    )
    .await?;
    if let Some(ref values) = payload.custom_field_values {
        upsert_task_custom_field_values(&txn, project_id, task_id, values).await?;
    }
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(actor_id),
        notify: true,
    };
    let linked = dispatch(&txn, &ctx, TaskEvent::Updated).await?.pending_push;
    txn.commit().await?;
    Ok((updated, linked))
}

/// タスクにラベルを付ける。存在を確かめた後、挿入までにラベルが削除されて外部キーが弾いたら、
/// 確かめた時点で無かったときと同じ 400 にする（TASK-808）
pub(crate) async fn insert_task_label<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    label_id: Uuid,
) -> Result<(), AppError> {
    task_labels::ActiveModel {
        task_id: Set(task_id),
        label_id: Set(label_id),
    }
    .insert(db)
    .await
    .map_err(|err| {
        if common::db::is_postgres_foreign_key_violation(&err, "task_labels_label_id_fkey") {
            AppError::BadRequest
        } else {
            err.into()
        }
    })?;
    Ok(())
}

/// 一括更新の 1 件ぶん（1 件 1 トランザクション）。戻り値の bool は `update_task` と同じ。
pub async fn bulk_update_one(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
    update: &BulkUpdateFields,
) -> Result<bool, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(user_id),
        // 一括更新は通知しない（docs/dev/features/tasks/7.extensions.md）
        notify: false,
    };
    // 担当に足す利用者と操作者の行は、タスク行より先に取る（強制削除の「利用者の行 → タスク行」と同じ向き）
    let mut locked_users = lock_user_refs(
        &txn,
        &[update.assignee_id, Some(user_id)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>(),
    )
    .await?;
    if locked_users
        .get(&user_id)
        .is_none_or(|actor| actor.is_suspended)
    {
        return Err(AppError::Forbidden);
    }
    let assignee = update.assignee_id.and_then(|id| locked_users.remove(&id));
    // スプリント行はタスク行より先に取る（スプリントの完了・割り当てと同じ向き）。外部キーの検査と同じ強さで、
    // 完了済みのスプリントへの割り当ても今と同じく通す
    if !update.clear_sprint_id
        && let Some(sprint_id) = update.sprint_id
    {
        sprints::Entity::find_by_id(sprint_id)
            .filter(sprints::Column::ProjectId.eq(project_id))
            .lock(LockType::KeyShare)
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
    }
    // 移す先のステータス行はタスク行より先に取る。変わるかを見る前に取り、無いときの 404 は変わるときだけ返す
    let target_status = match update.status_id {
        Some(v) => crate::statuses::lock_status(&txn, project_id, v).await?,
        None => None,
    };
    // 担当者ごとの完了の判定がずれないよう、タスク行をロックしてから読む
    let task = crate::task_completion::lock_task(&txn, project_id, task_id).await?;
    let snapshot = task.clone();
    let mut active: tasks::ActiveModel = task.into();
    // ステータスが変わるときの (変更前が完了, 変更後が完了)。担当者ごとの完了の判定に使う
    let mut status_move: Option<(bool, bool)> = None;

    if let Some(status_id) = update.status_id {
        // ステータスが変わらない場合は completed_at もアクティビティも更新しない
        if status_id != snapshot.status_id {
            let status = target_status.ok_or(AppError::NotFound)?;
            let was_done = project_statuses::Entity::find_by_id(snapshot.status_id)
                .one(&txn)
                .await?
                .is_some_and(|old| old.is_done());
            status_move = Some((was_done, status.is_done()));
            active.status_id = Set(status_id);
            active.completed_at = Set(crate::statuses::completed_at_in(
                &status,
                snapshot.completed_at,
            ));
            let from = status_name(&txn, snapshot.status_id).await?;
            let to = status_name(&txn, status_id).await?;
            dispatch(&txn, &ctx, TaskEvent::StatusChanged { from, to }).await?;
        }
    }
    let auto_progress = status_move == Some((false, true))
        && crate::task_progress::enabled(&txn, project_id).await?;
    crate::task_progress::apply(&mut active, status_move, auto_progress, None);

    if update.clear_sprint_id {
        active.sprint_id = Set(None);
    } else if let Some(sprint_id) = update.sprint_id {
        active.sprint_id = Set(Some(sprint_id));
    }

    active.updated_at = Set(chrono::Utc::now().into());
    let updated = active.update(&txn).await?;

    if let Some(assignee_id) = update.assignee_id {
        let exists = task_assignees::Entity::find()
            .filter(task_assignees::Column::TaskId.eq(task_id))
            .filter(task_assignees::Column::UserId.eq(assignee_id))
            .one(&txn)
            .await?
            .is_some();
        require_assignable_locked(&txn, tenant_id, project_id, assignee.as_ref()).await?;
        if !exists {
            task_assignees::ActiveModel {
                id: Set(Uuid::new_v4()),
                task_id: Set(task_id),
                user_id: Set(assignee_id),
                role: Set("assignee".into()),
                assigned_at: Set(chrono::Utc::now().into()),
                completed_at: Set(None),
            }
            .insert(&txn)
            .await?;
            let event = TaskEvent::AssigneeAdded {
                user_id: assignee_id,
                role: None,
            };
            dispatch(&txn, &ctx, event).await?;
        }
    }

    // 担当者ごとの完了。同じ要求で足した担当者も含めて判定する
    match status_move {
        Some((false, true)) => {
            crate::task_completion::ensure_can_enter_done(&txn, &updated).await?;
        }
        Some((true, false)) => {
            crate::task_completion::reset_assignee_completions(&txn, task_id).await?;
        }
        _ => {}
    }

    // ラベル変更の前後スナップショット。実際に集合が変わったときだけ記録する。
    // ラベルを変える入力が増えたら、この判定式に足すこと。
    // ここを忘れると記録だけが静かに欠ける
    let labels_will_change = update.add_label_ids.is_some() || update.remove_label_ids.is_some();
    let before_labels = if labels_will_change {
        Some(task_label_entries(&txn, task_id).await?)
    } else {
        None
    };

    if let Some(ref label_ids) = update.add_label_ids {
        let mut unique = label_ids.clone();
        unique.sort();
        unique.dedup();
        if !unique.is_empty() {
            let in_project = labels::Entity::find()
                .filter(labels::Column::Id.is_in(unique.clone()))
                .filter(labels::Column::ProjectId.eq(project_id))
                .all(&txn)
                .await?;
            if in_project.len() != unique.len() {
                return Err(AppError::BadRequest);
            }
            for lid in unique {
                let exists = task_labels::Entity::find()
                    .filter(task_labels::Column::TaskId.eq(task_id))
                    .filter(task_labels::Column::LabelId.eq(lid))
                    .one(&txn)
                    .await?
                    .is_some();
                if !exists {
                    insert_task_label(&txn, task_id, lid).await?;
                }
            }
        }
    }

    if let Some(ref label_ids) = update.remove_label_ids {
        let mut unique = label_ids.clone();
        unique.sort();
        unique.dedup();
        if !unique.is_empty() {
            task_labels::Entity::delete_many()
                .filter(task_labels::Column::TaskId.eq(task_id))
                .filter(task_labels::Column::LabelId.is_in(unique))
                .exec(&txn)
                .await?;
        }
    }

    if let Some(before_labels) = before_labels {
        let after_labels = task_label_entries(&txn, task_id).await?;
        dispatch_label_diff(&txn, &ctx, &before_labels, &after_labels).await?;
    }

    let linked = dispatch(&txn, &ctx, TaskEvent::Updated).await?.pending_push;
    txn.commit().await?;
    Ok(linked)
}
