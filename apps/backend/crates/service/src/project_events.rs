//! プロジェクトのイベント（Redis pub/sub）。規則は docs/dev/design/project-events.md。

use std::future::ready;

use common::cache::redis::RedisConnection;
use futures::{Stream, StreamExt};
use uuid::Uuid;

/// 「タスクが変わった」の合図。内容は載せず、受け手が権限のある API で取り直す。
/// `mutation_id` は変更を起こした要求が `X-Task-Mutation-Id` で名乗った UUID（任意）。
/// 自分のタブの変更かを受け手が見分け、取り直しを重ねないために使う（TASK-651）。
fn tasks_changed(mutation_id: Option<Uuid>) -> String {
    match mutation_id {
        Some(id) => format!(r#"{{"kind":"tasks_changed","mutation_id":"{id}"}}"#),
        None => r#"{"kind":"tasks_changed"}"#.to_string(),
    }
}

fn channel(project_id: Uuid) -> String {
    format!("project-events:{project_id}")
}

pub async fn publish_tasks_changed(
    redis: &RedisConnection,
    project_id: Uuid,
    mutation_id: Option<Uuid>,
) -> anyhow::Result<()> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: i64 = redis::cmd("PUBLISH")
        .arg(channel(project_id))
        .arg(tasks_changed(mutation_id))
        .query_async(&mut conn)
        .await?;
    Ok(())
}

/// 購読を済ませてから返す。返った後の発行は取りこぼさない。
/// Redis との接続が切れるとストリームは終わる（再購読はしない）。
pub async fn subscribe(
    redis: &RedisConnection,
    project_id: Uuid,
) -> anyhow::Result<impl Stream<Item = String> + Send + use<>> {
    let mut pubsub = redis.conn.factory().get_async_pubsub().await?;
    pubsub.subscribe(channel(project_id)).await?;
    Ok(pubsub
        .into_on_message()
        .filter_map(|msg| ready(msg.get_payload::<String>().ok())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_carries_the_mutation_id_only_when_given() {
        assert_eq!(tasks_changed(None), r#"{"kind":"tasks_changed"}"#);
        let id = Uuid::from_u128(1);
        let value: serde_json::Value = serde_json::from_str(&tasks_changed(Some(id))).unwrap();
        assert_eq!(value["kind"], "tasks_changed");
        assert_eq!(value["mutation_id"], id.to_string());
    }
}
