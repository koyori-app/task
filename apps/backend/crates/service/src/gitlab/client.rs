//! GitLab の API クライアントを組み立てる唯一の場所。
//!
//! `forge_gitlab::GitlabClient` は渡された URL を検証しないので、許可の一覧
//! （[`GitlabIntegrationSettings::instance`]）に在る instance の URL からだけ作る。資格情報の
//! 種別で `Authorization` の方式が変わる（bot のアクセストークンは `PRIVATE-TOKEN`、利用者の
//! OAuth2 のトークンは `Bearer`）ので、種別ごとに構築関数を分け、ほかからは作らない。
//!
//! 証明書は OS の信頼の束だけで検める。CA を足す設定も、検めを外す旗も置かない。

use std::sync::LazyLock;
use std::time::Duration;

use common::settings::GitlabIntegrationSettings;
use forge_gitlab::GitlabAuth;
pub use forge_gitlab::{
    AccessLevel, GitlabClient, GitlabError, Hook, HookEvents, MergeRequest, Metadata, NewHook,
    Project, ProjectRef,
};

const USER_AGENT: &str = "task-backend";

/// 連携で受け付ける GitLab の版の下限。署名の token（Webhook の署名）が flag に
/// 左右されず使える最も古い版（19.1 で GA）。保守が切れた版も動くが、勧めるのは保守中の版。
pub const MIN_VERSION: (u32, u32, u32) = (19, 1, 0);

/// GitLab へ送る要求の HTTP クライアント。リダイレクトの先は検証できないので追わない。
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("build gitlab http client")
});

/// GitLab のトークン交換にも使う、リダイレクトを追わないクライアント。
pub fn http() -> &'static reqwest::Client {
    &HTTP
}

fn not_allowed(host_url: &str) -> anyhow::Error {
    anyhow::anyhow!("gitlab instance {host_url} is not in the allowlist")
}

/// インスタンスの bot のトークン（`PRIVATE-TOKEN`）で作る。
pub fn bot_client(
    settings: &GitlabIntegrationSettings,
    host_url: &str,
) -> Result<GitlabClient, anyhow::Error> {
    let instance = settings
        .instance(host_url)
        .ok_or_else(|| not_allowed(host_url))?;
    Ok(GitlabClient::new(
        HTTP.clone(),
        instance.url.clone(),
        GitlabAuth::AccessToken(instance.bot_token.clone()),
    )
    .with_user_agent(USER_AGENT))
}

/// 利用者の OAuth2 のアクセストークン（`Authorization: Bearer`）で作る。
pub fn user_client(
    settings: &GitlabIntegrationSettings,
    host_url: &str,
    token: &str,
) -> Result<GitlabClient, anyhow::Error> {
    let instance = settings
        .instance(host_url)
        .ok_or_else(|| not_allowed(host_url))?;
    Ok(GitlabClient::new(
        HTTP.clone(),
        instance.url.clone(),
        GitlabAuth::OAuth(token.to_string()),
    )
    .with_user_agent(USER_AGENT))
}

/// 版が下限（[`MIN_VERSION`]）以上か。読めない版の字は下限未満として扱う。
pub fn version_supported(metadata: &Metadata) -> bool {
    metadata
        .version_triple()
        .is_some_and(|version| version >= MIN_VERSION)
}

/// 連携の解除・プロジェクトの削除の後の、hook の削除の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebhookCleanup {
    /// 消えた（もう無かった `404` を含む）
    Removed,
    /// 消せなかった。GitLab の画面で消してもらう
    Failed,
}

/// 連携の解除・プロジェクトの削除の後に、GitLab の hook を bot で消してみる。
///
/// DB はもう確定しているので失敗は警告ログだけにする。bot が Maintainer でなければ消せない。
/// 消せなかった hook は秘密の token が手元に無いので、配信は署名の検めで断られる。
/// `DELETE` の `404` が「Webhook がもう無い」ことだと言えるか。
///
/// GitLab は、読めない（member でない private の）プロジェクトにも `404` を返すので、`404` だけでは
/// Webhook が無いとは言えない。同じ資格情報でプロジェクトが読め、id が同じで、役（プロジェクトと
/// group の高い方）が Maintainer 以上と読めたときだけ言える（役が足りなければ GitLab は `403` を返す）。
/// 役が欠ける（instance の管理者で member でない場合を含む）・読みの失敗は、全て言えない側に倒す。
pub async fn hook_gone_after_not_found(client: &GitlabClient, repo_id: i64) -> bool {
    match client.project(&ProjectRef::Id(repo_id)).await {
        Ok(project) => {
            project.id == repo_id
                && project
                    .access_level()
                    .is_some_and(|level| level >= AccessLevel::MAINTAINER)
        }
        Err(_) => false,
    }
}

pub async fn delete_webhook_best_effort(
    settings: &GitlabIntegrationSettings,
    host_url: &str,
    repo_id: i64,
    webhook_id: i64,
) -> WebhookCleanup {
    let client = match bot_client(settings, host_url) {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(error = %error, host_url, "gitlab hook could not be deleted: instance not allowed");
            return WebhookCleanup::Failed;
        }
    };
    match client
        .delete_hook(&ProjectRef::Id(repo_id), webhook_id)
        .await
    {
        Ok(()) => WebhookCleanup::Removed,
        Err(error)
            if error.status() == Some(404) && hook_gone_after_not_found(&client, repo_id).await =>
        {
            WebhookCleanup::Removed
        }
        Err(error) => {
            tracing::warn!(
                error = %error,
                host_url,
                repo_id,
                webhook_id,
                "gitlab hook could not be deleted; remove it from the GitLab project settings"
            );
            WebhookCleanup::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(version: &str) -> Metadata {
        Metadata {
            version: version.to_string(),
            revision: String::new(),
            enterprise: false,
            plan: None,
        }
    }

    #[test]
    fn version_floor_is_19_1() {
        assert!(!version_supported(&metadata("19.0.9")));
        assert!(!version_supported(&metadata("18.11.2-ee")));
        assert!(version_supported(&metadata("19.1.0")));
        assert!(version_supported(&metadata("19.1.0-ee")));
        assert!(version_supported(&metadata("19.6.2-ee")));
        assert!(version_supported(&metadata("20.0.0")));
        // 読めない字は下限未満
        assert!(!version_supported(&metadata("")));
        assert!(!version_supported(&metadata("nightly")));
        assert!(!version_supported(&metadata("19.1")));
    }
}
