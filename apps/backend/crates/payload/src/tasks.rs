use chrono::{DateTime, NaiveDate, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use crate::custom_fields::{CustomFieldValueInput, TaskCustomFieldValueResponse};
use crate::labels::LabelResponse;
use crate::mentions::{MentionMap, MentionedUser};
use crate::or_unknown::OrUnknown;
use crate::task_types::TaskTypeResponse;
use crate::users::UserSummary;
use entity::{task_assignees, task_relations, tasks};

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct TaskResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    pub seq_id: i32,
    pub title: String,
    #[schema(nullable)]
    pub description: Option<String>,
    #[schema(value_type = String, format = "uuid")]
    pub status_id: Uuid,
    #[schema(inline)]
    pub priority: OrUnknown<tasks::TaskPriority>,
    pub progress_pct: i16,
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub parent_task_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub milestone_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub sprint_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub soft_deadline: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub hard_deadline: Option<DateTime<Utc>>,
    /// 開始予定日（`YYYY-MM-DD`）。計画用の値で、締切との前後関係は検証しない
    #[schema(value_type = Option<String>, format = "date", nullable)]
    pub planned_start_on: Option<NaiveDate>,
    /// true のとき、担当者全員が自分の分を完了にして初めてタスクが完了になる。
    /// 古いサーバーの応答には無いので、無ければ false
    #[serde(default)]
    pub require_all_assignees_done: bool,
    #[schema(nullable)]
    pub estimated_minutes: Option<i32>,
    pub is_archived: bool,
    /// 作成者。ユーザー行が欠損している場合（FK 制約外の経路で削除された等）は null
    #[schema(nullable)]
    pub created_by: Option<UserSummary>,
    /// 作成の経路。この項目を足す前に作られたタスクは null。古いサーバーの応答には無いので、無ければ null
    #[serde(default)]
    #[schema(inline)]
    pub created_via: Option<OrUnknown<tasks::TaskCreatedVia>>,
    pub assignees: Vec<TaskAssigneeSummary>,
    pub labels: Vec<LabelResponse>,
    /// タスクの種別。未設定なら null。古いサーバーの応答には無いので、無ければ null
    #[serde(default)]
    #[schema(nullable)]
    pub task_type: Option<TaskTypeResponse>,
    /// このタスクを止めている未完了の blocker（`seq_id` 昇順）。`is:blocked` に当たるタスクだけ
    /// 非空になる。タスク自身が完了なら空。古いサーバーの応答には無いので、無ければ空
    #[serde(default)]
    pub blockers: Vec<TaskBlockerRef>,
    /// このタスクが止めている未完了タスクの件数。`is:blocking` に当たるタスクだけ 1 以上。
    /// 古いサーバーの応答には無いので、無ければ 0
    #[serde(default)]
    pub blocking_count: u64,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: DateTime<Utc>,
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub completed_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub deleted_at: Option<DateTime<Utc>>,
    /// メンバーだけに表示するか。古いサーバーの応答には無いので、無ければ false
    #[serde(default)]
    pub members_only: bool,
}

/// タスク・コメントの表示制限（メンバーのみ）。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Visibility {
    pub members_only: bool,
}

/// 一覧の行に出す blocker の参照。表示名は一覧側のプロジェクトキーと `seq_id` から作る
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskBlockerRef {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub seq_id: i32,
}

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct TaskAssigneeSummary {
    pub role: String,
    pub user: UserSummary,
    /// 担当者が自分の分を完了にした時刻。未完了なら null。古いサーバーの応答には無い
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub completed_at: Option<DateTime<Utc>>,
}

