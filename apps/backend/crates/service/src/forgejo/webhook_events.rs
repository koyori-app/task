//! Forgejo の Webhook のペイロードを、ホスト中立のイベント（`forge::events`）へ正規化する。
//!
//! 署名の検証とペイロードの型は `forge_forgejo::webhook` にある。どの event・action を処理
//! するかと、task の型への写し方だけをここに置く。

use common::settings::ForgejoSettings;
use forge_forgejo::PullRequest;
pub use forge_forgejo::webhook::{
    DELIVERY_HEADER, EVENT_HEADER, SIGNATURE_HEADER, verify_signature,
};
use forge_forgejo::webhook::{
    IssuePayload, PullRequestPayload, PushPayload, RefPayload, RepositoryPayload,
};
use serde::Deserialize;

use crate::forge::events::{ForgeCommit, ForgeEvent, ForgeRepo, PrAction};
use crate::forge::integration::FORGEJO_HOST;
use crate::forge::pull_requests::{HeadRepo, PullRequestSnapshot};

/// 連携行を引くための、どの event にもある `repository` の一部。
#[derive(Debug, Deserialize)]
pub struct RepositoryRef {
    pub id: i64,
    pub html_url: String,
}

#[derive(Deserialize)]
struct Envelope {
    repository: RepositoryRef,
}

/// 本文から `repository.id` と `repository.html_url` を読む。読めなければ `None`。
pub fn repository_ref(body: &[u8]) -> Option<RepositoryRef> {
    serde_json::from_slice::<Envelope>(body)
        .ok()
        .map(|envelope| envelope.repository)
}

/// `html_url` がどの許可インスタンスのものか。`{instance}/` で始まるもののうち最も長い URL。
///
/// サブパス付きの instance（`https://example.org/git`）もあるので、URL から owner / name を
/// 切り出して推さない。
pub fn host_url_for<'a>(settings: &'a ForgejoSettings, html_url: &str) -> Option<&'a str> {
    settings
        .instances
        .iter()
        .map(|instance| instance.url.as_str())
        .filter(|url| html_url.starts_with(&format!("{url}/")))
        .max_by_key(|url| url.len())
}

fn repo(host_url: &str, repository: &RepositoryPayload) -> ForgeRepo {
    ForgeRepo {
        host: FORGEJO_HOST.to_string(),
        host_url: host_url.to_string(),
        repo_owner: repository.owner.login.clone(),
        repo_name: repository.name.clone(),
    }
}

/// 改名・移管の検出に使う、本文の owner / name。
pub fn repository_names(body: &[u8]) -> Option<(String, String)> {
    #[derive(Deserialize)]
    struct Named {
        repository: RepositoryPayload,
    }
    let named: Named = serde_json::from_slice(body).ok()?;
    Some((named.repository.owner.login, named.repository.name))
}

/// 本文を正規化する。処理しない event・action は `Ok(None)`、処理する形なのに
/// 項目が欠ける・JSON でないときは `Err`。
pub fn normalize(
    host_url: &str,
    event: &str,
    body: &[u8],
) -> Result<Option<ForgeEvent>, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_slice(body)?;
    match event {
        "push" => Ok(Some(push_event(
            host_url,
            PushPayload::deserialize(&value)?,
        ))),
        // 同期（push）も `pull_request` で届く。処理は本文の action で決める
        "pull_request" | "pull_request_sync" => {
            if action_of(value.get("action").and_then(|a| a.as_str())).is_none() {
                return Ok(None);
            }
            Ok(pull_request_event(
                host_url,
                PullRequestPayload::deserialize(&value)?,
            ))
        }
        // `deleted` は捨てる（消えた Issue をタスクとして復活させない）
        "issues" => {
            let action = value.get("action").and_then(|a| a.as_str());
            if !matches!(action, Some("opened" | "edited" | "closed" | "reopened")) {
                return Ok(None);
            }
            Ok(issue_event(host_url, IssuePayload::deserialize(&value)?))
        }
        "create" | "delete" => {
            // タグのペイロードは形を問わない
            if value.get("ref_type").and_then(|t| t.as_str()) != Some("branch") {
                return Ok(None);
            }
            Ok(branch_event(
                host_url,
                event == "create",
                RefPayload::deserialize(&value)?,
            ))
        }
        _ => Ok(None),
    }
}

