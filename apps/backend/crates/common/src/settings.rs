use std::collections::HashMap;

use config::{Config, Environment};
use serde::Deserialize;
use validator::Validate;

/// GitHub App 連携に必要な設定（`GITHUB_APP_ID` 等が揃っているときのみ有効）。
#[derive(Clone, Deserialize, Validate)]
pub struct GithubAppSettings {
    #[validate(length(min = 1, message = "github_app_id is required"))]
    pub github_app_id: String,
    #[validate(length(min = 1, message = "github_app_private_key is required"))]
    pub github_app_private_key: String,
    #[validate(length(min = 1, message = "github_app_webhook_secret is required"))]
    pub github_app_webhook_secret: String,
    #[validate(length(min = 1, message = "github_app_name is required"))]
    pub github_app_name: String,
    /// GitHub App の Client ID。インストール時のユーザー認可（`code` の交換）に使う。
    #[validate(length(min = 1, message = "github_app_client_id is required"))]
    pub github_app_client_id: String,
    /// GitHub App の Client secret。
    #[validate(length(min = 1, message = "github_app_client_secret is required"))]
    pub github_app_client_secret: String,
    #[validate(length(
        min = 32,
        message = "github_token_encryption_key must be at least 32 characters"
    ))]
    pub github_token_encryption_key: String,
    #[serde(default = "default_github_app_frontend_base_url")]
    pub github_app_frontend_base_url: String,
}

/// 運用者が許した Forgejo インスタンス 1 つ分の資格情報。
#[derive(Clone)]
pub struct ForgejoInstanceSettings {
    /// 正規化したインスタンスの URL（[`canonical_instance_url`]）。パスを持てる
    pub url: String,
    /// 画面に出す名前（`OAUTH_FORGEJO_INSTANCE_NAMES`。未設定なら [`default_instance_name`]）
    pub name: String,
    /// このインスタンスに登録した OAuth2 アプリ
    pub client_id: String,
    pub client_secret: String,
    /// 同期・要約コメント・Issue の書き戻しに使う Bot アカウントのアクセストークン
    pub bot_token: String,
}

// 資格情報を出さない
impl std::fmt::Debug for ForgejoInstanceSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgejoInstanceSettings")
            .field("url", &self.url)
            .field("name", &self.name)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// Forgejo 連携。許可したインスタンスが 1 つも無ければ [`Settings::forgejo`] は `None`。
#[derive(Clone)]
pub struct ForgejoSettings {
    pub instances: Vec<ForgejoInstanceSettings>,
    /// Webhook の秘密鍵と選択トークン内の利用者のトークンを暗号化する鍵材料
    pub token_encryption_key: String,
    /// 連携の callback から戻す frontend のベース URL
    pub frontend_base_url: String,
    /// Forgejo に登録する hook の宛先
    pub webhook_url: String,
}

impl std::fmt::Debug for ForgejoSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForgejoSettings")
            .field("instances", &self.instances)
            .field("frontend_base_url", &self.frontend_base_url)
            .field("webhook_url", &self.webhook_url)
            .finish_non_exhaustive()
    }
}

impl ForgejoSettings {
    /// 許可の一覧に在るインスタンス。`raw` は正規化してから完全一致で突き合わせる
    pub fn instance(&self, raw: &str) -> Option<&ForgejoInstanceSettings> {
        let url = canonical_instance_url(raw).ok()?;
        self.instances.iter().find(|instance| instance.url == url)
    }
}

/// 運用者が許した GitLab インスタンス 1 つ分の資格情報（連携用）。
///
/// ログインの `OAUTH_GITLAB_SELFHOSTED_*` とは別の設定で、持ち主も範囲も違う
/// （連携は利用者の認可で project の管理権を確かめ、bot の token で同期する）。
#[derive(Clone)]
pub struct GitlabInstanceSettings {
    /// 正規化したインスタンスの URL（[`canonical_instance_url`]）。https だけで、パスを持てる
    pub url: String,
    /// このインスタンスに登録した連携用の OAuth アプリ
    pub client_id: String,
    pub client_secret: String,
    /// 同期・要約・Issue の書き込みに使う bot のアクセストークン
    pub bot_token: String,
}

// 資格情報と token を出さない
impl std::fmt::Debug for GitlabInstanceSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabInstanceSettings")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// GitLab 連携の設定。許したインスタンスが 1 つも無ければ [`Settings::gitlab`] は `None`。
#[derive(Clone)]
pub struct GitlabIntegrationSettings {
    pub instances: Vec<GitlabInstanceSettings>,
    /// Webhook の署名の token と、選択トークン内の利用者のトークンを暗号化する鍵材料
    pub token_encryption_key: String,
    /// 連携の callback から戻す frontend のベース URL
    pub frontend_base_url: String,
    /// GitLab に登録する hook の宛先の基。連携ごとの宛先は `{base}/{integration_id}`
    pub webhook_base_url: String,
}

impl std::fmt::Debug for GitlabIntegrationSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabIntegrationSettings")
            .field("instances", &self.instances)
            .field("frontend_base_url", &self.frontend_base_url)
            .field("webhook_base_url", &self.webhook_base_url)
            .finish_non_exhaustive()
    }
}

impl GitlabIntegrationSettings {
    /// 許可の一覧に在るインスタンス。`raw` は正規化してから完全一致で突き合わせる
    pub fn instance(&self, raw: &str) -> Option<&GitlabInstanceSettings> {
        let url = canonical_instance_url(raw).ok()?;
        self.instances.iter().find(|instance| instance.url == url)
    }

    /// 連携 1 件ぶんの Webhook の宛先（受け口は連携ごとの URL）
    pub fn webhook_url(&self, integration_id: impl std::fmt::Display) -> String {
        format!("{}/{integration_id}", self.webhook_base_url)
    }
}