impl TaskResponse {
    pub fn from_parts(
        model: tasks::Model,
        created_by: Option<UserSummary>,
        assignees: Vec<TaskAssigneeSummary>,
        labels: Vec<LabelResponse>,
        task_type: Option<TaskTypeResponse>,
        blockers: Vec<TaskBlockerRef>,
        blocking_count: u64,
    ) -> Self {
        Self {
            id: model.id,
            project_id: model.project_id,
            seq_id: model.seq_id,
            title: model.title,
            description: model.description,
            status_id: model.status_id,
            priority: model.priority.into(),
            progress_pct: model.progress_pct,
            parent_task_id: model.parent_task_id,
            milestone_id: model.milestone_id,
            sprint_id: model.sprint_id,
            soft_deadline: model.soft_deadline.map(|dt| dt.with_timezone(&Utc)),
            hard_deadline: model.hard_deadline.map(|dt| dt.with_timezone(&Utc)),
            planned_start_on: model.planned_start_on,
            require_all_assignees_done: model.require_all_assignees_done,
            estimated_minutes: model.estimated_minutes,
            is_archived: model.is_archived,
            created_by,
            created_via: model.created_via.map(Into::into),
            assignees,
            labels,
            task_type,
            blockers,
            blocking_count,
            created_at: model.created_at.with_timezone(&Utc),
            updated_at: model.updated_at.with_timezone(&Utc),
            completed_at: model.completed_at.map(|dt| dt.with_timezone(&Utc)),
            deleted_at: model.deleted_at.map(|dt| dt.with_timezone(&Utc)),
            members_only: model.members_only,
        }
    }
}

#[derive(Clone, Validate, Deserialize, ToSchema, serde::Serialize)]
pub struct AssigneeInput {
    pub user_id: Uuid,
    #[validate(length(min = 1))]
    #[schema(min_length = 1)]
    pub role: String,
}

/// タスク説明文の上限（文字数。`validator` の `length` は chars で数え、`u64` を受ける）。
/// SSR の Markdown 描画（同期）が長大な本文で塞がらないようにする。
/// frontend のタスク詳細 `+data.ts` の `MAX_DESCRIPTION_LENGTH` を同じ値に手で合わせる。
pub const MAX_DESCRIPTION_LEN: u64 = 100_000;

/// 担当者全員の完了が必要なタスクで、未完了の担当者が残るまま完了へ移そうとしたときの 409 の message
pub const ASSIGNEES_NOT_DONE: &str = "assignees-not-done";
/// `require_all_assignees_done` が off のタスクで担当者の完了を操作したときの 409 の message
pub const COMPLETION_NOT_REQUIRED: &str = "completion-not-required";
/// 完了済みのタスクで担当者の完了を取り消そうとしたときの 409 の message
pub const TASK_ALREADY_DONE: &str = "task-already-done";

#[derive(Validate, Deserialize, ToSchema, serde::Serialize)]
pub struct CreateTaskRequest {
    #[validate(length(min = 1, max = 255))]
    pub title: String,
    #[validate(length(max = MAX_DESCRIPTION_LEN))]
    #[schema(max_length = 100_000)]
    // utoipa はリテラルしか受けない。MAX_DESCRIPTION_LEN と同じ値
    pub description: Option<String>,
    #[schema(value_type = String, format = "uuid")]
    pub status_id: Uuid,
    pub priority: Option<tasks::TaskPriority>,
    #[validate(range(min = 0, max = 100))]
    pub progress_pct: Option<i16>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub parent_task_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub milestone_id: Option<Uuid>,
    /// タスクの種別。同じプロジェクトの種別だけ指定できる（別のプロジェクトの種別は 404）
    #[schema(value_type = Option<String>, format = "uuid")]
    pub task_type_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub sprint_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub soft_deadline: Option<chrono::DateTime<chrono::Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub hard_deadline: Option<chrono::DateTime<chrono::Utc>>,
    /// 開始予定日（`YYYY-MM-DD`）
    #[schema(value_type = Option<String>, format = "date")]
    pub planned_start_on: Option<NaiveDate>,
    #[validate(range(min = 1))]
    pub estimated_minutes: Option<i32>,
    /// 担当者全員の完了を必須にする。true で完了ステータスを指定すると 409
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_all_assignees_done: bool,
    /// メンバーだけに表示する。省略は false
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub members_only: bool,
    #[serde(default)]
    #[validate(nested)]
    pub assignees: Vec<AssigneeInput>,
    #[serde(default)]
    pub label_ids: Vec<Uuid>,
    #[serde(default)]
    #[validate(nested)]
    pub custom_field_values: Vec<CustomFieldValueInput>,
}

