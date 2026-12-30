//! タスクの履歴（`task_activities`）の種別ごとの `payload`。
//!
//! 書く側は `ActivityEvent` で組み、読む側は `RawActivity` で保存された値をそのまま返す。

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// 履歴の種別と、種別ごとの `payload`。
///
/// `oneOf` は今書いている種別の形を表す。古い行は欄が欠けることや余分な欄を持つことがあり、
/// 一覧に無い種別も保存されたまま返る。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "event_type", content = "payload", rename_all = "snake_case")]
pub enum ActivityEvent {
    // 空の payload は `{}` を付けて書く。`TaskCreated` と書くと JSON から `payload` が消える
    TaskCreated {},
    Archived {},
    Unarchived {},
    StatusChanged {
        from: String,
        to: String,
    },
    PriorityChanged {
        from: String,
        to: String,
    },
    TaskTypeChanged {
        #[schema(required)]
        from: Option<String>,
        #[schema(required)]
        to: Option<String>,
    },
    CompletionRuleChanged {
        require_all_assignees_done: bool,
    },
    DeadlineChanged {
        /// `soft_deadline` か `hard_deadline`
        field: String,
        #[schema(required, value_type = Option<String>, format = "date-time")]
        from: Option<DateTime<Utc>>,
        #[schema(required, value_type = Option<String>, format = "date-time")]
        to: Option<DateTime<Utc>>,
    },
    PlannedStartChanged {
        #[schema(required, value_type = Option<String>, format = "date")]
        from: Option<NaiveDate>,
        #[schema(required, value_type = Option<String>, format = "date")]
        to: Option<NaiveDate>,
    },
    AssigneeAdded {
        #[schema(value_type = String, format = "uuid")]
        user_id: Uuid,
        /// 一括更新では付かない
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
    },
    AssigneeRemoved {
        #[schema(value_type = String, format = "uuid")]
        user_id: Uuid,
    },
    /// 「メンバーのみ」の切り替え。公開読み取りの履歴には返さない
    VisibilityChanged {
        members_only: bool,
        /// コメントの切り替えのときだけ付く
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(value_type = Option<String>, format = "uuid")]
        comment_id: Option<Uuid>,
    },
    AssigneeCompleted {
        #[schema(value_type = String, format = "uuid")]
        user_id: Uuid,
    },
    AssigneeReopened {
        #[schema(value_type = String, format = "uuid")]
        user_id: Uuid,
    },
    LabelAdded {
        #[schema(value_type = String, format = "uuid")]
        label_id: Uuid,
        name: String,
    },
    LabelRemoved {
        #[schema(value_type = String, format = "uuid")]
        label_id: Uuid,
        name: String,
    },
    CommentAdded {
        #[schema(value_type = String, format = "uuid")]
        comment_id: Uuid,
    },
    CommentEdited {
        #[schema(value_type = String, format = "uuid")]
        comment_id: Uuid,
    },
    CommentDeleted {
        #[schema(value_type = String, format = "uuid")]
        comment_id: Uuid,
    },
    RelationAdded {
        /// `blocked_by` で追加しても `blocks`
        #[serde(rename = "type")]
        relation_type: String,
        target_seq_id: i32,
    },
    RelationRemoved {
        /// 解除した向きの `blocks` か `blocked_by`
        #[serde(rename = "type")]
        relation_type: String,
        target_seq_id: i32,
    },
    DescriptionRevisionDeleted {
        #[schema(value_type = String, format = "uuid")]
        revision_id: Uuid,
        #[schema(value_type = String, format = "date-time")]
        revision_created_at: DateTime<FixedOffset>,
        #[schema(required, value_type = Option<String>, format = "uuid")]
        revision_editor_id: Option<Uuid>,
    },
    GithubIssueImported(IssueActivity),
    GithubIssueSynced(IssueActivity),
    ForgeCommitLinked(CommitActivity),
    ForgePullRequestLinked(PullRequestActivity),
    ForgePullRequestMerged(PullRequestActivity),
    ForgePullRequestUnlinked(PullRequestRefActivity),
    ForgeMergeEffectsAcknowledged(PullRequestRefActivity),
}

impl ActivityEvent {
    /// `task_activities` の `event_type` と `payload` の列に書く値。
    pub fn into_row(self) -> (String, serde_json::Value) {
        let mut row = serde_json::to_value(self).expect("ActivityEvent は JSON にできる");
        let serde_json::Value::String(event_type) = row["event_type"].take() else {
            unreachable!("種別のタグは文字列");
        };
        (event_type, row["payload"].take())
    }
}