#[derive(Clone, Deserialize, Validate)]
pub struct Settings {
    pub database_url: String,
    pub redis_url: String,
    pub sentry_dsn: Option<String>,
    /// Sentry のパフォーマンス計測でトランザクションを送る割合（0.0〜1.0）。
    /// 未設定・空なら 0.0（送らない）。値は [`Settings::traces_sample_rate`] で読む。
    #[serde(default, deserialize_with = "deserialize_optional_f32")]
    #[validate(range(
        min = 0.0,
        max = 1.0,
        message = "sentry_traces_sample_rate must be between 0.0 and 1.0"
    ))]
    pub sentry_traces_sample_rate: Option<f32>,
    /// 実行環境の名前（`RUST_ENV`。例: `production`）。Sentry の environment に渡す。
    pub rust_env: Option<String>,
    /// 公開の origin。[`load_settings`] が末尾の `/` を落とすので、CORS・CSRF・OAuth・MCP は
    /// ブラウザーが `Origin` に送る形と同じ文字列を読む。
    #[serde(default = "default_allow_origin")]
    #[validate(custom(
        function = "validate_allow_origin",
        message = "allow_origin must be an origin such as https://app.example.com (http or https, no path, query, credentials or default port)"
    ))]
    pub allow_origin: String,
    /// HTTP サーバーの bind アドレス（例: `127.0.0.1:3400`）
    #[serde(default = "default_listen_addr")]
    pub listen_addr: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_username: String,
    pub smtp_password: String,
    pub smtp_from: String,
    /// アプリのベース URL（必須。例: `https://app.example.com`）。
    /// メール認証リンク・パスワードリセットリンク等すべてのメール送信で使用する。
    /// 未設定・不正な値では起動しない。
    #[validate(length(min = 1, message = "email_verification_app_url is required"))]
    #[validate(custom(
        function = "validate_email_verification_app_url",
        message = "email_verification_app_url must be a valid http or https base URL"
    ))]
    pub email_verification_app_url: String,
    #[validate(range(
        min = 1,
        message = "verification_email_worker_concurrency must be >= 1"
    ))]
    #[serde(default = "default_verification_email_worker_concurrency")]
    pub verification_email_worker_concurrency: usize,
    /// パスワードリセットメール Apalis ワーカーの並列度
    #[validate(range(min = 1, message = "password_reset_worker_concurrency must be >= 1"))]
    #[serde(default = "default_password_reset_worker_concurrency")]
    pub password_reset_worker_concurrency: usize,
    /// GitHub Webhook Apalis ワーカーの並列度
    #[validate(range(min = 1, message = "github_webhook_worker_concurrency must be >= 1"))]
    #[serde(default = "default_github_webhook_worker_concurrency")]
    pub github_webhook_worker_concurrency: usize,
    /// 開発・テスト用に外部 Webhook の loopback 宛てを許可する（既定は拒否）。
    #[serde(default)]
    pub webhook_allow_loopback: bool,
    /// backend の手前で `X-Forwarded-For` に接続元を足すプロキシの段数（`TRUSTED_PROXY_HOPS`）。
    /// 0 はヘッダーを見ず TCP の接続元を使う。実際より大きくすると接続元を偽装できる。
    #[serde(default)]
    pub trusted_proxy_hops: u8,
    /// 利用者ごとの SSE（プロジェクトのイベントと共同編集）の同時接続の上限
    /// （`SSE_MAX_CONNECTIONS_PER_USER`、process ごと）。0 は上限なし。
    #[serde(default = "default_sse_max_connections_per_user")]
    pub sse_max_connections_per_user: usize,
    /// SSE の Redis の購読の接続へ PING を送る間隔の秒（`SSE_PUBSUB_PING_INTERVAL_SECS`）
    #[validate(range(min = 1, message = "sse_pubsub_ping_interval_secs must be >= 1"))]
    #[serde(default = "default_sse_pubsub_ping_interval_secs")]
    pub sse_pubsub_ping_interval_secs: u64,
    /// PING の応答を待つ秒（`SSE_PUBSUB_PING_TIMEOUT_SECS`）。超えたら切断として扱う
    #[validate(range(min = 1, message = "sse_pubsub_ping_timeout_secs must be >= 1"))]
    #[serde(default = "default_sse_pubsub_ping_timeout_secs")]
    pub sse_pubsub_ping_timeout_secs: u64,
    /// 登録済みメールアドレス通知（#26）Apalis ワーカーの並列度
    #[validate(range(
        min = 1,
        message = "already_registered_email_worker_concurrency must be >= 1"
    ))]
    #[serde(default = "default_already_registered_email_worker_concurrency")]
    pub already_registered_email_worker_concurrency: usize,
    /// 通知の保持日数。これより古い通知は日次ジョブが消す（メール送信待ちは残す）
    #[validate(range(min = 1, message = "notification_retention_days must be >= 1"))]
    #[serde(default = "default_notification_retention_days")]
    pub notification_retention_days: i64,
    /// PAT の HMAC-SHA256 署名に使う秘密鍵。起動時に必須。32バイト以上（256ビット）が必要。
    #[validate(length(
        min = 32,
        message = "PERSONAL_TOKEN_SECRET must be at least 32 characters"
    ))]
    pub personal_token_secret: String,
    /// リカバリーコード HMAC 用秘密鍵。PAT 秘密鍵とは分離。32 文字以上必須。
    #[validate(length(
        min = 32,
        message = "RECOVERY_CODE_SECRET must be at least 32 characters"
    ))]
    pub recovery_code_secret: String,
    /// TOTP シークレット暗号化用（AES-256-GCM）。UTF-8 で正確に 32 バイト必須。
    #[validate(custom(
        function = "validate_totp_encryption_key_bytes",
        message = "TOTP_ENCRYPTION_KEY must be exactly 32 bytes"
    ))]
    pub totp_encryption_key: String,
    /// otpauth URI の issuer（認証アプリ表示名）
    #[serde(default = "default_totp_issuer")]
    pub totp_issuer: String,
    /// 起動時に管理者昇格するユーザーのメールアドレス（管理者ゼロ時のみ有効）。
    pub bootstrap_admin_email: Option<String>,
    /// WebAuthn RP ID（省略時は `email_verification_app_url` のホスト名）
    pub webauthn_rp_id: Option<String>,
    /// 再認証の有効期間（秒）。パスキーの追加と削除は、直近のこの秒数の内に本人確認をしていることを求める。
    #[serde(default = "default_reauth_window_secs")]
    pub reauth_window_secs: u64,
    /// MCP の OAuth で受けるクライアントの `client_id`（URL）の許可リスト。環境変数
    /// `OAUTH_ALLOWED_CLIENT_IDS` の生の値（カンマ区切り）。読み方は
    /// [`Settings::oauth_allowed_clients`] の 1 箇所に置く。
    #[serde(default)]
    pub oauth_allowed_client_ids: String,
    /// GitHub App 連携。`GITHUB_APP_ID` 未設定時は `None`（他機能は起動可能）。
    #[serde(default, skip_deserializing)]
    pub github_app: Option<GithubAppSettings>,
    /// Forgejo 連携。`OAUTH_FORGEJO_INSTANCE_URLS` が空なら `None`（他機能は起動可能）。
    #[serde(default, skip_deserializing)]
    pub forgejo: Option<ForgejoSettings>,
    /// GitLab 連携。`GITLAB_INSTANCE_URLS` が空なら `None`（他機能は起動可能）。
    #[serde(default, skip_deserializing)]
    pub gitlab: Option<GitlabIntegrationSettings>,
}

/// `OAUTH_ALLOWED_CLIENT_IDS` が未設定・空のときに受ける `client_id`。
/// claude.ai のコネクタ、Claude Code、ChatGPT、Codex CLI、Hermes Agent（旧い URL、新しい URL）の順。
/// Hermes Agent は新しい版で URL を移した。旧い URL は、旧い版で済ませたログインを使い続ける時に使われる。
pub const DEFAULT_OAUTH_ALLOWED_CLIENT_IDS: [&str; 6] = [
    "https://claude.ai/oauth/mcp-oauth-client-metadata",
    "https://claude.ai/oauth/claude-code-client-metadata",
    "https://chatgpt.com/oauth/client.json",
    "https://chatgpt.com/oauth/codex/client.json",
    "https://nousresearch.github.io/hermes-agent/docs/oauth/client-metadata.json",
    "https://hermesagent.com/oauth/client-metadata.json",
];

/// MCP の OAuth で受けるクライアント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllowedClients {
    /// 任意の `client_id`（`*`）。
    Any,
    /// 完全一致で受ける `client_id`。空なら全部拒否する。
    List(Vec<String>),
}

impl AllowedClients {
    /// 完全一致の文字列比較。前方一致や正規化はしない。
    pub fn allows(&self, client_id: &str) -> bool {
        match self {
            AllowedClients::Any => true,
            AllowedClients::List(list) => list.iter().any(|allowed| allowed == client_id),
        }
    }
}