#[derive(Validate, Deserialize, ToSchema, serde::Serialize)]
pub struct UpdateTaskRequest {
    #[validate(length(min = 1, max = 255))]
    pub title: Option<String>,
    #[validate(length(max = MAX_DESCRIPTION_LEN))]
    #[schema(max_length = 100_000)]
    // utoipa はリテラルしか受けない。MAX_DESCRIPTION_LEN と同じ値
    pub description: Option<String>,
    #[serde(default)]
    pub clear_description: bool,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub status_id: Option<Uuid>,
    pub priority: Option<tasks::TaskPriority>,
    #[validate(range(min = 0, max = 100))]
    pub progress_pct: Option<i16>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub parent_task_id: Option<Uuid>,
    #[serde(default)]
    pub clear_parent_task_id: bool,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub milestone_id: Option<Uuid>,
    #[serde(default)]
    pub clear_milestone_id: bool,
    /// タスクの種別。同じプロジェクトの種別だけ指定できる（別のプロジェクトの種別は 404）
    #[schema(value_type = Option<String>, format = "uuid")]
    pub task_type_id: Option<Uuid>,
    /// true で種別を外す。`task_type_id` と同時に指定すると外すほうが優先される
    #[serde(default)]
    pub clear_task_type_id: bool,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub sprint_id: Option<Uuid>,
    #[serde(default)]
    pub clear_sprint_id: bool,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub soft_deadline: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub clear_soft_deadline: bool,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub hard_deadline: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default)]
    pub clear_hard_deadline: bool,
    #[schema(value_type = Option<String>, format = "date")]
    pub planned_start_on: Option<NaiveDate>,
    #[serde(default)]
    pub clear_planned_start_on: bool,
    /// 担当者全員の完了を必須にするかどうか。off にすると全員の完了を消す
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_all_assignees_done: Option<bool>,
    #[validate(range(min = 1))]
    pub estimated_minutes: Option<i32>,
    #[serde(default)]
    pub clear_estimated_minutes: bool,
    pub is_archived: Option<bool>,
    /// タスクのラベルをこの ID 集合で置き換える（`Some(vec![])` で全解除）。None は変更なし
    pub label_ids: Option<Vec<Uuid>>,
    /// 置き換え後（未指定なら現在の集合）へ追加し、その後 remove_label_ids を外す。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_label_ids: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_label_ids: Vec<Uuid>,
    /// 担当者集合を置き換える。空配列で全解除、None は変更なし。既存の担当者の役割は維持する。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[validate(nested)]
    pub assignees: Option<Vec<AssigneeInput>>,
    #[validate(nested)]
    pub custom_field_values: Option<Vec<CustomFieldValueInput>>,
}