/// ブランチを作った push の `before` はゼロ SHA で、比較の起点にならない。
fn comparable_sha(before: &str) -> Option<String> {
    if before.is_empty() || before.chars().all(|c| c == '0') {
        return None;
    }
    Some(before.to_ascii_lowercase())
}

pub fn push_event(host_url: &str, push: PushPayload) -> ForgeEvent {
    let truncated = push.total_commits > push.commits.len() as i64;
    ForgeEvent::Push {
        repo: repo(host_url, &push.repository),
        ref_name: push.ref_name,
        // Forgejo の push には force かどうかが載らない
        forced: false,
        before: comparable_sha(&push.before),
        after: push.after.to_ascii_lowercase(),
        commits_truncated: truncated,
        commits: push
            .commits
            .into_iter()
            .map(|c| ForgeCommit {
                sha: c.id.to_ascii_lowercase(),
                message: c.message,
                author_handle: c.author.username,
                author_name: c.author.name,
                committed_at: c.timestamp,
                html_url: c.url,
            })
            .collect(),
    }
}

/// 処理する PR の action。Forgejo には `ready_for_review` / `converted_to_draft` が無く、
/// ドラフトの解除とドラフト化は `edited` と `draft` の差で表れる（`apply_pull_request` が比べる）。
fn action_of(action: Option<&str>) -> Option<PrAction> {
    Some(match action? {
        "opened" => PrAction::Opened,
        "synchronized" => PrAction::Synchronize,
        "edited" => PrAction::Edited,
        "reopened" => PrAction::Reopened,
        "closed" => PrAction::Closed { merged: false },
        _ => return None,
    })
}

pub fn snapshot(pr: PullRequest) -> PullRequestSnapshot {
    PullRequestSnapshot {
        title: pr.title,
        body: pr.body,
        author_handle: pr.user.login,
        state: pr.state,
        draft: Some(pr.draft),
        merged_at: pr.merged_at,
        head_sha: pr.head.sha.to_ascii_lowercase(),
        head_branch: pr.head.ref_name,
        head_repo: pr.head.repo.map(|repo| HeadRepo {
            owner: repo.owner.login,
            name: repo.name,
        }),
        html_url: pr.html_url,
        updated_at: pr.updated_at,
    }
}

pub fn pull_request_event(host_url: &str, payload: PullRequestPayload) -> Option<ForgeEvent> {
    let action = match action_of(Some(&payload.action))? {
        PrAction::Closed { .. } => PrAction::Closed {
            merged: payload.pull_request.merged || payload.pull_request.merged_at.is_some(),
        },
        action => action,
    };
    let number = i32::try_from(payload.pull_request.number).ok()?;
    let pr = snapshot(payload.pull_request);
    Some(ForgeEvent::PullRequest {
        repo: repo(host_url, &payload.repository),
        action,
        number,
        title: pr.title,
        body: pr.body,
        author_handle: pr.author_handle,
        state: pr.state,
        draft: pr.draft,
        merged_at: pr.merged_at,
        head_sha: pr.head_sha,
        head_branch: pr.head_branch,
        head_repo: pr.head_repo,
        html_url: pr.html_url,
        updated_at: pr.updated_at,
    })
}

pub fn branch_event(host_url: &str, created: bool, payload: RefPayload) -> Option<ForgeEvent> {
    if payload.ref_type != "branch" {
        return None;
    }
    let repo = repo(host_url, &payload.repository);
    let branch = payload.ref_name;
    Some(if created {
        ForgeEvent::BranchCreated {
            html_url: branch_url(&payload.repository.html_url, &branch),
            repo,
            branch,
        }
    } else {
        ForgeEvent::BranchDeleted { repo, branch }
    })
}

/// `issues` イベント（hook は `issues_only` なので PR は来ない）。番号が i32 を越えれば捨てる
pub fn issue_event(host_url: &str, payload: IssuePayload) -> Option<ForgeEvent> {
    let issue = payload.issue;
    Some(ForgeEvent::Issue {
        repo: repo(host_url, &payload.repository),
        number: i32::try_from(issue.number).ok()?,
        closed: issue.state == "closed",
        title: issue.title,
        body: issue.body,
        updated_at: issue.updated_at,
    })
}