impl Settings {
    /// `oauth_allowed_client_ids` の読み方。
    ///
    /// - 未設定・空文字・空白だけ: 既定の 6 つ。本番の compose は未設定の変数を空文字で渡すので、
    ///   空を「全部拒否」とは読まない
    /// - `*` 1 つだけ: 任意の `client_id`
    /// - `none` 1 つだけ: 全部拒否
    /// - それ以外: カンマで割り、前後の空白と空の要素を落とした一覧。`*` や `none` がほかの値と
    ///   混ざっていたら、ただの文字列として扱う（どの URL とも一致しない）
    pub fn oauth_allowed_clients(&self) -> AllowedClients {
        let items: Vec<&str> = self
            .oauth_allowed_client_ids
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .collect();
        match items.as_slice() {
            [] => AllowedClients::List(
                DEFAULT_OAUTH_ALLOWED_CLIENT_IDS
                    .iter()
                    .map(|id| (*id).to_string())
                    .collect(),
            ),
            ["*"] => AllowedClients::Any,
            ["none"] => AllowedClients::List(Vec::new()),
            items => AllowedClients::List(items.iter().map(|id| (*id).to_string()).collect()),
        }
    }

    /// 公開の origin（`allow_origin` から末尾の `/` を落としたもの）。MCP の OAuth の issuer と
    /// 各エンドポイントの URL を作るのに使う。
    pub fn public_origin(&self) -> String {
        self.allow_origin.trim_end_matches('/').to_string()
    }

    pub fn traces_sample_rate(&self) -> f32 {
        self.sentry_traces_sample_rate.unwrap_or(0.0)
    }

    pub fn github_app_enabled(&self) -> bool {
        self.github_app.is_some()
    }

    pub fn require_github_app(&self) -> Result<&GithubAppSettings, crate::error::AppError> {
        self.github_app
            .as_ref()
            .ok_or(crate::error::AppError::FeatureDisabled)
    }

    pub fn forgejo_enabled(&self) -> bool {
        self.forgejo.is_some()
    }

    pub fn require_forgejo(&self) -> Result<&ForgejoSettings, crate::error::AppError> {
        self.forgejo
            .as_ref()
            .ok_or(crate::error::AppError::NotFound)
    }

    /// Issue の同期を動かせるホストが 1 つでもあるか
    pub fn any_forge_issue_sync_enabled(&self) -> bool {
        self.github_app.is_some() || self.forgejo.is_some() || self.gitlab.is_some()
    }

    pub fn gitlab_enabled(&self) -> bool {
        self.gitlab.is_some()
    }

    /// GitLab 連携の設定。無ければ 404（画面はカードを出さない）
    pub fn require_gitlab(&self) -> Result<&GitlabIntegrationSettings, crate::error::AppError> {
        self.gitlab.as_ref().ok_or(crate::error::AppError::NotFound)
    }
}

/// docker-compose の `${VAR:-}` は未設定を空文字で渡すので、空は未設定として読む。
fn deserialize_optional_f32<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => value.parse().map(Some).map_err(serde::de::Error::custom),
    }
}

fn default_github_app_frontend_base_url() -> String {
    String::new()
}

fn default_reauth_window_secs() -> u64 {
    300
}

fn default_totp_issuer() -> String {
    "TaskApp".to_string()
}

fn default_verification_email_worker_concurrency() -> usize {
    1
}

fn default_password_reset_worker_concurrency() -> usize {
    1
}

fn default_github_webhook_worker_concurrency() -> usize {
    1
}

fn default_already_registered_email_worker_concurrency() -> usize {
    1
}

fn default_notification_retention_days() -> i64 {
    90
}

fn default_allow_origin() -> String {
    "http://localhost:3000".to_string()
}

fn default_sse_max_connections_per_user() -> usize {
    32
}

fn default_sse_pubsub_ping_interval_secs() -> u64 {
    30
}

fn default_sse_pubsub_ping_timeout_secs() -> u64 {
    10
}

fn default_listen_addr() -> String {
    "0.0.0.0:3400".to_string()
}

/// AES-256 鍵素材は 32 バイト固定（マルチバイト文字の文字数ではなくバイト長で検証）。
fn validate_totp_encryption_key_bytes(raw: &str) -> Result<(), validator::ValidationError> {
    if raw.len() == 32 {
        Ok(())
    } else {
        Err(validator::ValidationError::new("totp_key_bytes"))
    }
}

fn github_app_enabled_from_env() -> bool {
    std::env::var("GITHUB_APP_ID")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

/// 環境変数から GitHub App 設定を読み込む（未設定時は `None`）。
fn load_github_app_settings(config: &Config) -> Result<Option<GithubAppSettings>, anyhow::Error> {
    if !github_app_enabled_from_env() {
        return Ok(None);
    }

    let mut gh: GithubAppSettings = config
        .clone()
        .try_deserialize()
        .map_err(|e| anyhow::anyhow!("failed to deserialize github app settings: {e}"))?;

    gh.github_app_private_key = gh.github_app_private_key.replace("\\n", "\n");

    if gh.github_app_frontend_base_url.is_empty() {
        gh.github_app_frontend_base_url =
            config
                .get_string("email_verification_app_url")
                .map_err(|e| {
                    anyhow::anyhow!(
                        "failed to read email_verification_app_url for github redirect: {e}"
                    )
                })?;
    }

    gh.validate()
        .map_err(|e| anyhow::anyhow!("invalid github app settings: {e}"))?;

    Ok(Some(gh))
}

/// 連携用の GitLab の URL を正規化する。ログインの側（[`canonical_instance_url`] だけ）は
/// http も通すが、連携は bot の token・OAuth の資格・Webhook の秘密を送るので https だけを許す。
pub fn canonical_gitlab_instance_url(raw: &str) -> Result<String, anyhow::Error> {
    let url = canonical_instance_url(raw)?;
    if !url.starts_with("https://") {
        anyhow::bail!("GitLab instance URL must use https: {url}");
    }
    Ok(url)
}

/// `GITLAB_*` の生の値。
#[derive(Default)]
pub struct GitlabEnv<'a> {
    pub instance_urls: Option<&'a str>,
    pub client_id: Option<&'a str>,
    pub client_secret: Option<&'a str>,
    pub instance_credentials: Option<&'a str>,
    pub bot_token: Option<&'a str>,
    pub instance_bot_tokens: Option<&'a str>,
}

