use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, prelude::Uuid};

use crate::error::AppError;
use entity::{labels, project_statuses, task_labels, tasks};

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
