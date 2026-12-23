//! Webhook の配信行の登録。`events` の dispatch だけが呼ぶ。

use sea_orm::entity::prelude::Json;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    prelude::Uuid,
};

use crate::error::AppError;
use entity::{projects, users, webhook_deliveries, webhooks};

/// イベントを購読している Webhook ごとに配信を 1 行積む（規則は [`emit_many`] と同じ）。
pub(super) async fn emit<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    actor_id: Uuid,
    event: &str,
    fields: Json,
) -> Result<(), AppError> {
    emit_many(db, project_id, actor_id, &[(event, fields)]).await
}

/// 1 つの出来事の候補（イベント名と固有の中身）から、Webhook ごとに購読しているものを
/// 最大 1 つ選んで配信を 1 行積む。
///
/// 購読は 1 回だけ読む。候補ごとに読み直すと、その間に購読が切り替わった Webhook へ
/// 二重に積むか、どちらも積まずに終わる。
///
/// **呼び出し側のトランザクション内で呼ぶ**（outbox）。イベントが巻き戻ったのに
/// 配信だけ残る・その逆を起こさない。固有の中身には、共通の
/// `event` / `timestamp` / `project_id` / `project` / `actor` をここで足す。
/// キーが重なったときは共通の値を優先し、固有の値で上書きしない。
pub(super) async fn emit_many<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    actor_id: Uuid,
    candidates: &[(&str, Json)],
) -> Result<(), AppError> {
    let hooks: Vec<(webhooks::Model, &(&str, Json))> = webhooks::Entity::find()
        .filter(webhooks::Column::ProjectId.eq(project_id))
        .filter(webhooks::Column::IsActive.eq(true))
        .all(db)
        .await?
        .into_iter()
        .filter_map(|hook| {
            let candidate = candidates
                .iter()
                .find(|(event, _)| hook.events.iter().any(|e| e == event))?;
            Some((hook, candidate))
        })
        .collect();
    if hooks.is_empty() {
        return Ok(());
    }

    let project = projects::Entity::find_by_id(project_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("webhook project {project_id} not found"))?;
    let actor = users::Entity::find_by_id(actor_id)
        .one(db)
        .await?
        .ok_or_else(|| anyhow::anyhow!("webhook actor {actor_id} not found"))?;

    let now = chrono::Utc::now();
    for (hook, (event, fields)) in hooks {
        let mut payload = serde_json::json!({
            "event": event,
            "timestamp": now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "project_id": project_id,
            "project": { "id": project.id, "key": project.key, "name": project.name },
            "actor": { "id": actor.id, "username": actor.username },
        });
        if let (Some(out), Json::Object(extra)) = (payload.as_object_mut(), fields) {
            for (key, value) in extra {
                out.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        webhook_deliveries::ActiveModel {
            id: Set(Uuid::new_v4()),
            webhook_id: Set(hook.id),
            event: Set(event.to_string()),
            payload: Set(payload),
            status_code: Set(None),
            attempt: Set(0),
            next_attempt_at: Set(Some(now.into())),
            last_error: Set(None),
            delivered_at: Set(None),
            created_at: Set(now.into()),
            actor_id: Set(Some(actor_id)),
        }
        .insert(db)
        .await?;
    }
    Ok(())
}