/// GitLab の許可の一覧と、インスタンスごとの資格情報を組む。
///
/// OAuth アプリと bot の token は、共通の既定（`GITLAB_CLIENT_ID` / `_SECRET`、
/// `GITLAB_BOT_TOKEN`）を、URL ごとの JSON（`GITLAB_INSTANCE_CREDENTIALS`、
/// `GITLAB_INSTANCE_BOT_TOKENS`）で上書きできる。gitlab.com も一覧の一つで、特別扱いしない。
/// http の URL・どちらかが欠けたインスタンス・一覧に無いインスタンスの上書きは、
/// 設定の誤りとして起動を止める。誤りの文に資格情報と token は入れない。
pub fn parse_gitlab_instances(
    env: &GitlabEnv<'_>,
) -> Result<Vec<GitlabInstanceSettings>, anyhow::Error> {
    let mut credentials: HashMap<String, ClientCredentials> = parse_instance_overrides(
        "GITLAB_INSTANCE_CREDENTIALS",
        env.instance_credentials,
        canonical_gitlab_instance_url,
    )?;
    let mut bot_tokens: HashMap<String, String> = parse_instance_overrides(
        "GITLAB_INSTANCE_BOT_TOKENS",
        env.instance_bot_tokens,
        canonical_gitlab_instance_url,
    )?;
    let shared_credentials = env.client_id.zip(env.client_secret);

    let mut instances: Vec<GitlabInstanceSettings> = Vec::new();
    for raw in env
        .instance_urls
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let url = canonical_gitlab_instance_url(raw)?;
        if instances.iter().any(|instance| instance.url == url) {
            continue;
        }
        let (client_id, client_secret) = match credentials.remove(&url) {
            Some(c) => (c.client_id, c.client_secret),
            None => shared_credentials
                .map(|(id, secret)| (id.to_string(), secret.to_string()))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "no OAuth client credentials for GitLab instance {url}: set GITLAB_CLIENT_ID/SECRET or GITLAB_INSTANCE_CREDENTIALS"
                    )
                })?,
        };
        if client_id.trim().is_empty() || client_secret.trim().is_empty() {
            anyhow::bail!("empty OAuth client credentials for GitLab instance {url}");
        }
        let bot_token = bot_tokens
            .remove(&url)
            .or_else(|| env.bot_token.map(str::to_string))
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no bot token for GitLab instance {url}: set GITLAB_BOT_TOKEN or GITLAB_INSTANCE_BOT_TOKENS"
                )
            })?;
        instances.push(GitlabInstanceSettings {
            url,
            client_id,
            client_secret,
            bot_token,
        });
    }

    if let Some(url) = credentials.keys().chain(bot_tokens.keys()).next() {
        anyhow::bail!("GitLab instance {url} has credentials but is not in GITLAB_INSTANCE_URLS");
    }
    Ok(instances)
}

/// 環境変数から GitLab 連携の設定を読む。許したインスタンスが無ければ `None`。
fn load_gitlab_settings(
    settings: &Settings,
) -> Result<Option<GitlabIntegrationSettings>, anyhow::Error> {
    let instance_urls = env_var("GITLAB_INSTANCE_URLS");
    let client_id = env_var("GITLAB_CLIENT_ID");
    let client_secret = env_var("GITLAB_CLIENT_SECRET");
    let instance_credentials = env_var("GITLAB_INSTANCE_CREDENTIALS");
    let bot_token = env_var("GITLAB_BOT_TOKEN");
    let instance_bot_tokens = env_var("GITLAB_INSTANCE_BOT_TOKENS");
    let instances = parse_gitlab_instances(&GitlabEnv {
        instance_urls: instance_urls.as_deref(),
        client_id: client_id.as_deref(),
        client_secret: client_secret.as_deref(),
        instance_credentials: instance_credentials.as_deref(),
        bot_token: bot_token.as_deref(),
        instance_bot_tokens: instance_bot_tokens.as_deref(),
    })?;
    if instances.is_empty() {
        return Ok(None);
    }
    let token_encryption_key = env_var("GITLAB_TOKEN_ENCRYPTION_KEY")
        .or_else(|| env_var("OAUTH_ENCRYPTION_KEY"))
        .unwrap_or_default();
    if token_encryption_key.len() < 32 {
        anyhow::bail!(
            "GITLAB_TOKEN_ENCRYPTION_KEY (or OAUTH_ENCRYPTION_KEY) must be at least 32 characters when GitLab is enabled"
        );
    }
    let webhook_base_url = env_var("GITLAB_WEBHOOK_BASE_URL")
        .unwrap_or_else(|| format!("{}/api/v1/gitlab/webhook", settings.public_origin()))
        .trim_end_matches('/')
        .to_string();
    Ok(Some(GitlabIntegrationSettings {
        instances,
        token_encryption_key,
        frontend_base_url: settings
            .email_verification_app_url
            .trim_end_matches('/')
            .to_string(),
        webhook_base_url,
    }))
}