#[derive(Deserialize, ToSchema, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListTasksQuery {
    /// 一覧の条件式。空は条件なし。
    pub q: Option<String>,
    /// due: の今日を決める IANA タイムゾーン（既定 UTC）。
    pub timezone: Option<String>,
    pub status_id: Option<Uuid>,
    /// 優先度で絞り込む。`critical_fire` / `critical` / `high` / `medium` / `low` / `trivial` のいずれか。
    ///
    /// JSON の `priority`（`High` など）とは綴りが違う。このクエリは小文字の綴りだけを受け付け、
    /// `High` のような綴りや未知の値は 400 になる
    pub priority: Option<String>,
    pub assignee_id: Option<Uuid>,
    /// `true` で担当者が 1 人もいないタスクだけを返す。役割は問わない。
    ///
    /// `assignee_id` と同時には指定できない（400）
    #[serde(default)]
    pub unassigned: bool,
    /// 作成者のユーザー ID。指定するとその人が作ったタスクだけを返す
    pub created_by: Option<Uuid>,
    pub label_id: Option<Uuid>,
    pub milestone_id: Option<Uuid>,
    /// 種別で絞り込む
    pub task_type_id: Option<Uuid>,
    pub sprint_id: Option<Uuid>,
    pub parent_task_id: Option<Uuid>,
    /// 開始予定日がこの日以降のタスクだけを返す（両端含む、`YYYY-MM-DD`）。
    /// 開始予定日が未設定のタスクは、`planned_start_from` / `planned_start_to` のどちらかを指定すると除外される
    #[param(value_type = Option<String>, format = "date")]
    #[schema(value_type = Option<String>, format = "date")]
    pub planned_start_from: Option<NaiveDate>,
    /// 開始予定日がこの日以前のタスクだけを返す（両端含む）。`planned_start_from` より前なら 400
    #[param(value_type = Option<String>, format = "date")]
    #[schema(value_type = Option<String>, format = "date")]
    pub planned_start_to: Option<NaiveDate>,
    /// 親が現在の一覧に存在しないタスクだけを返す。
    ///
    /// 未指定時は従来どおり親子を区別せず返す。List 表示はこれを有効にし、
    /// サブタスクを親行の配下へ別途描画する。
    #[serde(default)]
    pub root_only: bool,
    #[serde(default)]
    pub is_archived: bool,
    /// `created_at_desc`（既定）、または `title` / `assignee` / `priority` / `deadline`
    /// と `_asc` / `_desc` の組み合わせ。
    pub sort: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: u64,
    /// ページ番号で飛ぶ一覧（表形式）が使う。続きを読み足す用途には `cursor` を使う。
    /// 公開読み取り（非所属者・匿名）では 10,000 まで（超えたら 400）
    #[serde(default)]
    pub offset: u64,
    /// 前のページの `next_cursor`。先頭ページでは付けない。
    ///
    /// `offset` と同時には指定できない（400）。取得のあいだにタスクが増減すると
    /// `offset` の境界がずれ、境界の行がどちらのページにも出なくなるため、
    /// 続きを読み足す一覧はこちらを使う（`common::cursor`）。
    /// カーソルは `sort` ごとに別物なので、並び替えを変えたら先頭から取り直す
    pub cursor: Option<String>,
}

fn default_limit() -> u64 {
    50
}

#[derive(Serialize, ToSchema, serde::Deserialize)]
pub struct TaskListResponse {
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    #[schema(value_type = std::collections::HashMap<String, crate::task_query::TaskSearchMatch>)]
    pub matches: std::collections::HashMap<Uuid, crate::task_query::TaskSearchMatch>,
    pub tasks: Vec<TaskResponse>,
    /// 絞り込み後の総数。件数の表示とページ番号の算出に使う。
    /// **「まだ残っているか」の判断には使わない**（取得中に動くので終わらなくなる）
    pub total: u64,
    /// 次のページを引く鍵。`null` なら取り切っている。
    /// `cursor` を渡していない要求でも返すので、先頭ページから継いでいける
    #[schema(required, nullable)]
    pub next_cursor: Option<String>,
}

/// 表示用 ID で引いたタスク（`GET /v1/tenants/by-display-id/{display_id}/projects/by-key/{project_key}/tasks/{id}`）。
///
/// タスク取得と同じ [`TaskDetailResponse`] に、解決したテナントの ID を足す（プロジェクトの ID は
/// `project_id` にある）。表示用 ID からの解決を、続く要求で繰り返さずに済む。
#[derive(Serialize, ToSchema, serde::Deserialize)]
pub struct TaskByDisplayIdsResponse {
    /// テナントの ID
    pub tenant_id: Uuid,
    #[serde(flatten)]
    pub task: TaskDetailResponse,
}

