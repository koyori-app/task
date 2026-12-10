//! GitLab 連携の API の DTO。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GitlabAuthorizeQuery {
    /// 連携するインスタンス（許可の一覧に在るもの）
    pub instance_url: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GitlabAuthorizeUrlResponse {
    pub url: String,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GitlabCallbackQuery {
    pub state: String,
    #[serde(default)]
    pub code: Option<String>,
    /// 認可を拒否したときに GitLab が付ける理由（`access_denied` など）
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GitlabIntegrationResponse {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_url: Option<String>,
    /// 名前空間の全体（`group/subgroup`）。GitLab の API が返す `path_with_namespace` の表記
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, format = "date-time", nullable)]
    pub connected_at: Option<DateTime<Utc>>,
    /// 見ている本人が連携を変えられるか（連携・解除）
    pub can_manage: bool,
    /// 連携に使える（運用者が許した）インスタンスの URL
    pub instances: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GitlabProjectItem {
    /// GitLab のプロジェクトの数値 ID（接続の指定に使う）
    pub id: i64,
    /// 名前空間の全体（`group/subgroup`）
    pub owner: String,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GitlabProjectsResponse {
    pub projects: Vec<GitlabProjectItem>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GitlabConnectRequest {
    pub select_token: String,
    /// 一覧で選んだプロジェクトの数値 ID
    pub project_id: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GitlabDisconnectResponse {
    /// GitLab の Webhook を消せたか。`false` なら GitLab のプロジェクトの設定から手で消す
    pub webhook_removed: bool,
}

/// `GET /v1/gitlab/snippet` のクエリ。GitLab のパーマリンク
/// （`{project_url}/-/blob/{sha}/{path}#L{start}-{end}`）を分解した値。
/// 応答は GitHub と同じ `GithubSnippetResponse`。
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GitlabSnippetQuery {
    /// `/-/blob/` の前の全体（インスタンスの URL・入れ子の名前空間・プロジェクト）。
    /// 許可の一覧に在るインスタンスの URL で割る
    pub project_url: String,
    /// 40 桁（SHA-1）か 64 桁（SHA-256）のコミット SHA（ブランチ名・短縮 SHA は受けない）
    pub sha: String,
    /// リポジトリ直下からのファイルのパス
    pub path: String,
    /// 抜粋の最初の行（1 始まり）
    pub start: u32,
    /// 抜粋の最後の行。省くと `start` の 1 行だけ
    #[serde(default)]
    pub end: Option<u32>,
}
