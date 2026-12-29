//! 連携先のリポジトリの一覧・権限の確認と、残った hook の掃除。

use chrono::{DateTime, Duration, Utc};
use forge_core::Repository;
use forge_forgejo::{ForgejoClient, ForgejoError, RepositoryInfo};

use crate::forge::events::ForgeRepo;
use crate::forge::pull_requests::HostUnavailable;

/// 一覧の 1 ページの件数（Forgejo の既定の上限）。
const PAGE_LIMIT: u32 = 50;
/// 辿るページの上限。これを超える一覧は打ち切る。
const MAX_PAGES: u32 = 200;
/// 作られてからこれより新しい hook は掃除しない（別のプロジェクトが接続している途中かもしれない）。
pub const STALE_HOOK_AGE: Duration = Duration::minutes(10);

/// 利用者が admin のリポジトリ（組織のものも含む）。
pub async fn list_admin_repositories(
    client: &ForgejoClient,
) -> Result<Vec<RepositoryInfo>, ForgejoError> {
    let mut repositories = Vec::new();
    for page in 1..=MAX_PAGES {
        let fetched = client.list_user_repositories(page, PAGE_LIMIT).await?;
        repositories.extend(
            fetched
                .items
                .into_iter()
                .filter(|repo| repo.permissions.is_some_and(|p| p.admin)),
        );
        if !fetched.has_next {
            break;
        }
    }
    Ok(repositories)
}

/// 利用者が対象のリポジトリの admin なら、その `id`（改名・移管でも変わらない）を返す。
/// 見えない・admin でなければ `None`。
pub async fn verify_user_repo_admin(
    client: &ForgejoClient,
    repo: &Repository,
) -> Result<Option<RepositoryInfo>, ForgejoError> {
    match client.repository(repo).await {
        Ok(info) if info.permissions.is_some_and(|p| p.admin) => Ok(Some(info)),
        Ok(_) => Ok(None),
        Err(e) if matches!(e.status(), Some(401 | 403 | 404)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Bot が対象のリポジトリに書き込めるか（Issue の書き戻しと PR へのコメントに要る）。
pub async fn verify_bot_repo_access(
    client: &ForgejoClient,
    repo: &Repository,
) -> Result<bool, ForgejoError> {
    match client.repository(repo).await {
        Ok(info) => Ok(info.permissions.is_some_and(|p| p.push)),
        Err(e) if matches!(e.status(), Some(401 | 403 | 404)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// PR の作者がリポジトリへ write 以上か。権限が無い・聞けない設定なら `Ok(false)`、一時の失敗なら `Err`。
///
/// この API は Bot がリポジトリの admin でなければ `403` を返す。
pub async fn author_can_write(
    client: &ForgejoClient,
    repo: &ForgeRepo,
    login: &str,
) -> Result<bool, HostUnavailable> {
    // 消えた利用者の PR は作者が分からない
    if login.is_empty() {
        return Ok(false);
    }
    let target = Repository::new(&repo.repo_owner, &repo.repo_name);
    match client.collaborator_permission(&target, login).await {
        Ok(got) => Ok(matches!(
            got.permission.as_str(),
            "write" | "admin" | "owner"
        )),
        Err(e) if e.status() == Some(403) => {
            tracing::warn!(
                repo_owner = %repo.repo_owner,
                repo_name = %repo.repo_name,
                login,
                "forgejo pull request author permission is not readable: the bot is not an admin of the repository"
            );
            Ok(false)
        }
        Err(e) if e.status() == Some(404) => {
            tracing::warn!(
                repo_owner = %repo.repo_owner,
                repo_name = %repo.repo_name,
                login,
                "forgejo pull request author was not found"
            );
            Ok(false)
        }
        // Forgejo のクライアントは応答のヘッダーを渡さないので、待つ時間は分からない
        Err(e) => Err(HostUnavailable {
            reason: e.to_string(),
            retry_after: None,
        }),
    }
}

/// 自分の Webhook URL を持ち、どの連携行にも無く、`STALE_HOOK_AGE` より古い hook を消す。
///
/// 解除やプロセスの停止で残った hook は、秘密鍵が保存されていないので配信が `403` になる。
/// 次の接続のたびにここで片付ける。消せなかった hook は警告ログだけ残して次に回す。
pub async fn sweep_stale_webhooks(
    client: &ForgejoClient,
    repo: &Repository,
    webhook_url: &str,
    known_ids: &[i64],
    now: DateTime<Utc>,
) -> Result<(), ForgejoError> {
    let mut stale = Vec::new();
    for page in 1..=MAX_PAGES {
        let fetched = client.list_hooks(repo, page, PAGE_LIMIT).await?;
        stale.extend(fetched.items.into_iter().filter(|hook| {
            hook.config.url == webhook_url
                && !known_ids.contains(&hook.id)
                && hook.created_at < now - STALE_HOOK_AGE
        }));
        if !fetched.has_next {
            break;
        }
    }
    for hook in stale {
        if let Err(error) = client.delete_hook(repo, hook.id).await {
            tracing::warn!(error = %error, webhook_id = hook.id, "stale forgejo hook could not be deleted");
        }
    }
    Ok(())
}