#[derive(Serialize, ToSchema, serde::Deserialize)]
pub struct TaskDetailResponse {
    #[serde(flatten)]
    pub task: TaskResponse,
    pub custom_field_values: Vec<TaskCustomFieldValueResponse>,
    /// 説明文に出る印（`<@利用者ID>`）の id から引ける表示情報（コメントの `mentions` と同じ形）。
    #[serde(default)]
    #[schema(value_type = HashMap<String, MentionedUser>)]
    pub mentions: MentionMap,
    /// タスク本体への絵文字リアクション（最初に付いた順）。
    #[serde(default)]
    #[schema(required)]
    pub reactions: Vec<crate::reactions::ReactionSummary>,
    /// 添付ファイル（`GET /tasks/{id}/attachments` と同じ要素。新しい順）。
    /// タスク一覧（`GET /tasks`）には載せない。
    #[serde(default)]
    #[schema(required)]
    pub attachments: Vec<crate::task_extensions::TaskAttachmentResponse>,
    /// 表示制限を変えられるか。所属でのタスク取得の時だけ返す
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable)]
    pub can_manage_visibility: Option<bool>,
}

/// 一括作成の 1 リクエストあたりの上限件数（handler の `BULK_MAX_TASKS` と同じ値）。
pub const BULK_CREATE_MAX_TASKS: u64 = 100;

#[derive(Validate, Deserialize, Serialize, ToSchema)]
pub struct BulkCreateTasksRequest {
    /// 作成するタスク（1〜100 件）。要素は単体作成と同じ形
    #[validate(length(min = 1, max = BULK_CREATE_MAX_TASKS), nested)]
    #[schema(min_items = 1, max_items = 100)]
    pub tasks: Vec<CreateTaskRequest>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct BulkCreateTasksResponse {
    /// 入力と同じ順
    pub tasks: Vec<TaskDetailResponse>,
}

#[derive(Validate, Deserialize, ToSchema, serde::Serialize)]
pub struct AddAssigneeRequest {
    pub user_id: Uuid,
    #[validate(length(min = 1))]
    pub role: String,
}

#[derive(Validate, Deserialize, ToSchema)]
pub struct UpdateAssigneeRequest {
    #[validate(length(min = 1))]
    pub role: String,
}

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct TaskAssigneeResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub task_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub user_id: Uuid,
    pub role: String,
    #[schema(value_type = String, format = "date-time")]
    pub assigned_at: DateTime<Utc>,
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub completed_at: Option<DateTime<Utc>>,
}