pub fn load_settings() -> Result<Settings, anyhow::Error> {
    dotenvy::dotenv().ok();
    let config = Config::builder()
        .add_source(Environment::default())
        .build()?;

    let github_app = load_github_app_settings(&config)?;

    let mut settings: Settings = config
        .try_deserialize()
        .map_err(|e| anyhow::anyhow!("failed to deserialize settings: {e}"))?;

    // GitLab・Forgejo の Webhook の既定 URL もこの値から作るので、先に揃える
    settings.allow_origin = normalized_origin(&settings.allow_origin);
    settings.github_app = github_app;
    settings.forgejo = load_forgejo_settings(&settings)?;
    settings.gitlab = load_gitlab_settings(&settings)?;

    settings
        .validate()
        .map_err(|e| anyhow::anyhow!("invalid settings: {e}"))?;

    Ok(settings)
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// インスタンスの URL を比べられる形に揃える。
///
/// scheme と host を小文字にし、既定の port（https の 443・http の 80）と末尾の `/` を落とす。
/// パスは残す（`https://example.org/git`）。資格情報・query・fragment を含む URL は受けない。
/// 許可の一覧と、利用者が渡す URL の両方をこれに通してから突き合わせる。
pub fn canonical_instance_url(raw: &str) -> Result<String, anyhow::Error> {
    let parsed = url::Url::parse(raw.trim())?;
    let scheme = parsed.scheme();
    if scheme != "https" && scheme != "http" {
        anyhow::bail!("instance URL must use https or http");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        anyhow::bail!("instance URL must not include credentials");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        anyhow::bail!("instance URL must not include a query or fragment");
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("instance URL must include a host"))?
        .to_ascii_lowercase();
    // url crate は scheme の既定の port を None にする
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    let path = parsed.path().trim_end_matches('/');
    Ok(format!("{scheme}://{host}{port}{path}"))
}

/// 表示名を設定していないインスタンスの名前。正規化した URL から scheme を除いたもの。
pub fn default_instance_name(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .to_string()
}

/// JSON の object を、重なった鍵も落とさずに書いた順で読む。
struct JsonEntries(Vec<(String, String)>);

impl<'de> Deserialize<'de> for JsonEntries {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> serde::de::Visitor<'de> for Entries {
            type Value = JsonEntries;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object of strings")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<JsonEntries, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(JsonEntries(entries))
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

/// インスタンスの表示名（URL を鍵にした JSON）を、正規化した URL を鍵にして読む。
/// 空の名前と、同じ URL を指す 2 つ目の鍵は設定の誤りとして返す。
pub fn parse_instance_names(
    env_name: &str,
    raw: Option<&str>,
) -> Result<HashMap<String, String>, anyhow::Error> {
    let Some(raw) = raw else {
        return Ok(HashMap::new());
    };
    let JsonEntries(entries) = serde_json::from_str(raw).map_err(|_| {
        anyhow::anyhow!("{env_name} must be a JSON object of instance URL to display name")
    })?;
    let mut names = HashMap::new();
    for (url, name) in entries {
        let url = canonical_instance_url(&url)?;
        let name = name.trim();
        if name.is_empty() {
            anyhow::bail!("{env_name}: name for {url} must not be empty");
        }
        if names.insert(url.clone(), name.to_string()).is_some() {
            anyhow::bail!("{env_name} lists {url} more than once");
        }
    }
    Ok(names)
}

#[derive(Deserialize)]
struct ClientCredentials {
    client_id: String,
    client_secret: String,
}

/// URL をキーにした JSON の上書きを、`canonical` で正規化した URL のキーで読む。
/// 資格情報を含みうるので、serde の誤り（入力の一部を含みうる）は出さない
fn parse_instance_overrides<T: serde::de::DeserializeOwned>(
    name: &str,
    raw: Option<&str>,
    canonical: fn(&str) -> Result<String, anyhow::Error>,
) -> Result<HashMap<String, T>, anyhow::Error> {
    let Some(raw) = raw else {
        return Ok(HashMap::new());
    };
    let parsed: HashMap<String, T> = serde_json::from_str(raw)
        .map_err(|_| anyhow::anyhow!("{name} must be a JSON object keyed by instance URL"))?;
    parsed
        .into_iter()
        .map(|(url, value)| Ok((canonical(&url)?, value)))
        .collect()
}

/// `OAUTH_FORGEJO_*` と `FORGEJO_*` の生の値。
#[derive(Default)]
pub struct ForgejoEnv<'a> {
    pub instance_urls: Option<&'a str>,
    pub instance_names: Option<&'a str>,
    pub client_id: Option<&'a str>,
    pub client_secret: Option<&'a str>,
    pub instance_credentials: Option<&'a str>,
    pub bot_token: Option<&'a str>,
    pub instance_bot_tokens: Option<&'a str>,
}

/// Forgejo の許可の一覧と、インスタンスごとの資格情報を組む。
///
/// OAuth2 アプリと Bot トークンは、共通の既定（`OAUTH_FORGEJO_CLIENT_ID` / `_SECRET`、
/// `FORGEJO_BOT_TOKEN`）を、URL ごとの JSON（`OAUTH_FORGEJO_INSTANCE_CREDENTIALS`、
/// `FORGEJO_INSTANCE_BOT_TOKENS`）で上書きできる。どちらかが欠けたインスタンスや、
/// 一覧に無いインスタンスの上書きは設定の誤りとして起動を止める。
/// 表示名（`OAUTH_FORGEJO_INSTANCE_NAMES`）も URL ごとの JSON で、空の名前・重なった URL・一覧に無い URL は止める。
pub fn parse_forgejo_instances(
    env: &ForgejoEnv<'_>,
) -> Result<Vec<ForgejoInstanceSettings>, anyhow::Error> {
    let mut credentials: HashMap<String, ClientCredentials> = parse_instance_overrides(
        "OAUTH_FORGEJO_INSTANCE_CREDENTIALS",
        env.instance_credentials,
        canonical_instance_url,
    )?;
    let mut bot_tokens: HashMap<String, String> = parse_instance_overrides(
        "FORGEJO_INSTANCE_BOT_TOKENS",
        env.instance_bot_tokens,
        canonical_instance_url,
    )?;
    let mut names = parse_instance_names("OAUTH_FORGEJO_INSTANCE_NAMES", env.instance_names)?;
    let shared_credentials = env.client_id.zip(env.client_secret);

    let mut instances: Vec<ForgejoInstanceSettings> = Vec::new();
    for raw in env
        .instance_urls
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let url = canonical_instance_url(raw)?;
        if instances.iter().any(|instance| instance.url == url) {
            continue;
        }
        let (client_id, client_secret) = match credentials.remove(&url) {
            Some(c) => (c.client_id, c.client_secret),
            None => shared_credentials
                .map(|(id, secret)| (id.to_string(), secret.to_string()))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "no OAuth client credentials for Forgejo instance {url}: set OAUTH_FORGEJO_CLIENT_ID/SECRET or OAUTH_FORGEJO_INSTANCE_CREDENTIALS"
                    )
                })?,
        };
        let bot_token = bot_tokens
            .remove(&url)
            .or_else(|| env.bot_token.map(str::to_string))
            .filter(|token| !token.trim().is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no bot token for Forgejo instance {url}: set FORGEJO_BOT_TOKEN or FORGEJO_INSTANCE_BOT_TOKENS"
                )
            })?;
        let name = names
            .remove(&url)
            .unwrap_or_else(|| default_instance_name(&url));
        instances.push(ForgejoInstanceSettings {
            url,
            name,
            client_id,
            client_secret,
            bot_token,
        });
    }

    if let Some(url) = credentials.keys().chain(bot_tokens.keys()).next() {
        anyhow::bail!(
            "Forgejo instance {url} has credentials but is not in OAUTH_FORGEJO_INSTANCE_URLS"
        );
    }
    if let Some(url) = names.keys().next() {
        anyhow::bail!(
            "OAUTH_FORGEJO_INSTANCE_NAMES lists {url}, which is not in OAUTH_FORGEJO_INSTANCE_URLS"
        );
    }
    Ok(instances)
}

/// 環境変数から Forgejo 連携の設定を読む。許可したインスタンスが無ければ `None`。
fn load_forgejo_settings(settings: &Settings) -> Result<Option<ForgejoSettings>, anyhow::Error> {
    let instance_urls = env_var("OAUTH_FORGEJO_INSTANCE_URLS");
    let instance_names = env_var("OAUTH_FORGEJO_INSTANCE_NAMES");
    let client_id = env_var("OAUTH_FORGEJO_CLIENT_ID");
    let client_secret = env_var("OAUTH_FORGEJO_CLIENT_SECRET");
    let instance_credentials = env_var("OAUTH_FORGEJO_INSTANCE_CREDENTIALS");
    let bot_token = env_var("FORGEJO_BOT_TOKEN");
    let instance_bot_tokens = env_var("FORGEJO_INSTANCE_BOT_TOKENS");
    let instances = parse_forgejo_instances(&ForgejoEnv {
        instance_urls: instance_urls.as_deref(),
        instance_names: instance_names.as_deref(),
        client_id: client_id.as_deref(),
        client_secret: client_secret.as_deref(),
        instance_credentials: instance_credentials.as_deref(),
        bot_token: bot_token.as_deref(),
        instance_bot_tokens: instance_bot_tokens.as_deref(),
    })?;
    if instances.is_empty() {
        return Ok(None);
    }
    let token_encryption_key = env_var("FORGEJO_TOKEN_ENCRYPTION_KEY")
        .or_else(|| env_var("OAUTH_ENCRYPTION_KEY"))
        .unwrap_or_default();
    if token_encryption_key.len() < 32 {
        anyhow::bail!(
            "FORGEJO_TOKEN_ENCRYPTION_KEY (or OAUTH_ENCRYPTION_KEY) must be at least 32 characters when Forgejo is enabled"
        );
    }
    let webhook_url = env_var("FORGEJO_WEBHOOK_URL")
        .unwrap_or_else(|| format!("{}/api/v1/forgejo/webhook", settings.public_origin()));
    Ok(Some(ForgejoSettings {
        instances,
        token_encryption_key,
        frontend_base_url: settings
            .email_verification_app_url
            .trim_end_matches('/')
            .to_string(),
        webhook_url,
    }))
}

