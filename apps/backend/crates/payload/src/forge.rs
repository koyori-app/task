//! タスクに結ばれた PR / コミット / ブランチ（docs/dev/features/tasks/github-tasks/index.md の「API」）。

use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use entity::forge_pull_request_links::LinkSource;
use entity::forge_pull_request_roles::PullRequestRole;
use entity::forge_pull_requests::PullRequestState;
use entity::github_issue_links::IssueState;

use crate::or_unknown::{OrUnknown, described_schema};

/// `GET /tasks/{id}/forge`。3 配列は空でも必ず返す
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskForgeResponse {
    pub pull_requests: Vec<TaskForgePullRequest>,
    pub commits: Vec<TaskForgeCommit>,
    pub branches: Vec<TaskForgeBranch>,
    /// プロジェクトの現在の連携先。連携していなければ null（手動リンクの可否をこれで決める）
    pub repository: Option<TaskForgeRepository>,
    /// 取り込み元の Issue。Issue から取り込んでいない（または連携を解除した）タスクでは null
    pub issue: Option<TaskForgeIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskForgePullRequest {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// PR 行の持ち主（webhook を受けた連携のプロジェクト）。タスクのプロジェクトとは限らない。
    /// PR を主語にする口（`/projects/{project_id}/forge/pull-requests/...`）はこちらを使う
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    /// `github` / `gitlab` / `forgejo`
    pub host: String,
    pub host_url: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub number: i32,
    pub title: String,
    pub author_handle: String,
    #[schema(inline)]
    pub state: OrUnknown<PullRequestState>,
    /// ホスト上の PR の URL。組み立てずにそのまま使う
    pub html_url: String,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub merged_at: Option<DateTime<Utc>>,
    /// マージ時の副作用（タスク完了）を処理した時刻。`state = merged` で NULL なら未適用
    #[schema(value_type = Option<String>, format = "date-time")]
    pub merge_effects_processed_at: Option<DateTime<Utc>>,
    /// PR のコミット一覧を読み切れているか
    pub commits_complete: bool,
    /// このタスクを参照している箇所。昇順
    #[schema(inline)]
    pub sources: Vec<OrUnknown<LinkSource>>,
    /// どれかの参照元がクローズキーワード付きか
    pub closes: bool,
    /// このタスクに対する役割。`implementation`（このタスクを実装する PR）/ `mention`（触れているだけ）。
    /// 手で入れ替えていればその値、無ければ題とリンクから決めた値
    #[schema(schema_with = role_schema)]
    pub role: OrUnknown<PullRequestRole>,
    /// head のブランチ名。この列を足す前に受けた PR は、次の PR イベントまで null
    pub head_branch: Option<String>,
    /// マージを塞いでいるレビュー指摘（High / Medium の open / fixing / help_wanted / fixed）の件数。
    /// レビューの無い PR、タスクと別プロジェクトの PR 行、`read:review` を持たない PAT では null
    pub unresolved: Option<i64>,
}

/// コミットやブランチの側から見た PR（行の中に出すだけの最小の項目）
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskForgePullRequestRef {
    pub number: i32,
    #[schema(inline)]
    pub state: OrUnknown<PullRequestState>,
    pub html_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskForgeCommit {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub host: String,
    pub host_url: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub sha: String,
    /// メッセージの先頭行
    pub message: String,
    /// メッセージの 2 行目以降（前後の空白を除く）。無ければ空文字列
    pub body: String,
    /// ホスト上のアカウント名。解決できなければ空文字列
    pub author_handle: String,
    /// git の author 名
    pub author_name: String,
    #[schema(value_type = String, format = "date-time")]
    pub committed_at: DateTime<Utc>,
    pub html_url: String,
    /// このコミットを含む PR。番号の昇順
    pub pull_requests: Vec<TaskForgePullRequestRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskForgeBranch {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub host: String,
    pub host_url: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub branch: String,
    /// ホスト上のブランチの URL。組み立てずにそのまま使う
    pub html_url: String,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    /// 同じリポジトリでこのブランチを head にしている PR。番号の昇順
    pub pull_requests: Vec<TaskForgePullRequestRef>,
}

/// `PUT /tasks/{id}/forge/pull-requests/{pull_request_id}/role`
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SetTaskPullRequestRoleRequest {
    pub role: PullRequestRole,
}

/// `POST /tasks/{id}/forge/pull-requests`。リポジトリはプロジェクトの現在の連携先で決まるので受け取らない
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Validate)]
pub struct LinkTaskPullRequestRequest {
    #[validate(range(min = 1))]
    pub number: i32,
    /// マージしたらこのタスクを完了にする
    #[serde(default)]
    pub closes: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskForgeRepository {
    pub host: String,
    pub host_url: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub html_url: String,
}

/// タスクの取り込み元 Issue（`github_issue_links` の 1 行）
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskForgeIssue {
    /// Issue のリンク表は GitHub 専用なので常に `github`
    pub host: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub number: i32,
    /// サーバー側で組み立てた Issue の URL
    pub html_url: String,
    /// `open` / `closed` / `unknown`（同期で控えていない行）
    #[schema(schema_with = issue_state_schema)]
    pub state: OrUnknown<IssueState>,
    /// 最後に同期（取り込み・webhook の適用・書き戻し）した時刻。同期の時刻を控える前の行では null
    #[schema(value_type = Option<String>, format = "date-time")]
    pub last_synced_at: Option<DateTime<Utc>>,
    /// タスク側の変更が GitHub へまだ反映されていない
    pub pending_push: bool,
    /// タスク側の変更をホストが受け付けず、書き戻しをやめた時刻。書き戻しの成功か Issue の内容の取り込みで null に戻る
    #[schema(value_type = Option<String>, format = "date-time")]
    pub push_failed_at: Option<DateTime<Utc>>,
    /// 書き戻しをやめたときのホストの HTTP 状態コード。GitLab で同期の対象でなくなった Issue（機密など）は null
    pub push_failure_status: Option<i32>,
}

/// `role` の欄のスキーマ（説明は欄の doc と同じ文）。[`crate::or_unknown::described_schema`] を見よ。
fn role_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    described_schema::<PullRequestRole>(
        "このタスクに対する役割。`implementation`（このタスクを実装する PR）/ `mention`（触れているだけ）。\n手で入れ替えていればその値、無ければ題とリンクから決めた値",
    )
}

/// `state` の欄のスキーマ（説明は欄の doc と同じ文）。[`crate::or_unknown::described_schema`] を見よ。
fn issue_state_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    described_schema::<IssueState>("`open` / `closed` / `unknown`（同期で控えていない行）")
}