impl From<task_assignees::Model> for TaskAssigneeResponse {
    fn from(model: task_assignees::Model) -> Self {
        Self {
            id: model.id,
            task_id: model.task_id,
            user_id: model.user_id,
            role: model.role,
            assigned_at: model.assigned_at.with_timezone(&Utc),
            completed_at: model.completed_at.map(|dt| dt.with_timezone(&Utc)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskRelationResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub blocker_task_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub blocked_task_id: Uuid,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
}

impl From<task_relations::Model> for TaskRelationResponse {
    fn from(model: task_relations::Model) -> Self {
        Self {
            id: model.id,
            blocker_task_id: model.blocker_task_id,
            blocked_task_id: model.blocked_task_id,
            created_at: model.created_at.with_timezone(&Utc),
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct RelationEntry {
    pub relation_id: Uuid,
    #[serde(flatten)]
    pub task: TaskResponse,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct TaskRelationsResponse {
    #[schema(required, nullable)]
    pub parent: Option<TaskResponse>,
    pub subtasks: Vec<TaskResponse>,
    pub blocks: Vec<RelationEntry>,
    pub blocked_by: Vec<RelationEntry>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct AddRelationRequest {
    #[serde(rename = "type")]
    pub relation_type: String,
    pub target_task_id: Uuid,
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "11111111-1111-1111-1111-111111111111";

    /// 担当者ごとの完了を知らない古いサーバーの応答も、CLI が読める。
    #[test]
    fn reads_responses_without_the_completion_fields() {
        let assignee: TaskAssigneeSummary = serde_json::from_value(serde_json::json!({
            "role": "assignee",
            "user": { "id": UUID, "username": "alice", "avatar_url": null },
        }))
        .expect("assignee without completed_at");
        assert!(assignee.completed_at.is_none());

        let task: TaskResponse = serde_json::from_value(serde_json::json!({
            "id": UUID,
            "project_id": UUID,
            "seq_id": 1,
            "title": "t",
            "description": null,
            "status_id": UUID,
            "priority": "medium",
            "progress_pct": 0,
            "parent_task_id": null,
            "milestone_id": null,
            "sprint_id": null,
            "soft_deadline": null,
            "hard_deadline": null,
            "planned_start_on": null,
            "estimated_minutes": null,
            "is_archived": false,
            "created_by": null,
            "assignees": [],
            "labels": [],
            "created_at": "2026-11-01T00:00:00Z",
            "updated_at": "2026-11-01T00:00:00Z",
            "completed_at": null,
            "deleted_at": null,
        }))
        .expect("task without require_all_assignees_done");
        assert!(!task.require_all_assignees_done);
        // 作成の経路を知らない古いサーバーの応答も読める
        assert!(task.created_via.is_none());
        // 種別を知らない古いサーバーの応答も読める
        assert!(task.task_type.is_none());
        // ブロック関係を知らない古いサーバーの応答も読める
        assert!(task.blockers.is_empty());
        assert_eq!(task.blocking_count, 0);
    }

    /// `task_type` を埋め込んだ応答は、種別の定義ごと読める。
    #[test]
    fn reads_responses_with_a_task_type() {
        let task: TaskResponse = serde_json::from_value(serde_json::json!({
            "id": UUID,
            "project_id": UUID,
            "seq_id": 1,
            "title": "t",
            "description": null,
            "status_id": UUID,
            "priority": "medium",
            "progress_pct": 0,
            "parent_task_id": null,
            "milestone_id": null,
            "sprint_id": null,
            "soft_deadline": null,
            "hard_deadline": null,
            "planned_start_on": null,
            "estimated_minutes": null,
            "is_archived": false,
            "created_by": null,
            "assignees": [],
            "labels": [],
            "task_type": {
                "id": UUID,
                "project_id": UUID,
                "name": "バグ",
                "color": "#ef4444",
                "position": 1,
            },
            "created_at": "2026-11-01T00:00:00Z",
            "updated_at": "2026-11-01T00:00:00Z",
            "completed_at": null,
            "deleted_at": null,
        }))
        .expect("task with task_type");
        let task_type = task.task_type.expect("task_type");
        assert_eq!(task_type.name, "バグ");
        assert_eq!(task_type.position, 1);
    }

    /// 追加した設定は、使わないかぎり送らない（古いサーバーへの要求を変えない）。
    #[test]
    fn omits_the_unused_rule_when_sending() {
        let create = serde_json::json!({ "title": "t", "status_id": UUID });
        let create: CreateTaskRequest = serde_json::from_value(create).expect("create");
        assert!(!create.require_all_assignees_done);
        let sent = serde_json::to_value(&create).expect("serialize create");
        assert!(sent.get("require_all_assignees_done").is_none());

        let update: UpdateTaskRequest =
            serde_json::from_value(serde_json::json!({})).expect("update");
        assert!(update.require_all_assignees_done.is_none());
        let sent = serde_json::to_value(&update).expect("serialize update");
        assert!(sent.get("require_all_assignees_done").is_none());
    }
}
