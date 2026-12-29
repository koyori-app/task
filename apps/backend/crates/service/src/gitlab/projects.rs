//! 連携先のプロジェクトの一覧・権限の確認・名前空間の検め。

use std::time::Duration;

use common::settings::GitlabIntegrationSettings;
use forge_gitlab::{AccessLevel, GitlabClient, GitlabError, Project, ProjectRef};

use crate::forge::pull_requests::HostUnavailable;

/// 一覧の 1 ページの件数（GitLab の上限）。
const PER_PAGE: u32 = 100;
/// 辿るページの上限。これを超える一覧は打ち切る。
const MAX_PAGES: u32 = 100;
/// `path_with_namespace` の段数の上限（GitLab の入れ子の group の深さに余裕を足した値）。
const MAX_SEGMENTS: usize = 24;
/// `path_with_namespace` の全体の長さの上限。
const MAX_PATH_LEN: usize = 512;

/// 利用者が Maintainer 以上のプロジェクト（group 経由の役も含む）。
pub async fn list_maintainer_projects(client: &GitlabClient) -> Result<Vec<Project>, GitlabError> {
    let mut projects = Vec::new();
    let mut page = 1;
    for _ in 0..MAX_PAGES {
        let fetched = client
            .list_member_projects(AccessLevel::MAINTAINER, page, PER_PAGE)
            .await?;
        projects.extend(fetched.items);
        match fetched.next_page {
            Some(next) if next > page => page = next,
            _ => break,
        }
    }
    Ok(projects)
}

