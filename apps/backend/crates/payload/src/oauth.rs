use serde::{Deserialize, Serialize};
use validator::Validate;

#[derive(Debug, Deserialize)]
pub struct OAuthStartQuery {
    #[serde(default)]
    pub redirect_after: Option<String>,
    /// プロバイダーエラー時の戻り先（OAuth ボタンのあるページ）。未指定なら redirect_after にフォールバック。
    #[serde(default)]
    pub error_redirect_after: Option<String>,
    #[serde(default)]
    pub instance_url: Option<String>,
    /// `true` なら、ログイン済みの利用者が既に結んだ連携で本人確認する（再認証）。連携は足さない。
    #[serde(default)]
    pub reauth: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct OAuthCallbackQuery {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DisconnectQuery {
    #[serde(default)]
    pub instance_url: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OAuthConnectionItem {
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_url: Option<String>,
    /// プロバイダー上のユーザー名（GitHub / GitLab の login、Discord のユーザー名。小文字で控えている）。
    /// レビュー画面が「自分が作成した PR」を PR の作成者と突き合わせて見分けるのに使う
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_login: Option<String>,
    pub connected_at: String,
    /// ログイン手段に数える連携か。PR 承認用の GitHub（`github_app`）と Discord（`discord`）は連携専用なので `false`。
    /// プロバイダー一覧の `sign_in` と違い、その設定が外れた後の連携でも判定できる
    pub sign_in: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OAuthConnectionsResponse {
    pub connections: Vec<OAuthConnectionItem>,
}

/// 開始できる入口 1 つ。self-hosted のプロバイダーは、許した instance ごとに 1 件になる。
#[derive(Serialize, utoipa::ToSchema)]
pub struct OAuthProviderItem {
    /// プロバイダー slug（github | gitlab | gitlab_selfhosted | forgejo | google | oidc | github_app | discord）
    pub provider: String,
    /// 連携一覧（`/oauth/connections`）でこのプロバイダーを指す識別子。
    /// 汎用 OIDC は現在設定中の issuer を含む `oidc:{issuer}` で、開始用 slug と一致しない
    pub connection_provider: String,
    /// 運用者が許した self-hosted の instance の URL。開始の `instance_url` にそのまま渡す。
    /// self-hosted（gitlab_selfhosted・forgejo）以外は `null`
    pub instance_url: Option<String>,
    /// 運用者が設定した instance の表示名（未設定なら URL から scheme を除いたもの）。
    /// self-hosted 以外は `null`
    pub display_name: Option<String>,
    /// サインインに使えるか。`false`（github_app・discord）はログイン中の利用者への連携専用で、
    /// サインイン画面には出さない
    pub sign_in: bool,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OAuthProvidersResponse {
    pub providers: Vec<OAuthProviderItem>,
}

#[derive(Validate, Debug, Deserialize, utoipa::ToSchema)]
pub struct SetPasswordRequest {
    #[schema(value_type = String, format = "password")]
    #[validate(length(min = 8))]
    pub password: String,
}
