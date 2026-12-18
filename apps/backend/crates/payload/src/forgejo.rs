//! Forgejo 連携の API の DTO。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ForgejoAuthorizeQuery {
    /// 連携するインスタンス（許可の一覧に在るもの）
    pub instance_url: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ForgejoAuthorizeUrlResponse {
    pub url: String,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ForgejoCallbackQuery {
    pub state: String,
    #[serde(default)]
    pub code: Option<String>,
    /// 認可を拒否したときに Forgejo が付ける理由（`access_denied` など）
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ForgejoIntegrationResponse {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_url: Option<String>,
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
pub struct ForgejoRepositoryItem {
    pub owner: String,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ForgejoRepositoriesResponse {
    pub repositories: Vec<ForgejoRepositoryItem>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ForgejoConnectRequest {
    pub select_token: String,
    pub repo_owner: String,
    pub repo_name: String,
}

/// `GET /v1/forgejo/snippet` のクエリ。Forgejo のパーマリンク
/// （`{host_url}/{owner}/{repo}/src/commit/{sha}/{path}#L{start}-L{end}`）を分解した値。
/// 応答は GitHub と同じ `GithubSnippetResponse`。
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ForgejoSnippetQuery {
    /// インスタンスの URL（サブパスを含む。許可の一覧に在るものだけを読む）
    pub host_url: String,
    pub owner: String,
    pub repo: String,
    /// 40 桁（SHA-1）のコミット SHA（ブランチ名・短縮 SHA・64 桁の SHA-256 は受けない）
    pub sha: String,
    /// リポジトリ直下からのファイルのパス
    pub path: String,
    /// 抜粋の最初の行（1 始まり）
    pub start: u32,
    /// 抜粋の最後の行。省くと `start` の 1 行だけ
    #[serde(default)]
    pub end: Option<u32>,
}
