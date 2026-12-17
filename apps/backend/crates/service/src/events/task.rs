//! タスクの出来事と、その副作用の振り分け（docs/dev/design/domain-events.md）。

use payload::task_activities::ActivityEvent;
use sea_orm::{ConnectionTrait, prelude::Uuid};

use crate::error::AppError;
use crate::notifications::notify_status_changed;
use crate::task_activities::record_activity;

/// タスクに起きた出来事。変更した側はこれを作って `dispatch` に渡すだけで、
/// どの副作用を出すかは `dispatch` が決める。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEvent {
    StatusChanged { from: String, to: String },
}

impl TaskEvent {
    /// `task_activities` に書く種別と payload。形は docs/dev/features/tasks/4.collaboration.md の表
    fn activity(&self) -> ActivityEvent {
        match self {
            Self::StatusChanged { from, to } => ActivityEvent::StatusChanged {
                from: from.clone(),
                to: to.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TaskEventContext {
    pub project_id: Uuid,
    pub task_id: Uuid,
    /// 操作者。PR のマージなど操作者のいない変更は None
    pub actor_id: Option<Uuid>,
    /// false なら通知を出さない（一括更新）
    pub notify: bool,
}

/// 呼び出し側のトランザクション内で呼ぶ。DB への書き込みだけを行う
/// （ジョブの登録や外部への通信は、コミット後に呼び出し側が行う）。
pub async fn dispatch<C: ConnectionTrait>(
    txn: &C,
    ctx: &TaskEventContext,
    event: TaskEvent,
) -> Result<(), AppError> {
    let (event_type, payload) = event.activity().into_row();
    // ワイルドカードの腕を書かない。variant を足したら副作用を全部決めないとコンパイルできない
    match event {
        TaskEvent::StatusChanged { from, to } => {
            record_activity(txn, ctx.task_id, ctx.actor_id, &event_type, payload).await?;
            if ctx.notify {
                notify_status_changed(txn, ctx.project_id, ctx.task_id, ctx.actor_id, &from, &to)
                    .await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 画面と既存の行がこの形を読む
    #[test]
    fn status_changed_activity_shape_is_fixed() {
        let event = TaskEvent::StatusChanged {
            from: "Backlog".into(),
            to: "Done".into(),
        };
        assert_eq!(
            event.activity().into_row(),
            (
                "status_changed".to_string(),
                serde_json::json!({ "from": "Backlog", "to": "Done" })
            )
        );
    }
}
