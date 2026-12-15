//! OAuth ログインのアプリ固有層。
//!
//! プロトコル層は `auth-core` クレート群にある。ここに置くのは、このアプリの
//! 設定（環境変数の読み込み・プロバイダー slug の一覧）と、state payload の型、
//! そして Redis を使った [`auth_core::state::StateStore`] の実装。
//! 連携の保存と利用者の解決（[`connections`]）もここに置く。

pub mod connections;
pub mod error;
pub mod forgejo;
pub mod github_app;
pub mod registry;
pub mod settings;
pub mod state;

pub use auth_core::provider::ProviderConfig;
pub use error::OAuthError;
pub use registry::{get_credentials, resolve_provider};
pub use settings::{
    DISCORD_PROVIDER, FORGEJO_PROVIDER, ForgejoInstance, GITHUB_APP_PROVIDER,
    GitlabSelfHostedInstance, LINK_ONLY_PROVIDERS, OAuthSettings, OidcConfig,
    canonical_instance_url, forgejo_instances, parse_gitlab_selfhosted_instances,
};
pub use state::{OAuthStatePayload, RedisStateStore, consume_state, store_state};
