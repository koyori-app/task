use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use common::notifications::KNOWN_EVENT_TYPES;

fn validate_known_event_types(events: &Vec<String>) -> Result<(), validator::ValidationError> {
    for e in events {
        if !KNOWN_EVENT_TYPES.contains(&e.as_str()) {
            return Err(validator::ValidationError::new("unknown_event_type"));
        }
    }
    Ok(())
}

#[derive(Serialize, ToSchema)]
pub struct WatcherUser {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize, ToSchema)]
pub struct WatcherListResponse {
    pub watchers: Vec<WatcherUser>,
}

// 通知の応答 DTO は CLI（`task notifications`）が読むので `Deserialize` を付ける。
// 設定更新は CLI が送るので `Serialize` も要る（AGENTS.md の DTO 規則）。
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct NotificationTaskSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub seq_id: i32,
    pub title: String,
}

/// 通知が属するプロジェクトの要約。API パスと画面 URL の組み立てに使う。
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct NotificationProjectSummary {
    #[schema(value_type = String, format = "uuid")]
    pub tenant_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub key: String,
}

/// 通知の種別と、種別ごとの `payload`。
///
/// `oneOf` は今書いている種別の形を表す。古い行は欄が欠けることや余分な欄を持つことがあり、
/// 一覧に無い種別も保存されたまま返る。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(
    tag = "notification_type",
    content = "payload",
    rename_all = "snake_case"
)]
pub enum NotificationEvent {
    Assigned {
        assigned_by: String,
        role: String,
    },
    Mentioned(MentionNotification),
    CommentAdded {
        #[schema(value_type = String, format = "uuid")]
        comment_id: Uuid,
        author: String,
    },
    StatusChanged {
        from: String,
        to: String,
        changed_by: String,
    },
    DeadlineSoon(DeadlineSoonNotification),
    PrMerged {
        number: i32,
        title: String,
        html_url: String,
        repo_owner: String,
        repo_name: String,
    },
    ReviewRoundCreated(ReviewRoundNotification),
    ReviewFindingChanged(ReviewFindingNotification),
}

impl NotificationEvent {
    /// 種別の名前。通知設定（`in_app_events` / `email_events`）と照らす値で、JSON のタグと同じ
    pub fn notification_type(&self) -> &'static str {
        use common::notifications as n;
        match self {
            Self::Assigned { .. } => n::TYPE_ASSIGNED,
            Self::Mentioned(_) => n::TYPE_MENTIONED,
            Self::CommentAdded { .. } => n::TYPE_COMMENT_ADDED,
            Self::StatusChanged { .. } => n::TYPE_STATUS_CHANGED,
            Self::DeadlineSoon(_) => n::TYPE_DEADLINE_SOON,
            Self::PrMerged { .. } => n::TYPE_PR_MERGED,
            Self::ReviewRoundCreated(_) => n::TYPE_REVIEW_ROUND_CREATED,
            Self::ReviewFindingChanged(_) => n::TYPE_REVIEW_FINDING_CHANGED,
        }
    }

    /// `notifications` の `notification_type` と `payload` の列に書く値。
    pub fn into_row(self) -> (String, serde_json::Value) {
        let mut row = serde_json::to_value(self).expect("NotificationEvent は JSON にできる");
        let serde_json::Value::String(notification_type) = row["notification_type"].take() else {
            unreachable!("種別のタグは文字列");
        };
        (notification_type, row["payload"].take())
    }
}

/// メンション。コメントなら `comment_id`、タスクの説明文なら `source` が付く
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MentionNotification {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub comment_id: Option<Uuid>,
    /// 説明文のメンションでは `task_description`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub author: String,
}

/// 期限が近いこと
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DeadlineSoonNotification {
    #[schema(value_type = String, format = "uuid")]
    pub task_id: Uuid,
    pub seq_key: String,
    pub title: String,
    /// `soft` / `hard`
    pub kind: String,
    /// RFC 3339 の時刻。送信済みの照合に文字列のまま使うので、時刻の型にしない
    pub deadline: String,
}

