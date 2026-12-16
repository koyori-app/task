use sea_orm::entity::prelude::Json;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    Statement, prelude::Uuid,
};

use crate::error::AppError;
use entity::{labels, project_statuses, task_activities, task_labels, tasks};

pub async fn record_activity<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Option<Uuid>,
    event_type: &str,
    payload: Json,
) -> Result<(), AppError> {
    task_activities::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task_id),
        user_id: Set(user_id),
        event_type: Set(event_type.to_string()),
        payload: Set(payload),
        created_at: Set(chrono::Utc::now().into()),
        dedupe_key: Set(None),
    }
    .insert(db)
    .await?;
    Ok(())
}

/// 連携由来の出来事を、同じ `dedupe_key` につき 1 回だけ積む
/// （docs/dev/features/tasks/github-tasks/index.md の「アクティビティ」）。
///
/// 既存行を数えて判定しない。並行する 2 つの処理の事前確認はすれ違うが、UNIQUE はすれ違わない。
pub async fn record_activity_once<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Option<Uuid>,
    event_type: &str,
    payload: Json,
    dedupe_key: &str,
) -> Result<(), AppError> {
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        "INSERT INTO task_activities (id, task_id, user_id, event_type, payload, created_at, dedupe_key)
         VALUES ($1, $2, $3, $4, $5, now(), $6)
         ON CONFLICT (dedupe_key) DO NOTHING",
        [
            Uuid::new_v4().into(),
            task_id.into(),
            user_id.into(),
            event_type.into(),
            payload.into(),
            dedupe_key.into(),
        ],
    ))
    .await?;
    Ok(())
}

pub async fn status_name<C: ConnectionTrait>(db: &C, status_id: Uuid) -> Result<String, AppError> {
    project_statuses::Entity::find_by_id(status_id)
        .one(db)
        .await?
        .map(|s| s.name)
        .ok_or(AppError::NotFound)
}

/// タスクに現在付与されているラベルの (id, 名前) 一覧（名前・ID 順ソート済み）。
/// label_added / label_removed アクティビティの前後スナップショットに使う。
pub async fn task_label_entries<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
) -> Result<Vec<(Uuid, String)>, AppError> {
    let label_ids: Vec<Uuid> = task_labels::Entity::find()
        .filter(task_labels::Column::TaskId.eq(task_id))
        .all(db)
        .await?
        .into_iter()
        .map(|tl| tl.label_id)
        .collect();
    let mut entries: Vec<(Uuid, String)> = labels::Entity::find()
        .filter(labels::Column::Id.is_in(label_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|l| (l.id, l.name))
        .collect();
    entries.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    Ok(entries)
}

/// 前後スナップショットの差分から label_added / label_removed を 1 ラベルにつき
/// 1 件ずつ記録する（docs/dev/features/tasks/4.collaboration.md の event_type 定義に対応）。
/// 集合に変化が無ければ何も記録しない。
pub async fn record_label_diff<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Option<Uuid>,
    before: &[(Uuid, String)],
    after: &[(Uuid, String)],
) -> Result<(), AppError> {
    let before_ids: std::collections::HashSet<Uuid> = before.iter().map(|(id, _)| *id).collect();
    let after_ids: std::collections::HashSet<Uuid> = after.iter().map(|(id, _)| *id).collect();
    for (id, name) in after.iter().filter(|(id, _)| !before_ids.contains(id)) {
        record_activity(
            db,
            task_id,
            user_id,
            "label_added",
            serde_json::json!({ "label_id": id, "name": name }),
        )
        .await?;
    }
    for (id, name) in before.iter().filter(|(id, _)| !after_ids.contains(id)) {
        record_activity(
            db,
            task_id,
            user_id,
            "label_removed",
            serde_json::json!({ "label_id": id, "name": name }),
        )
        .await?;
    }
    Ok(())
}

pub fn priority_label(priority: tasks::TaskPriority) -> &'static str {
    match priority {
        tasks::TaskPriority::CriticalFire => "critical_fire",
        tasks::TaskPriority::Critical => "critical",
        tasks::TaskPriority::High => "high",
        tasks::TaskPriority::Medium => "medium",
        tasks::TaskPriority::Low => "low",
        tasks::TaskPriority::Trivial => "trivial",
    }
}

/// コメント本文のメンション（`<@利用者ID>` の印）から、通知してよい宛先を返す。
///
/// 拾うのは印だけで、`@username` の文字は拾わぬ（同名の二人や `bob@example.com` からの誤りを
/// 持ち込まぬ）。宛先は、そのプロジェクトに入れる者（`project_accessible_user_ids`。オーナーと、
/// 共有プロジェクトではテナント `Admin` を含む）に限る。境の外の id・在らぬ id は宛先にせず、本文はそのまま保存される（描画側が灰色の札にする）。
pub async fn extract_mentions<C: ConnectionTrait>(
    db: &C,
    body: &str,
    project_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    let ids = payload::mentions::extract_ids(body);
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let resolved = crate::mentions::resolve(db, project_id, &ids).await?;
    Ok(ids
        .into_iter()
        .filter(|id| {
            resolved
                .get(id)
                .is_some_and(|u| u.status == payload::mentions::MentionStatus::Member)
        })
        .collect())
}