/// Issue の取り込みと同期
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct IssueActivity {
    pub repo_owner: String,
    pub repo_name: String,
    pub issue_number: i32,
    /// GitHub では付かない
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// コミットのリンク
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CommitActivity {
    pub host: String,
    pub sha: String,
    /// メッセージの先頭行
    pub message: String,
    pub author_handle: String,
    pub author_name: String,
    pub html_url: String,
}

/// PR のリンクと、マージによるタスクの完了
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PullRequestActivity {
    pub host: String,
    pub number: i32,
    pub title: String,
    pub author_handle: String,
    pub html_url: String,
    pub state: String,
    /// 初回のリンクの参照元。マージでは付かない
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// PR のリンクの解除と、マージの効果の確認
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PullRequestRefActivity {
    pub host: String,
    pub number: i32,
    pub html_url: String,
    #[schema(value_type = String, format = "uuid")]
    pub pull_request_id: Uuid,
}

/// 保存された履歴の種別と `payload`。`ActivityEvent` に合わない行も落とさず、欄も変えずに返す。
#[derive(Debug, Clone, Serialize)]
pub struct RawActivity {
    pub event_type: String,
    pub payload: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const ID: &str = "0197a5b0-0000-7000-8000-000000000001";

    /// 種別を足したら、ここでコンパイルが止まる。腕と `cases` の両方に足し、`KINDS` を直す。
    fn kind(event: &ActivityEvent) -> usize {
        use ActivityEvent::*;
        match event {
            TaskCreated {} => 0,
            Archived {} => 1,
            Unarchived {} => 2,
            StatusChanged { .. } => 3,
            PriorityChanged { .. } => 4,
            TaskTypeChanged { .. } => 5,
            CompletionRuleChanged { .. } => 6,
            DeadlineChanged { .. } => 7,
            PlannedStartChanged { .. } => 8,
            AssigneeAdded { .. } => 9,
            AssigneeRemoved { .. } => 10,
            AssigneeCompleted { .. } => 11,
            AssigneeReopened { .. } => 12,
            LabelAdded { .. } => 13,
            LabelRemoved { .. } => 14,
            CommentAdded { .. } => 15,
            CommentEdited { .. } => 16,
            CommentDeleted { .. } => 17,
            RelationAdded { .. } => 18,
            RelationRemoved { .. } => 19,
            DescriptionRevisionDeleted { .. } => 20,
            GithubIssueImported(_) => 21,
            GithubIssueSynced(_) => 22,
            ForgeCommitLinked(_) => 23,
            ForgePullRequestLinked(_) => 24,
            ForgePullRequestMerged(_) => 25,
            ForgePullRequestUnlinked(_) => 26,
            ForgeMergeEffectsAcknowledged(_) => 27,
            VisibilityChanged { .. } => 28,
        }
    }
    const KINDS: usize = 29;

    /// 期待値は、型を付ける前の `json!` が書いていた形。既存の行と画面がこの形を読む。
    fn cases() -> Vec<(ActivityEvent, &'static str, Value)> {
        use ActivityEvent::*;
        let id = Uuid::parse_str(ID).unwrap();
        let utc = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        let date = |s: &str| s.parse::<NaiveDate>().unwrap();
        let issue = |host: Option<&str>| IssueActivity {
            repo_owner: "acme".into(),
            repo_name: "backend".into(),
            issue_number: 42,
            host: host.map(Into::into),
        };
        let pull_request = |state: &str, source: Option<&str>| PullRequestActivity {
            host: "github".into(),
            number: 87,
            title: "feat: x".into(),
            author_handle: "yupix".into(),
            html_url: "https://example.com/pull/87".into(),
            state: state.into(),
            source: source.map(Into::into),
        };
        let pull_request_ref = || PullRequestRefActivity {
            host: "github".into(),
            number: 87,
            html_url: "https://example.com/pull/87".into(),
            pull_request_id: id,
        };
        let pull_request_ref_json = json!({
            "host": "github", "number": 87,
            "html_url": "https://example.com/pull/87", "pull_request_id": ID,
        });
        vec![
            (TaskCreated {}, "task_created", json!({})),
            (Archived {}, "archived", json!({})),
            (Unarchived {}, "unarchived", json!({})),
            (
                StatusChanged {
                    from: "Backlog".into(),
                    to: "Done".into(),
                },
                "status_changed",
                json!({ "from": "Backlog", "to": "Done" }),
            ),
            (
                PriorityChanged {
                    from: "medium".into(),
                    to: "critical_fire".into(),
                },
                "priority_changed",
                json!({ "from": "medium", "to": "critical_fire" }),
            ),
            (
                TaskTypeChanged {
                    from: None,
                    to: Some("バグ".into()),
                },
                "task_type_changed",
                json!({ "from": null, "to": "バグ" }),
            ),
            (
                CompletionRuleChanged {
                    require_all_assignees_done: true,
                },
                "completion_rule_changed",
                json!({ "require_all_assignees_done": true }),
            ),
            (
                DeadlineChanged {
                    field: "hard_deadline".into(),
                    from: Some(utc("2026-10-01T09:30:00Z")),
                    to: None,
                },
                "deadline_changed",
                json!({ "field": "hard_deadline", "from": "2026-10-01T09:30:00Z", "to": null }),
            ),
            (
                PlannedStartChanged {
                    from: None,
                    to: Some(date("2026-10-05")),
                },
                "planned_start_changed",
                json!({ "from": null, "to": "2026-10-05" }),
            ),
            (
                AssigneeAdded {
                    user_id: id,
                    role: Some("primary".into()),
                },
                "assignee_added",
                json!({ "user_id": ID, "role": "primary" }),
            ),
            (
                AssigneeAdded {
                    user_id: id,
                    role: None,
                },
                "assignee_added",
                json!({ "user_id": ID }),
            ),
            (
                VisibilityChanged {
                    members_only: false,
                    comment_id: None,
                },
                "visibility_changed",
                json!({ "members_only": false }),
            ),
            (
                VisibilityChanged {
                    members_only: true,
                    comment_id: Some(id),
                },
                "visibility_changed",
                json!({ "members_only": true, "comment_id": ID }),
            ),
            (
                AssigneeRemoved { user_id: id },
                "assignee_removed",
                json!({ "user_id": ID }),
            ),
            (
                AssigneeCompleted { user_id: id },
                "assignee_completed",
                json!({ "user_id": ID }),
            ),
            (
                AssigneeReopened { user_id: id },
                "assignee_reopened",
                json!({ "user_id": ID }),
            ),
            (
                LabelAdded {
                    label_id: id,
                    name: "bug".into(),
                },
                "label_added",
                json!({ "label_id": ID, "name": "bug" }),
            ),
            (
                LabelRemoved {
                    label_id: id,
                    name: "bug".into(),
                },
                "label_removed",
                json!({ "label_id": ID, "name": "bug" }),
            ),
            (
                CommentAdded { comment_id: id },
                "comment_added",
                json!({ "comment_id": ID }),
            ),
            (
                CommentEdited { comment_id: id },
                "comment_edited",
                json!({ "comment_id": ID }),
            ),
            (
                CommentDeleted { comment_id: id },
                "comment_deleted",
                json!({ "comment_id": ID }),
            ),
            (
                RelationAdded {
                    relation_type: "blocks".into(),
                    target_seq_id: 55,
                },
                "relation_added",
                json!({ "type": "blocks", "target_seq_id": 55 }),
            ),
            (
                RelationRemoved {
                    relation_type: "blocked_by".into(),
                    target_seq_id: 55,
                },
                "relation_removed",
                json!({ "type": "blocked_by", "target_seq_id": 55 }),
            ),
            (
                DescriptionRevisionDeleted {
                    revision_id: id,
                    revision_created_at: "2026-10-01T09:30:00Z".parse().unwrap(),
                    revision_editor_id: None,
                },
                "description_revision_deleted",
                json!({
                    "revision_id": ID,
                    "revision_created_at": "2026-10-01T09:30:00Z",
                    "revision_editor_id": null,
                }),
            ),
            (
                GithubIssueImported(issue(None)),
                "github_issue_imported",
                json!({ "repo_owner": "acme", "repo_name": "backend", "issue_number": 42 }),
            ),
            (
                GithubIssueSynced(issue(Some("forgejo"))),
                "github_issue_synced",
                json!({
                    "repo_owner": "acme", "repo_name": "backend", "issue_number": 42,
                    "host": "forgejo",
                }),
            ),
            (
                ForgeCommitLinked(CommitActivity {
                    host: "github".into(),
                    sha: "a3f92c1".into(),
                    message: "fix: x".into(),
                    author_handle: "yupix".into(),
                    author_name: "Yupix".into(),
                    html_url: "https://example.com/commit/a3f92c1".into(),
                }),
                "forge_commit_linked",
                json!({
                    "host": "github", "sha": "a3f92c1", "message": "fix: x",
                    "author_handle": "yupix", "author_name": "Yupix",
                    "html_url": "https://example.com/commit/a3f92c1",
                }),
            ),
            (
                ForgePullRequestLinked(pull_request("open", Some("manual"))),
                "forge_pull_request_linked",
                json!({
                    "host": "github", "number": 87, "title": "feat: x", "author_handle": "yupix",
                    "html_url": "https://example.com/pull/87", "state": "open", "source": "manual",
                }),
            ),
            (
                ForgePullRequestMerged(pull_request("merged", None)),
                "forge_pull_request_merged",
                json!({
                    "host": "github", "number": 87, "title": "feat: x", "author_handle": "yupix",
                    "html_url": "https://example.com/pull/87", "state": "merged",
                }),
            ),
            (
                ForgePullRequestUnlinked(pull_request_ref()),
                "forge_pull_request_unlinked",
                pull_request_ref_json.clone(),
            ),
            (
                ForgeMergeEffectsAcknowledged(pull_request_ref()),
                "forge_merge_effects_acknowledged",
                pull_request_ref_json,
            ),
        ]
    }

    #[test]
    fn every_kind_keeps_the_stored_shape_and_reads_back() {
        let mut seen = std::collections::BTreeSet::new();
        for (event, event_type, payload) in cases() {
            seen.insert(kind(&event));
            assert_eq!(
                event.clone().into_row(),
                (event_type.to_string(), payload.clone())
            );
            let row = json!({ "event_type": event_type, "payload": payload });
            assert_eq!(serde_json::from_value::<ActivityEvent>(row).unwrap(), event);
        }
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            (0..KINDS).collect::<Vec<_>>()
        );
    }
}