/// 前後の空白と末尾の `/` を落とす。
fn normalized_origin(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// `scheme://host[:port]` だけを通す。直列化した origin と比べるので、パス・クエリ・
/// 資格情報・既定のポート・大文字の host もここで落ちる。
fn validate_allow_origin(raw: &str) -> Result<(), validator::ValidationError> {
    let parsed = url::Url::parse(raw).map_err(|_| validator::ValidationError::new("url"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(validator::ValidationError::new("http_or_https"));
    }
    if parsed.origin().ascii_serialization() != raw {
        return Err(validator::ValidationError::new("origin_only"));
    }
    Ok(())
}

/// 絶対 URL の http(s) ベースのみ許可（`http:/host` のような scheme 直後1スラッシュは拒否）。
fn validate_email_verification_app_url(raw: &str) -> Result<(), validator::ValidationError> {
    let url = raw.trim();
    if url.is_empty() {
        return Err(validator::ValidationError::new("required"));
    }

    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(validator::ValidationError::new("http_or_https"));
    }

    let parsed = url::Url::parse(url).map_err(|_| validator::ValidationError::new("url"))?;

    if parsed.cannot_be_a_base() {
        return Err(validator::ValidationError::new("not_absolute"));
    }

    let Some(host) = parsed.host_str() else {
        return Err(validator::ValidationError::new("host"));
    };

    if host.is_empty() {
        return Err(validator::ValidationError::new("host"));
    }

    let after_scheme = url
        .strip_prefix(parsed.scheme())
        .and_then(|s| s.strip_prefix(':'))
        .unwrap_or("");
    if !after_scheme.starts_with("//") {
        return Err(validator::ValidationError::new("authority"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_settings(email_url: &str) -> Settings {
        Settings {
            database_url: String::new(),
            redis_url: String::new(),
            sentry_dsn: None,
            sentry_traces_sample_rate: None,
            rust_env: None,
            allow_origin: "http://localhost:3000".into(),
            listen_addr: default_listen_addr(),
            smtp_host: String::new(),
            smtp_port: 0,
            smtp_username: String::new(),
            smtp_password: String::new(),
            smtp_from: String::new(),
            email_verification_app_url: email_url.to_string(),
            verification_email_worker_concurrency: 1,
            password_reset_worker_concurrency: 1,
            github_webhook_worker_concurrency: 1,
            webhook_allow_loopback: false,
            trusted_proxy_hops: 0,
            sse_max_connections_per_user: default_sse_max_connections_per_user(),
            sse_pubsub_ping_interval_secs: default_sse_pubsub_ping_interval_secs(),
            sse_pubsub_ping_timeout_secs: default_sse_pubsub_ping_timeout_secs(),
            already_registered_email_worker_concurrency: 1,
            notification_retention_days: 90,
            personal_token_secret: "a".repeat(32),
            recovery_code_secret: "c".repeat(32),
            totp_encryption_key: "b".repeat(32),
            totp_issuer: "TaskApp".to_string(),
            bootstrap_admin_email: None,
            webauthn_rp_id: None,
            reauth_window_secs: 300,
            oauth_allowed_client_ids: String::new(),
            github_app: Some(test_github_app_settings()),
            forgejo: None,
            gitlab: None,
        }
    }

    fn allowed(raw: &str) -> AllowedClients {
        let mut settings = base_settings("http://localhost:3000");
        settings.oauth_allowed_client_ids = raw.to_string();
        settings.oauth_allowed_clients()
    }

    fn list(items: &[&str]) -> AllowedClients {
        AllowedClients::List(items.iter().map(|item| (*item).to_string()).collect())
    }

    #[test]
    fn oauth_allowed_clients_defaults_to_the_known_clients() {
        let defaults = list(&[
            "https://claude.ai/oauth/mcp-oauth-client-metadata",
            "https://claude.ai/oauth/claude-code-client-metadata",
            "https://chatgpt.com/oauth/client.json",
            "https://chatgpt.com/oauth/codex/client.json",
            "https://nousresearch.github.io/hermes-agent/docs/oauth/client-metadata.json",
            "https://hermesagent.com/oauth/client-metadata.json",
        ]);
        for raw in ["", " ", "  \t ", ",", " , ,"] {
            assert_eq!(allowed(raw), defaults, "{raw:?}");
        }
        for id in DEFAULT_OAUTH_ALLOWED_CLIENT_IDS {
            assert!(defaults.allows(id), "{id}");
        }
        // 完全一致だけ。callback ID 付きの URL と末尾の `/` は通さない
        assert!(!defaults.allows("https://chatgpt.com/oauth/abc123/client.json"));
        assert!(!defaults.allows("https://chatgpt.com/oauth/client.json/"));
        assert!(!defaults.allows("https://claude.ai/oauth/"));
    }

    #[test]
    fn oauth_allowed_clients_reads_an_explicit_list() {
        // 1 件だけ書けばその 1 件。既定の 6 つは入らない
        let one = allowed("https://x.example/c.json");
        assert_eq!(one, list(&["https://x.example/c.json"]));
        assert!(!one.allows(DEFAULT_OAUTH_ALLOWED_CLIENT_IDS[0]));
        assert_eq!(allowed("a, ,b,"), list(&["a", "b"]));
        assert_eq!(allowed(" a ,b "), list(&["a", "b"]));
    }

    #[test]
    fn oauth_allowed_clients_reads_the_wildcard_and_none() {
        assert_eq!(allowed("*"), AllowedClients::Any);
        assert_eq!(allowed(" * "), AllowedClients::Any);
        assert!(allowed("*").allows("https://anything.example/c.json"));
        assert_eq!(allowed("none"), list(&[]));
        assert!(!allowed("none").allows(DEFAULT_OAUTH_ALLOWED_CLIENT_IDS[0]));
        // ほかの値と混ざった `*` と `none` は、ただの文字列
        let mixed = allowed("*,https://x.example/c.json");
        assert_eq!(mixed, list(&["*", "https://x.example/c.json"]));
        assert!(!mixed.allows("https://y.example/c.json"));
        assert_eq!(allowed("none,a"), list(&["none", "a"]));
    }

    #[test]
    fn public_origin_drops_the_trailing_slash() {
        let mut settings = base_settings("http://localhost:3000");
        settings.allow_origin = "https://app.example.com/".into();
        assert_eq!(settings.public_origin(), "https://app.example.com");
        settings.allow_origin = "https://app.example.com".into();
        assert_eq!(settings.public_origin(), "https://app.example.com");
    }

    #[test]
    fn allow_origin_must_be_a_bare_origin() {
        let valid = |origin: &str| {
            let mut settings = base_settings("http://localhost:3000");
            settings.allow_origin = origin.into();
            settings.validate().is_ok()
        };
        for origin in [
            "https://app.example.com",
            "http://localhost:3000",
            "https://app.example.com:8443",
        ] {
            assert!(valid(origin), "{origin}");
        }
        for origin in [
            "https://app.example.com/",
            "https://app.example.com/app",
            "https://app.example.com?x=1",
            "https://app.example.com#x",
            "https://user@app.example.com",
            "https://app.example.com:443",
            "HTTPS://APP.EXAMPLE.COM",
            "ftp://app.example.com",
            "app.example.com",
            "",
        ] {
            assert!(!valid(origin), "{origin:?}");
        }
        for raw in ["https://app.example.com/", " https://app.example.com/ "] {
            let origin = normalized_origin(raw);
            assert_eq!(origin, "https://app.example.com");
            assert!(valid(&origin));
        }
    }

    fn test_github_app_settings() -> GithubAppSettings {
        GithubAppSettings {
            github_app_id: "1".into(),
            github_app_private_key: test_github_private_key(),
            github_app_webhook_secret: "webhook-secret".into(),
            github_app_name: "task-app".into(),
            github_app_client_id: "Iv1.testclientid".into(),
            github_app_client_secret: "test-client-secret".into(),
            github_token_encryption_key: "b".repeat(32),
            github_app_frontend_base_url: "http://localhost:3000".into(),
        }
    }

    fn check(url: &str) -> bool {
        base_settings(url).validate().is_ok()
    }

    fn test_github_private_key() -> String {
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AHB7MbzgZryNTg3nX3W\nnQ4H+Yh6zpt+o0f+4v6mK8b0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n\n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n\n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n\n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n0n\nAgMBAAECggEABdummy\n-----END RSA PRIVATE KEY-----".into()
    }

    #[test]
    fn traces_sample_rate_defaults_to_zero() {
        let settings = base_settings("http://localhost:3000");
        assert_eq!(settings.traces_sample_rate(), 0.0);
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn traces_sample_rate_must_be_a_ratio() {
        let mut settings = base_settings("http://localhost:3000");
        settings.sentry_traces_sample_rate = Some(0.25);
        assert_eq!(settings.traces_sample_rate(), 0.25);
        assert!(settings.validate().is_ok());
        settings.sentry_traces_sample_rate = Some(1.5);
        assert!(settings.validate().is_err());
    }

    #[test]
    fn traces_sample_rate_reads_empty_as_unset() {
        #[derive(Deserialize)]
        struct Rate {
            #[serde(default, deserialize_with = "deserialize_optional_f32")]
            rate: Option<f32>,
        }
        let read = |value: &str| {
            Config::builder()
                .set_override("rate", value)
                .unwrap()
                .build()
                .unwrap()
                .try_deserialize::<Rate>()
        };
        assert_eq!(read("").unwrap().rate, None);
        assert_eq!(read("0.5").unwrap().rate, Some(0.5));
        assert!(read("often").is_err());
    }

    #[test]
    fn accepts_valid_base_urls() {
        assert!(check("http://localhost:3000"));
        assert!(check("https://app.example.com"));
    }

    #[test]
    fn rejects_urls_without_the_scheme_separator() {
        for url in [
            "http:/localhost:3000",
            "https:/example.com",
            "http:localhost:3000",
        ] {
            assert!(!check(url), "{url}");
        }
    }

    fn forgejo_env<'a>(urls: &'a str) -> ForgejoEnv<'a> {
        ForgejoEnv {
            instance_urls: Some(urls),
            client_id: Some("shared"),
            client_secret: Some("shared-secret"),
            bot_token: Some("bot"),
            ..Default::default()
        }
    }

    #[test]
    fn forgejo_instances_are_empty_without_a_list() {
        assert!(
            parse_forgejo_instances(&ForgejoEnv::default())
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_forgejo_instances(&forgejo_env(" , "))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn forgejo_instances_keep_the_path_and_take_overrides() {
        let mut env = forgejo_env(
            "https://Code.example.com/, https://example.org/git/ ,https://code.example.com",
        );
        env.instance_credentials =
            Some(r#"{"https://example.org/git": {"client_id": "git", "client_secret": "s"}}"#);
        env.instance_bot_tokens = Some(r#"{"https://code.example.com": "code-bot"}"#);
        let instances = parse_forgejo_instances(&env).unwrap();
        let got: Vec<(&str, &str, &str)> = instances
            .iter()
            .map(|i| (i.url.as_str(), i.client_id.as_str(), i.bot_token.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("https://code.example.com", "shared", "code-bot"),
                ("https://example.org/git", "git", "bot"),
            ]
        );
    }

    #[test]
    fn forgejo_instances_reject_inconsistent_configuration() {
        // OAuth2 アプリの無いインスタンス
        let mut env = forgejo_env("https://a.example.com");
        env.client_id = None;
        assert!(parse_forgejo_instances(&env).is_err());
        // Bot トークンの無いインスタンス
        let mut env = forgejo_env("https://a.example.com");
        env.bot_token = None;
        assert!(parse_forgejo_instances(&env).is_err());
        // 一覧に無いインスタンスの上書き
        let mut env = forgejo_env("https://a.example.com");
        env.instance_bot_tokens = Some(r#"{"https://c.example.com": "t"}"#);
        assert!(parse_forgejo_instances(&env).is_err());
        // JSON の形の誤り
        let mut env = forgejo_env("https://a.example.com");
        env.instance_credentials = Some("not json");
        assert!(parse_forgejo_instances(&env).is_err());
    }

    #[test]
    fn default_instance_name_drops_only_the_scheme() {
        assert_eq!(
            default_instance_name("https://example.org/git"),
            "example.org/git"
        );
        assert_eq!(
            default_instance_name("http://localhost:3000"),
            "localhost:3000"
        );
    }

    #[test]
    fn forgejo_instances_take_names_or_fall_back_to_the_url() {
        let mut env = forgejo_env("https://code.example.com,https://example.org/git");
        env.instance_names = Some(r#"{"https://Code.example.com/": " Koyori Forgejo "}"#);
        let instances = parse_forgejo_instances(&env).unwrap();
        let names: Vec<&str> = instances.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Koyori Forgejo", "example.org/git"]);
    }

    #[test]
    fn forgejo_instances_reject_wrong_names() {
        for names in [
            r#"{"https://a.example.com": "  "}"#,
            r#"{"https://c.example.com": "C"}"#,
            // 正規化すると同じ URL になる鍵（綴り違い、同じ綴り、片方が空）
            r#"{"https://a.example.com": "A", "https://A.example.com/": "B"}"#,
            r#"{"https://a.example.com": "A", "https://a.example.com": "B"}"#,
            r#"{"https://a.example.com": "", "https://a.example.com": "A"}"#,
            "not json",
        ] {
            let mut env = forgejo_env("https://a.example.com");
            env.instance_names = Some(names);
            let err = parse_forgejo_instances(&env).unwrap_err().to_string();
            assert!(
                err.contains("OAUTH_FORGEJO_INSTANCE_NAMES"),
                "{names}: {err}"
            );
        }
    }

    #[test]
    fn forgejo_instance_lookup_is_exact_after_canonicalization() {
        let settings = ForgejoSettings {
            instances: parse_forgejo_instances(&forgejo_env("https://example.org/git")).unwrap(),
            token_encryption_key: "k".repeat(32),
            frontend_base_url: String::new(),
            webhook_url: String::new(),
        };
        assert!(settings.instance("https://EXAMPLE.org:443/git/").is_some());
        assert!(settings.instance("https://example.org").is_none());
        assert!(settings.instance("https://example.org/git/sub").is_none());
    }

    fn gitlab_env(urls: &str) -> GitlabEnv<'_> {
        GitlabEnv {
            instance_urls: Some(urls),
            client_id: Some("shared-id"),
            client_secret: Some("shared-secret"),
            instance_credentials: None,
            bot_token: Some("shared-bot"),
            instance_bot_tokens: None,
        }
    }

    #[test]
    fn canonical_instance_url_folds_case_default_port_and_trailing_slash() {
        for raw in [
            "https://gitlab.example.com",
            "https://GitLab.Example.COM/",
            "HTTPS://gitlab.example.com:443",
            " https://gitlab.example.com// ",
        ] {
            assert_eq!(
                canonical_instance_url(raw).unwrap(),
                "https://gitlab.example.com",
                "{raw}"
            );
        }
        assert_eq!(
            canonical_instance_url("https://gitlab.example.com:8443/gl/").unwrap(),
            "https://gitlab.example.com:8443/gl"
        );
    }

    #[test]
    fn gitlab_instances_are_empty_without_a_list() {
        assert!(
            parse_gitlab_instances(&GitlabEnv::default())
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_gitlab_instances(&gitlab_env(" , "))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn gitlab_instances_fold_url_and_treat_gitlab_com_like_any_other() {
        let instances = parse_gitlab_instances(&gitlab_env(
            "https://GitLab.com/, https://code.example.org:443/gl/ ,https://gitlab.com",
        ))
        .unwrap();
        // 重複は 1 つにまとまり、gitlab.com も一覧の一つ（特別な扱いは無い）
        let urls: Vec<&str> = instances.iter().map(|i| i.url.as_str()).collect();
        assert_eq!(urls, ["https://gitlab.com", "https://code.example.org/gl"]);
        assert!(instances.iter().all(|i| i.client_id == "shared-id"
            && i.client_secret == "shared-secret"
            && i.bot_token == "shared-bot"));
    }

    #[test]
    fn gitlab_instances_reject_http() {
        for urls in [
            "http://gitlab.example.com",
            "https://gitlab.com,http://localhost:8080/gl",
        ] {
            let err = parse_gitlab_instances(&gitlab_env(urls)).unwrap_err();
            assert!(err.to_string().contains("https"), "{urls}: {err}");
        }
        // 上書きの JSON の URL も同じ
        let mut env = gitlab_env("https://gitlab.com");
        env.instance_bot_tokens = Some(r#"{"http://gitlab.com": "t"}"#);
        assert!(parse_gitlab_instances(&env).is_err());
        // ログインの側の正規化は http を通す（連携の側だけが断る）
        assert!(canonical_instance_url("http://gitlab.example.com").is_ok());
    }

    #[test]
    fn gitlab_instances_override_per_url() {
        let mut env = gitlab_env("https://a.example.com,https://b.example.com/gl");
        env.instance_credentials = Some(
            r#"{"https://B.example.com/gl/": {"client_id": "b-id", "client_secret": "b-secret"}}"#,
        );
        env.instance_bot_tokens = Some(r#"{"https://a.example.com:443": "a-bot"}"#);
        let instances = parse_gitlab_instances(&env).unwrap();
        let a = &instances[0];
        let b = &instances[1];
        assert_eq!(
            (a.client_id.as_str(), a.bot_token.as_str()),
            ("shared-id", "a-bot")
        );
        assert_eq!(
            (
                b.client_id.as_str(),
                b.client_secret.as_str(),
                b.bot_token.as_str()
            ),
            ("b-id", "b-secret", "shared-bot")
        );
    }

    #[test]
    fn gitlab_instances_reject_inconsistent_configuration() {
        // OAuth アプリの無いインスタンス
        let mut env = gitlab_env("https://a.example.com");
        env.client_id = None;
        assert!(parse_gitlab_instances(&env).is_err());
        let mut env = gitlab_env("https://a.example.com");
        env.client_secret = None;
        assert!(parse_gitlab_instances(&env).is_err());
        // bot の token の無いインスタンス（空白だけも無いのと同じ）
        let mut env = gitlab_env("https://a.example.com");
        env.bot_token = None;
        assert!(parse_gitlab_instances(&env).is_err());
        env.bot_token = Some("  ");
        assert!(parse_gitlab_instances(&env).is_err());
        // 上書きで空にしても通らない
        let mut env = gitlab_env("https://a.example.com");
        env.instance_credentials =
            Some(r#"{"https://a.example.com": {"client_id": "", "client_secret": "s"}}"#);
        assert!(parse_gitlab_instances(&env).is_err());
        // 一覧に無いインスタンスの上書き
        let mut env = gitlab_env("https://a.example.com");
        env.instance_bot_tokens = Some(r#"{"https://c.example.com": "t"}"#);
        assert!(parse_gitlab_instances(&env).is_err());
        let mut env = gitlab_env("https://a.example.com");
        env.instance_credentials =
            Some(r#"{"https://c.example.com": {"client_id": "i", "client_secret": "s"}}"#);
        assert!(parse_gitlab_instances(&env).is_err());
        // JSON の形の誤り
        let mut env = gitlab_env("https://a.example.com");
        env.instance_credentials = Some("not json");
        assert!(parse_gitlab_instances(&env).is_err());
    }

    #[test]
    fn gitlab_errors_and_debug_do_not_leak_secrets() {
        // 設定の誤りの文に、渡した資格情報も token も出ない
        let mut env = gitlab_env("https://a.example.com");
        env.instance_credentials = Some(r#"{"https://a.example.com": {"client_id": "LEAK-ID""#);
        let err = parse_gitlab_instances(&env).unwrap_err().to_string();
        assert!(!err.contains("LEAK"), "{err}");
        let mut env = gitlab_env("https://a.example.com");
        env.instance_bot_tokens = Some(r#"{"https://c.example.com": "LEAK-BOT"}"#);
        let err = parse_gitlab_instances(&env).unwrap_err().to_string();
        assert!(!err.contains("LEAK"), "{err}");

        // Debug に資格情報と token は出ない（URL は出る）
        let settings = GitlabIntegrationSettings {
            instances: parse_gitlab_instances(&GitlabEnv {
                instance_urls: Some("https://a.example.com"),
                client_id: Some("ID-VALUE"),
                client_secret: Some("SECRET-VALUE"),
                bot_token: Some("BOT-VALUE"),
                ..GitlabEnv::default()
            })
            .unwrap(),
            token_encryption_key: "KEY-VALUE-0123456789-0123456789-0123".into(),
            frontend_base_url: "https://app.example.com".into(),
            webhook_base_url: "https://app.example.com/api/v1/gitlab/webhook".into(),
        };
        let debug = format!("{settings:?}");
        for secret in ["ID-VALUE", "SECRET-VALUE", "BOT-VALUE", "KEY-VALUE"] {
            assert!(
                !debug.contains(secret),
                "{secret} が Debug に出ている: {debug}"
            );
        }
        assert!(debug.contains("https://a.example.com"));
    }

    #[test]
    fn gitlab_instance_lookup_is_exact_after_canonicalization() {
        let settings = GitlabIntegrationSettings {
            instances: parse_gitlab_instances(&gitlab_env("https://example.org/gitlab")).unwrap(),
            token_encryption_key: "k".repeat(32),
            frontend_base_url: "https://app.example.com".into(),
            webhook_base_url: "https://app.example.com/api/v1/gitlab/webhook".into(),
        };
        // 受け口の宛先は連携ごと
        assert_eq!(
            settings.webhook_url("abc"),
            "https://app.example.com/api/v1/gitlab/webhook/abc"
        );
        assert!(
            settings
                .instance("https://EXAMPLE.org:443/gitlab/")
                .is_some()
        );
        assert!(settings.instance("https://example.org").is_none());
        assert!(
            settings
                .instance("https://example.org/gitlab/sub")
                .is_none()
        );
        // http は一覧に在る URL と同じ host でも別物
        assert!(settings.instance("http://example.org/gitlab").is_none());
    }
}