/// 認証した者の役が `min_level` 以上なら、そのプロジェクトを返す（`id` は改名・移動でも変わらない）。
/// 見えない・役が足りなければ `None`。
async fn project_at_least(
    client: &GitlabClient,
    id: i64,
    min_level: i64,
) -> Result<Option<Project>, GitlabError> {
    match client.project(&ProjectRef::Id(id)).await {
        Ok(project)
            if project
                .access_level()
                .is_some_and(|level| level >= min_level) =>
        {
            Ok(Some(project))
        }
        Ok(_) => Ok(None),
        Err(e) if matches!(e.status(), Some(401 | 403 | 404)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// 利用者が対象のプロジェクトの Maintainer 以上か（Webhook の登録に要る役）。
pub async fn verify_user_project_maintainer(
    client: &GitlabClient,
    id: i64,
) -> Result<Option<Project>, GitlabError> {
    project_at_least(client, id, AccessLevel::MAINTAINER).await
}

/// bot が対象のプロジェクトで Developer 以上か（Issue の書き戻しと MR への note に要る役）。
/// 返すプロジェクトの `path_with_namespace` を、連携の行の `repo_owner` / `repo_name` の正とする。
pub async fn verify_bot_project_access(
    client: &GitlabClient,
    id: i64,
) -> Result<Option<Project>, GitlabError> {
    project_at_least(client, id, AccessLevel::DEVELOPER).await
}

/// MR の作者が今、送り先のプロジェクトで Developer 以上か（group から継いだ役と招待を含む）。
///
/// 作者は MR から取り直した利用者の ID で決める（配信は作者以外の操作だと login を持たない）。
/// MR や作者が見えない・member でない・bot の資格が通らないなら `Ok(false)`、GitLab が一時的に
/// 答えないなら [`HostUnavailable`]、instance が許可の一覧に無ければ設定の失敗として返す。
pub async fn merge_request_author_can_write(
    settings: &GitlabIntegrationSettings,
    host_url: &str,
    repo_id: i64,
    iid: i64,
) -> Result<bool, anyhow::Error> {
    let client = super::client::bot_client(settings, host_url)?;
    let author_id = match client.merge_request(&ProjectRef::Id(repo_id), iid).await {
        Ok(mr) => mr.author.id,
        Err(e) if matches!(e.status(), Some(401 | 403 | 404)) => {
            tracing::warn!(error = %e, repo_id, iid, "gitlab merge request author is not readable");
            return Ok(false);
        }
        Err(e) => return Err(unavailable(e.to_string(), e.retry_after()).into()),
    };
    merge_request_author_id_can_write(settings, host_url, repo_id, author_id, iid).await
}

/// MR の作者の ID を指定して、その人が今、送り先のプロジェクトで Developer 以上か。
/// MR を取った側が `repo_id` と作者の ID を持っているときに使う（連携先を引き直さず、
/// 取った MR と同じ連携先・同じ作者で判定する）。
pub async fn merge_request_author_id_can_write(
    settings: &GitlabIntegrationSettings,
    host_url: &str,
    repo_id: i64,
    author_id: i64,
    iid: i64,
) -> Result<bool, anyhow::Error> {
    let instance = settings
        .instance(host_url)
        .ok_or_else(|| anyhow::anyhow!("gitlab instance {host_url} is not in the allowlist"))?;
    // shortcut: forge_gitlab のクライアントに member の口が無いので直に呼ぶ。口が足されたらそちらへ移す
    let res = super::client::http()
        .get(format!(
            "{}/api/v4/projects/{repo_id}/members/all/{author_id}",
            instance.url
        ))
        .header("PRIVATE-TOKEN", &instance.bot_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| unavailable(format!("get gitlab member failed: {e}"), None))?;
    let status = res.status().as_u16();
    let retry_after = res
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok()?.trim().parse().ok());
    match status {
        200 => {
            #[derive(serde::Deserialize)]
            struct Member {
                access_level: i64,
                /// 利用者のアカウントの状態。停止（`blocked`）などの人は、役が高くても実の権限が無い
                #[serde(default)]
                state: String,
                /// 所属の状態（有料版だけが返す）。席の承認待ち（`awaiting`）の所属は実の権限が無い
                #[serde(default)]
                membership_state: Option<String>,
            }
            let member: Member = res
                .json()
                .await
                .map_err(|e| unavailable(format!("decode gitlab member failed: {e}"), None))?;
            Ok(member.state == "active"
                && member
                    .membership_state
                    .as_deref()
                    .is_none_or(|s| s == "active")
                && member.access_level >= AccessLevel::DEVELOPER)
        }
        401 | 403 => {
            tracing::warn!(
                repo_id,
                iid,
                status,
                "gitlab member lookup was rejected; the bot credential may be invalid"
            );
            Ok(false)
        }
        404 => Ok(false),
        _ => Err(unavailable(format!("get gitlab member failed: {status}"), retry_after).into()),
    }
}

fn unavailable(reason: String, retry_after_secs: Option<u64>) -> HostUnavailable {
    HostUnavailable {
        reason,
        retry_after: retry_after_secs.map(Duration::from_secs),
    }
}

/// 改名の確認で GitLab の答えを待つ上限。受け口の中で呼ぶので、GitLab が Webhook の応答を
/// 待つ時間（既定 10 秒）より短くする。
pub const RENAME_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

/// プロジェクトの今の名前空間と名前。`limit` の内に確かめられなければ `None`。
pub async fn current_names(
    client: &GitlabClient,
    id: i64,
    limit: Duration,
) -> Option<(String, String)> {
    match tokio::time::timeout(limit, client.project(&ProjectRef::Id(id))).await {
        Ok(Ok(project)) if project.id == id => {
            split_path_with_namespace(&project.path_with_namespace)
        }
        Ok(Ok(_)) => None,
        Ok(Err(error)) => {
            tracing::info!(error = %error, "gitlab project rename not confirmed");
            None
        }
        Err(_) => {
            tracing::warn!("gitlab project rename not confirmed in time");
            None
        }
    }
}

/// `path_with_namespace`（`group/sub/project`）を、名前空間の全体と最後の段に割る。
///
/// 連携の行の `repo_owner` に名前空間の全体、`repo_name` に最後の段を入れる。GitHub と Forgejo の
/// `OWNER_RE` は当てない（`/` が入る）。各段は英数字と `_`・`-`・`.` だけで、空と `.`・`..`
/// を断り、段数と全体の長さに上限を置く。名前空間が無い（一段だけ）の path は連携先にならない。
pub fn split_path_with_namespace(path: &str) -> Option<(String, String)> {
    if path.is_empty() || path.len() > MAX_PATH_LEN {
        return None;
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() < 2 || segments.len() > MAX_SEGMENTS {
        return None;
    }
    let valid = |segment: &&str| {
        !segment.is_empty()
            && *segment != "."
            && *segment != ".."
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    };
    if !segments.iter().all(valid) {
        return None;
    }
    let (owner, name) = path.rsplit_once('/')?;
    Some((owner.to_string(), name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 改名の確認の待ちの上限は、GitLab が Webhook の応答を待つ既定（10 秒）より短い
    const _: () = assert!(RENAME_CONFIRM_TIMEOUT.as_secs() < 10);

    #[test]
    fn path_splits_at_the_last_slash() {
        assert_eq!(
            split_path_with_namespace("group/project"),
            Some(("group".into(), "project".into()))
        );
        assert_eq!(
            split_path_with_namespace("Group/Sub-Group/sub.group/My_Project"),
            Some(("Group/Sub-Group/sub.group".into(), "My_Project".into()))
        );
    }

    #[test]
    fn path_rejects_unsafe_shapes() {
        for bad in [
            "",
            "project",
            "/project",
            "group/",
            "group//project",
            "group/./project",
            "group/../project",
            "group/pro ject",
            "group/pro?ject",
            "group/pro#ject",
            "group/pro%2Fject",
            "group/プロジェクト",
            "group/pro\nject",
        ] {
            assert_eq!(split_path_with_namespace(bad), None, "{bad:?}");
        }
        let deep = vec!["g"; MAX_SEGMENTS + 1].join("/");
        assert_eq!(split_path_with_namespace(&deep), None);
        let long = format!("group/{}", "a".repeat(MAX_PATH_LEN));
        assert_eq!(split_path_with_namespace(&long), None);
        let deepest = vec!["g"; MAX_SEGMENTS].join("/");
        assert!(split_path_with_namespace(&deepest).is_some());
    }
}