/// ブランチの URL。`#` `%` `?` などは ref 名に使えるので、`/` で区切った各要素をエンコードする
fn branch_url(repository_url: &str, branch: &str) -> String {
    let path: Vec<_> = branch.split('/').map(urlencoding::encode).collect();
    format!("{repository_url}/src/branch/{}", path.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOST_URL: &str = "https://example.org/git";

    fn repository() -> serde_json::Value {
        json!({
            "id": 7,
            "name": "app",
            "owner": { "id": 1, "login": "org" },
            "html_url": "https://example.org/git/org/app",
        })
    }

    fn user() -> serde_json::Value {
        json!({ "id": 3, "login": "alice" })
    }

    fn commit(id: &str) -> serde_json::Value {
        json!({
            "id": id,
            "message": "TASK-1 fix",
            "url": format!("https://example.org/git/org/app/commit/{id}"),
            "author": { "name": "Alice", "username": "alice" },
            "committer": { "name": "Alice", "username": "" },
            "timestamp": "2026-12-01T00:00:00Z",
        })
    }

    fn push(before: &str, commits: usize, total: i64) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "ref": "refs/heads/main",
            "before": before,
            "after": "BBBB",
            "commits": (0..commits).map(|i| commit(&format!("{i:040x}"))).collect::<Vec<_>>(),
            "total_commits": total,
            "repository": repository(),
            "pusher": user(),
            "sender": user(),
        }))
        .unwrap()
    }

    #[test]
    fn push_marks_truncation_and_drops_the_zero_before() {
        let Some(ForgeEvent::Push {
            repo,
            before,
            after,
            commits_truncated,
            commits,
            ..
        }) = normalize(HOST_URL, "push", &push(&"0".repeat(40), 2, 3)).unwrap()
        else {
            panic!("push");
        };
        assert_eq!(repo.host, "forgejo");
        assert_eq!(repo.host_url, HOST_URL);
        assert_eq!(
            (repo.repo_owner.as_str(), repo.repo_name.as_str()),
            ("org", "app")
        );
        assert_eq!(before, None);
        assert_eq!(after, "bbbb");
        assert!(commits_truncated);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].author_handle, "alice");

        let Some(ForgeEvent::Push {
            before,
            commits_truncated,
            ..
        }) = normalize(HOST_URL, "push", &push("AAAA", 2, 2)).unwrap()
        else {
            panic!("push");
        };
        assert_eq!(before.as_deref(), Some("aaaa"));
        assert!(!commits_truncated);
    }

    fn pull_request(action: &str, pr: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "action": action,
            "number": 5,
            "pull_request": pr,
            "repository": repository(),
            "sender": user(),
        }))
        .unwrap()
    }

    fn pr() -> serde_json::Value {
        json!({
            "number": 5,
            "title": "WIP: TASK-1",
            "user": user(),
            "state": "open",
            "head": { "ref": "feat", "sha": "ABCD", "repo": repository() },
            "base": { "ref": "main", "sha": "0000", "repo": repository() },
            "html_url": "https://example.org/git/org/app/pulls/5",
            "updated_at": "2026-12-01T00:00:00Z",
        })
    }

    #[test]
    fn pull_request_actions_are_mapped_and_draft_defaults_to_false() {
        for (action, expected) in [
            ("opened", PrAction::Opened),
            ("synchronized", PrAction::Synchronize),
            ("edited", PrAction::Edited),
            ("reopened", PrAction::Reopened),
            ("closed", PrAction::Closed { merged: false }),
        ] {
            let Some(ForgeEvent::PullRequest {
                action: got,
                draft,
                body,
                head_sha,
                ..
            }) = normalize(HOST_URL, "pull_request", &pull_request(action, pr())).unwrap()
            else {
                panic!("{action}");
            };
            assert_eq!(got, expected, "{action}");
            assert_eq!(draft, Some(false));
            assert_eq!(body, "");
            assert_eq!(head_sha, "abcd");
        }
    }

    #[test]
    fn merged_close_and_deleted_fork_are_read() {
        let mut merged = pr();
        merged["state"] = json!("closed");
        merged["merged"] = json!(true);
        merged["merged_at"] = json!("2026-12-01T00:00:00Z");
        merged["draft"] = json!(true);
        merged["head"]["repo"] = serde_json::Value::Null;
        let Some(ForgeEvent::PullRequest {
            action,
            draft,
            head_repo,
            ..
        }) = normalize(HOST_URL, "pull_request", &pull_request("closed", merged)).unwrap()
        else {
            panic!("closed");
        };
        assert_eq!(action, PrAction::Closed { merged: true });
        assert_eq!(draft, Some(true));
        assert_eq!(head_repo, None);
    }

    #[test]
    fn unhandled_pull_request_actions_are_ignored_even_if_malformed() {
        for action in ["label_updated", "reviewed", "review_requested", "assigned"] {
            assert_eq!(
                normalize(HOST_URL, "pull_request", &pull_request(action, json!({}))).unwrap(),
                None,
                "{action}"
            );
        }
        // 処理する action で項目が欠けるのは誤り
        assert!(normalize(HOST_URL, "pull_request", &pull_request("opened", json!({}))).is_err());
        assert!(normalize(HOST_URL, "push", b"not json").is_err());
        assert_eq!(normalize(HOST_URL, "issues", b"{}").unwrap(), None);
    }

    fn issues(action: &str, state: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "action": action,
            "issue": {
                "number": 12,
                "title": "ログインが落ちる",
                "body": "手順",
                "state": state,
                "html_url": "https://example.org/git/org/app/issues/12",
                "updated_at": "2026-12-01T00:00:00Z",
            },
            "repository": repository(),
            "sender": user(),
        }))
        .unwrap()
    }

    #[test]
    fn issues_events_become_issue_events_and_deleted_is_dropped() {
        let Some(ForgeEvent::Issue {
            repo,
            number,
            title,
            body,
            closed,
            ..
        }) = normalize(HOST_URL, "issues", &issues("closed", "closed")).unwrap()
        else {
            panic!("expected an issue event");
        };
        assert_eq!(repo.host_url, HOST_URL);
        assert_eq!(
            (repo.repo_owner.as_str(), repo.repo_name.as_str()),
            ("org", "app")
        );
        assert_eq!(
            (number, title.as_str(), body.as_str(), closed),
            (12, "ログインが落ちる", "手順", true)
        );

        for action in ["deleted", "assigned", "label_updated"] {
            assert_eq!(
                normalize(HOST_URL, "issues", &issues(action, "open")).unwrap(),
                None
            );
        }
        // 処理する action で項目が欠けるのは誤り
        assert!(normalize(HOST_URL, "issues", br#"{"action":"opened"}"#).is_err());
    }

    fn ref_payload(ref_type: &str, name: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "ref": name,
            "ref_type": ref_type,
            "repository": repository(),
            "sender": user(),
        }))
        .unwrap()
    }

    #[test]
    fn branches_are_normalized_and_tags_are_ignored() {
        let Some(ForgeEvent::BranchCreated {
            branch, html_url, ..
        }) = normalize(HOST_URL, "create", &ref_payload("branch", "feat/a#1%")).unwrap()
        else {
            panic!("create");
        };
        assert_eq!(branch, "feat/a#1%");
        assert_eq!(
            html_url,
            "https://example.org/git/org/app/src/branch/feat/a%231%25"
        );
        assert!(matches!(
            normalize(HOST_URL, "delete", &ref_payload("branch", "feat")).unwrap(),
            Some(ForgeEvent::BranchDeleted { .. })
        ));
        assert_eq!(
            normalize(HOST_URL, "create", &ref_payload("tag", "v1")).unwrap(),
            None
        );
        assert_eq!(
            normalize(HOST_URL, "delete", b"{\"ref_type\":\"tag\"}").unwrap(),
            None
        );
    }

    #[test]
    fn host_url_is_the_longest_allowed_prefix() {
        let instance = |url: &str| common::settings::ForgejoInstanceSettings {
            url: url.to_string(),
            client_id: String::new(),
            client_secret: String::new(),
            bot_token: String::new(),
        };
        let settings = ForgejoSettings {
            instances: vec![
                instance("https://example.org"),
                instance("https://example.org/git"),
            ],
            token_encryption_key: String::new(),
            frontend_base_url: String::new(),
            webhook_url: String::new(),
        };
        assert_eq!(
            host_url_for(&settings, "https://example.org/git/org/app"),
            Some("https://example.org/git")
        );
        assert_eq!(
            host_url_for(&settings, "https://example.org/org/app"),
            Some("https://example.org")
        );
        assert_eq!(
            host_url_for(&settings, "https://example.org.evil/x/y"),
            None
        );
        assert_eq!(host_url_for(&settings, "https://other.example/x/y"), None);
    }
}