/// レビューのラウンドの起票。Webhook（`review.round_created`）の payload と同じ
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviewRoundNotification {
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub review_id: Uuid,
    pub repo: String,
    pub pr_number: i32,
    pub round: i32,
    pub head_sha: String,
    pub reviewer: String,
    pub counts: ReviewFindingCounts,
    pub summary_excerpt: String,
    /// 引き継いだ人。引き継ぎの写しにだけ付く
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried_by: Option<String>,
    /// 引き継ぎ元。引き継ぎの写しにだけ付き、元のラウンドが消えていれば `null`
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::nullable::deserialize_some"
    )]
    #[schema(value_type = Option<CarriedFrom>, nullable)]
    pub carried_from: Option<Option<CarriedFrom>>,
}

/// 重要度ごとの指摘の件数
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviewFindingCounts {
    pub high: usize,
    pub medium: usize,
    pub low: usize,
    pub nit: usize,
}

/// 引き継ぎ元のラウンド
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CarriedFrom {
    #[schema(value_type = String, format = "uuid")]
    pub review_id: Uuid,
    pub pr_number: i32,
    pub round: i32,
}

/// 指摘の状態の遷移。通知の `actor` はユーザー名の文字列で、Webhook（`review.finding_changed`）では `id` と `username` を持つオブジェクトになる
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ReviewFindingNotification {
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub review_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub finding_id: Uuid,
    pub repo: String,
    pub pr_number: i32,
    pub round: i32,
    pub title: String,
    pub severity: String,
    pub from: String,
    pub to: String,
    pub actor: String,
    /// 無くても `null` で書く
    #[schema(required, nullable)]
    pub note: Option<String>,
    /// 繰り延べ先のタスク。`deferred` への遷移で、タスクがあるときだけ付く
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub deferred_task_id: Option<Uuid>,
}

/// 保存された通知の種別と `payload`。`NotificationEvent` に合わない行も落とさず、欄も変えずに返す。
/// CLI が読むので `Deserialize` も付ける。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawNotification {
    pub notification_type: String,
    pub payload: serde_json::Value,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct NotificationItem {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// 保存された `notification_type` と `payload`。型はスキーマにだけ付け、値は読み直さずに返す
    #[serde(flatten)]
    #[schema(value_type = NotificationEvent)]
    pub event: RawNotification,
    /// 通知が属するプロジェクト。タスクに紐づかない通知（レビュー等）でも入る
    #[schema(nullable, value_type = Option<String>, format = "uuid")]
    pub project_id: Option<Uuid>,
    /// `project_id` から引いた要約。引けなければ `null`
    #[schema(nullable)]
    pub project: Option<NotificationProjectSummary>,
    #[schema(nullable)]
    pub task: Option<NotificationTaskSummary>,
    /// この行を指すカーソル。catch-up では受け取った最新の行のこの値を控え、
    /// 次回 `after` に渡す（`next_cursor` は取り切ると `null` になるので控えに使えない）
    pub cursor: String,
    #[schema(nullable, value_type = Option<String>, format = "date-time")]
    pub read_at: Option<chrono::DateTime<chrono::Utc>>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct NotificationListResponse {
    /// 未読の総数。`unread` / `kind` / `cursor` / `after` の指定に関係なく、見える通知全体で数える
    pub unread_count: u64,
    /// 続きを引く鍵。`null` なら取り切っている。
    ///
    /// - `cursor` 指定時・無指定時: ページ内の最も古い行。次の `cursor` に渡す
    /// - `after` 指定時: ページ内の最も新しい行。次の `after` に渡す
    #[schema(required, nullable)]
    pub next_cursor: Option<String>,
    pub notifications: Vec<NotificationItem>,
}

/// 種別の分類。既知のレビュー通知種別に含まれるかで分ける。
#[derive(Serialize, Deserialize, ToSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NotificationKind {
    Task,
    Review,
}

/// 通知一覧のクエリ。
///
/// 並びは `created_at DESC, id DESC` のみ（未読優先はしない。既読化で順位が変わると
/// カーソルが成り立たない）。ただし `after` 指定時だけは古い順（`created_at ASC, id ASC`）で
/// 返す。新しい側から `limit` 件を切ると、`after` との間の行を引く手段が無くなるため。
#[derive(Serialize, Deserialize, ToSchema, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListNotificationsQuery {
    /// 未読のみ
    pub unread: Option<bool>,
    /// `task` / `review`
    #[param(inline)]
    pub kind: Option<NotificationKind>,
    /// 既定 50、上限 100
    pub limit: Option<u64>,
    /// このカーソルより古い行（通常のページ送り）。前のページの `next_cursor` を渡す
    pub cursor: Option<String>,
    /// このカーソルより新しい行（catch-up）。最後に受け取った行の `cursor`、
    /// または前の `after` 呼び出しの `next_cursor` を渡す。`cursor` と同時指定は 400
    pub after: Option<String>,
}

/// 一覧の既定件数と上限。
pub const DEFAULT_NOTIFICATIONS_LIMIT: u64 = 50;
pub const MAX_NOTIFICATIONS_LIMIT: u64 = 100;

const fn default_discord_mention() -> bool {
    common::notifications::DEFAULT_DISCORD_MENTION
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct NotificationSettingsResponse {
    pub email_events: Vec<String>,
    pub in_app_events: Vec<String>,
    /// レビューの Discord Webhook（`format=discord`）で、連携済みの Discord アカウントへメンションを含めるか
    #[serde(default = "default_discord_mention")]
    #[schema(required = true)]
    pub discord_mention: bool,
}

#[derive(Validate, Serialize, Deserialize, ToSchema)]
pub struct UpdateNotificationSettingsRequest {
    #[validate(custom(function = "validate_known_event_types"))]
    pub email_events: Vec<String>,
    #[validate(custom(function = "validate_known_event_types"))]
    pub in_app_events: Vec<String>,
    /// レビューの Discord Webhook でメンションを含めるか。省略時は現在値（未設定なら既定の `true`）を保つ
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discord_mention: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const ID: &str = "0197a5b0-0000-7000-8000-000000000001";

    fn round(
        carried_by: Option<&str>,
        carried_from: Option<Option<CarriedFrom>>,
    ) -> ReviewRoundNotification {
        let id = Uuid::parse_str(ID).unwrap();
        ReviewRoundNotification {
            project_id: id,
            review_id: id,
            repo: "acme/app".into(),
            pr_number: 12,
            round: 2,
            head_sha: "abc".into(),
            reviewer: "rin".into(),
            counts: ReviewFindingCounts {
                high: 1,
                medium: 2,
                low: 3,
                nit: 4,
            },
            summary_excerpt: "総評".into(),
            carried_by: carried_by.map(Into::into),
            carried_from,
        }
    }

    fn round_json() -> Value {
        json!({
            "project_id": ID, "review_id": ID, "repo": "acme/app", "pr_number": 12, "round": 2,
            "head_sha": "abc", "reviewer": "rin",
            "counts": { "high": 1, "medium": 2, "low": 3, "nit": 4 },
            "summary_excerpt": "総評",
        })
    }

    fn finding(note: Option<&str>, deferred_task_id: Option<Uuid>) -> ReviewFindingNotification {
        let id = Uuid::parse_str(ID).unwrap();
        ReviewFindingNotification {
            project_id: id,
            review_id: id,
            finding_id: id,
            repo: "acme/app".into(),
            pr_number: 12,
            round: 2,
            title: "指摘".into(),
            severity: "high".into(),
            from: "open".into(),
            to: "deferred".into(),
            actor: "rin".into(),
            note: note.map(Into::into),
            deferred_task_id,
        }
    }

    fn finding_json(note: Value) -> Value {
        json!({
            "project_id": ID, "review_id": ID, "finding_id": ID, "repo": "acme/app",
            "pr_number": 12, "round": 2, "title": "指摘", "severity": "high",
            "from": "open", "to": "deferred", "actor": "rin", "note": note,
        })
    }

    fn with(mut base: Value, key: &str, value: Value) -> Value {
        base[key] = value;
        base
    }

    /// 期待値は、型を付ける前の `json!` が書いていた形。既存の行と画面とメールがこの形を読む。
    fn cases() -> Vec<(NotificationEvent, &'static str, Value)> {
        use NotificationEvent::*;
        let id = Uuid::parse_str(ID).unwrap();
        vec![
            (
                Assigned {
                    assigned_by: "rin".into(),
                    role: "assignee".into(),
                },
                "assigned",
                json!({ "assigned_by": "rin", "role": "assignee" }),
            ),
            (
                Mentioned(MentionNotification {
                    comment_id: Some(id),
                    source: None,
                    author: "rin".into(),
                }),
                "mentioned",
                json!({ "comment_id": ID, "author": "rin" }),
            ),
            (
                Mentioned(MentionNotification {
                    comment_id: None,
                    source: Some("task_description".into()),
                    author: "rin".into(),
                }),
                "mentioned",
                json!({ "source": "task_description", "author": "rin" }),
            ),
            (
                CommentAdded {
                    comment_id: id,
                    author: "rin".into(),
                },
                "comment_added",
                json!({ "comment_id": ID, "author": "rin" }),
            ),
            (
                StatusChanged {
                    from: "Todo".into(),
                    to: "Done".into(),
                    changed_by: "rin".into(),
                },
                "status_changed",
                json!({ "from": "Todo", "to": "Done", "changed_by": "rin" }),
            ),
            (
                DeadlineSoon(DeadlineSoonNotification {
                    task_id: id,
                    seq_key: "TASK-1".into(),
                    title: "題".into(),
                    kind: "soft".into(),
                    deadline: "2026-01-02T03:04:05Z".into(),
                }),
                "deadline_soon",
                json!({
                    "task_id": ID, "seq_key": "TASK-1", "title": "題", "kind": "soft",
                    "deadline": "2026-01-02T03:04:05Z",
                }),
            ),
            (
                PrMerged {
                    number: 7,
                    title: "題".into(),
                    html_url: "https://example.test/pr/7".into(),
                    repo_owner: "acme".into(),
                    repo_name: "app".into(),
                },
                "pr_merged",
                json!({
                    "number": 7, "title": "題", "html_url": "https://example.test/pr/7",
                    "repo_owner": "acme", "repo_name": "app",
                }),
            ),
            // 引き継ぎでなければ carried_by も carried_from も欄ごと無い
            (
                ReviewRoundCreated(round(None, None)),
                "review_round_created",
                round_json(),
            ),
            // 引き継ぎ元が消えていれば null
            (
                ReviewRoundCreated(round(Some("dev"), Some(None))),
                "review_round_created",
                with(
                    with(round_json(), "carried_by", json!("dev")),
                    "carried_from",
                    Value::Null,
                ),
            ),
            (
                ReviewRoundCreated(round(
                    Some("dev"),
                    Some(Some(CarriedFrom {
                        review_id: id,
                        pr_number: 790,
                        round: 3,
                    })),
                )),
                "review_round_created",
                with(
                    with(round_json(), "carried_by", json!("dev")),
                    "carried_from",
                    json!({ "review_id": ID, "pr_number": 790, "round": 3 }),
                ),
            ),
            // note は無くても null で書き、deferred_task_id は無ければ欄ごと無い
            (
                ReviewFindingChanged(finding(None, None)),
                "review_finding_changed",
                finding_json(Value::Null),
            ),
            (
                ReviewFindingChanged(finding(Some("後で"), Some(id))),
                "review_finding_changed",
                with(finding_json(json!("後で")), "deferred_task_id", json!(ID)),
            ),
        ]
    }

    #[test]
    fn every_kind_keeps_the_stored_shape_and_reads_back() {
        let mut seen = std::collections::BTreeSet::new();
        for (event, notification_type, payload) in cases() {
            seen.insert(notification_type);
            assert_eq!(event.notification_type(), notification_type);
            assert_eq!(
                event.clone().into_row(),
                (notification_type.to_string(), payload.clone())
            );
            let row = json!({ "notification_type": notification_type, "payload": payload });
            assert_eq!(
                serde_json::from_value::<NotificationEvent>(row).unwrap(),
                event
            );
        }
        // 購読の印（review_round_any）は通知の種別ではない
        let mut known: Vec<&str> = KNOWN_EVENT_TYPES
            .iter()
            .copied()
            .filter(|t| *t != common::notifications::TYPE_REVIEW_ROUND_ANY)
            .collect();
        known.sort_unstable();
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), known);
    }

    #[test]
    fn raw_notification_keeps_rows_the_enum_cannot_read() {
        for row in [
            json!({ "notification_type": "from_the_future", "payload": { "x": [1, null] } }),
            // 欄の欠けた既知の種別
            json!({ "notification_type": "assigned", "payload": {} }),
            // 余分な欄を持つ既知の種別
            json!({ "notification_type": "status_changed", "payload": { "from": "a", "to": "b", "changed_by": "c", "extra": 1 } }),
            json!({ "notification_type": "mentioned", "payload": null }),
        ] {
            let raw: RawNotification = serde_json::from_value(row.clone()).unwrap();
            assert_eq!(serde_json::to_value(&raw).unwrap(), row);
        }
    }
}
