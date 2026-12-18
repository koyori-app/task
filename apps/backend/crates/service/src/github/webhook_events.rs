//! GitHub の webhook ペイロードを正規化イベントへ変換する受信口
//! （docs/dev/features/tasks/github-tasks/webhook.md）。
//!
//! GitHub 固有の語彙（installation / sender / pusher 等）はここから外へ出さない。
//! 変換後の型に無いフィールドは、ジョブにもタスク側の処理にも届かない。

// 受け入れ条件（docs/dev/features/tasks/github-tasks/webhook.md から移した。テストの無い条件はページの「未実装と既知の制限」に残す）
// - GitHub 受信エンドポイントの変換: `push` / `pull_request`（各 action）/ `create` / `delete` の実ペイロード（fixture）が正規化イベントになる
// - `installation` 等のホスト固有フィールドが正規化イベントに漏れていない（構造体に無いので型で担保）

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::forge::events::{ForgeCommit, ForgeEvent, ForgeRepo, PrAction};
use crate::forge::pull_requests::{HeadRepo, PullRequestSnapshot};

pub const HOST: &str = "github";
/// GitHub App の連携先は github.com だけなので固定する
pub const HOST_URL: &str = "https://github.com";

/// GitHub が push の `commits` に載せる最大件数。
///
/// 「The array includes a maximum of 2048 commits.」
/// <https://docs.github.com/en/webhooks/webhook-events-and-payloads#push>
///
/// ここに達した push は残りが欠けているので、ワーカーが API で取り直す。
/// ペイロードには総件数を示すフィールドが無いため、この件数そのものを合図に使う。
const COMMITS_MAX: usize = 2048;

#[derive(Deserialize)]
struct PushPayload {
    #[serde(rename = "ref")]
    ref_name: String,
    #[serde(default)]
    forced: bool,
    /// ブランチを作った push。`before` はゼロ SHA になる
    #[serde(default)]
    created: bool,
    /// push 前の ref の先頭コミット
    #[serde(default)]
    before: String,
    /// push 後の ref の先頭コミット
    after: String,
    repository: PushRepository,
    #[serde(default)]
    commits: Vec<PushCommit>,
}

#[derive(Deserialize)]
struct PushRepository {
    name: String,
    owner: PushOwner,
}

#[derive(Deserialize)]
struct PushOwner {
    login: String,
}

#[derive(Deserialize)]
struct PushCommit {
    id: String,
    message: String,
    timestamp: DateTime<Utc>,
    url: String,
    author: PushCommitAuthor,
}

#[derive(Deserialize)]
struct PushCommitAuthor {
    name: String,
    /// 作者のメールアドレスが GitHub アカウントに結び付いているときだけ入る
    #[serde(default)]
    username: Option<String>,
}

/// 比較の起点に使える `before` か。
///
/// ブランチを作った push の `before` はゼロ SHA で、比較の起点にならない。
/// `created` が無いホストや古いペイロードでも弾けるよう、値そのものも見る。
fn comparable_sha(before: &str, created: bool) -> Option<String> {
    if created || before.is_empty() || before.chars().all(|c| c == '0') {
        return None;
    }
    Some(before.to_ascii_lowercase())
}

/// `push` イベントを正規化する。
pub fn push_event(payload: &serde_json::Value) -> Result<ForgeEvent, serde_json::Error> {
    let push = PushPayload::deserialize(payload)?;
    Ok(ForgeEvent::Push {
        repo: ForgeRepo {
            host: HOST.to_string(),
            host_url: HOST_URL.to_string(),
            repo_owner: push.repository.owner.login,
            repo_name: push.repository.name,
        },
        ref_name: push.ref_name,
        forced: push.forced,
        before: comparable_sha(&push.before, push.created),
        after: push.after.to_ascii_lowercase(),
        commits_truncated: push.commits.len() >= COMMITS_MAX,
        commits: push
            .commits
            .into_iter()
            .map(|c| ForgeCommit {
                sha: c.id.to_ascii_lowercase(),
                message: c.message,
                author_handle: c.author.username.unwrap_or_default(),
                author_name: c.author.name,
                committed_at: c.timestamp,
                html_url: c.url,
            })
            .collect(),
    })
}

/// GitHub の PR オブジェクト（webhook の `pull_request` と REST の `GET /pulls/{number}` で同じ形）。
#[derive(Deserialize)]
pub(crate) struct GithubPullRequest {
    number: i32,
    title: String,
    /// 本文が空の PR は `null` で届く
    #[serde(default)]
    body: Option<String>,
    user: PushOwner,
    state: String,
    #[serde(default)]
    draft: Option<bool>,
    #[serde(default)]
    merged_at: Option<DateTime<Utc>>,
    head: GithubPullRequestHead,
    html_url: String,
    updated_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct GithubPullRequestHead {
    sha: String,
    #[serde(rename = "ref")]
    ref_name: String,
    /// フォークが消えていると `null`
    #[serde(default)]
    repo: Option<GithubHeadRepository>,
}

#[derive(Deserialize)]
struct GithubHeadRepository {
    name: String,
    owner: PushOwner,
}

impl GithubPullRequest {
    pub(crate) fn into_snapshot(self) -> PullRequestSnapshot {
        PullRequestSnapshot {
            title: self.title,
            body: self.body.unwrap_or_default(),
            author_handle: self.user.login,
            state: self.state,
            draft: self.draft,
            merged_at: self.merged_at,
            head_sha: self.head.sha.to_ascii_lowercase(),
            head_branch: self.head.ref_name,
            head_repo: self.head.repo.map(|repo| HeadRepo {
                owner: repo.owner.login,
                name: repo.name,
            }),
            html_url: self.html_url,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Deserialize)]
struct PullRequestPayload {
    pull_request: GithubPullRequest,
    repository: PushRepository,
}

/// `pull_request` イベントを正規化する。処理しない action（`labeled` 等）は `None`。
pub fn pull_request_event(
    payload: &serde_json::Value,
) -> Result<Option<ForgeEvent>, serde_json::Error> {
    // 処理しない action のペイロードは形を問わない（解釈できなくても 400 にしない）
    let action = match payload.get("action").and_then(|a| a.as_str()) {
        Some("opened") => PrAction::Opened,
        Some("ready_for_review") => PrAction::ReadyForReview,
        Some("converted_to_draft") => PrAction::ConvertedToDraft,
        Some("edited") => PrAction::Edited,
        Some("synchronize") => PrAction::Synchronize,
        Some("reopened") => PrAction::Reopened,
        Some("closed") => PrAction::Closed { merged: false },
        _ => return Ok(None),
    };
    let PullRequestPayload {
        pull_request,
        repository,
    } = PullRequestPayload::deserialize(payload)?;
    let action = match action {
        PrAction::Closed { .. } => PrAction::Closed {
            merged: pull_request.merged_at.is_some(),
        },
        action => action,
    };
    let number = pull_request.number;
    let pr = pull_request.into_snapshot();
    Ok(Some(ForgeEvent::PullRequest {
        repo: ForgeRepo {
            host: HOST.to_string(),
            host_url: HOST_URL.to_string(),
            repo_owner: repository.owner.login,
            repo_name: repository.name,
        },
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
    }))
}

#[derive(Deserialize)]
struct RefPayload {
    #[serde(rename = "ref")]
    ref_name: String,
    repository: RefRepository,
}

#[derive(Deserialize)]
struct RefRepository {
    name: String,
    owner: PushOwner,
    html_url: String,
}

/// `create` / `delete` イベントのうちブランチのものを正規化する。タグ（`ref_type = tag`）は `None`。
pub fn branch_event(
    payload: &serde_json::Value,
    created: bool,
) -> Result<Option<ForgeEvent>, serde_json::Error> {
    // タグのペイロードは形を問わない（解釈できなくても 400 にしない）
    if payload.get("ref_type").and_then(|t| t.as_str()) != Some("branch") {
        return Ok(None);
    }
    let RefPayload {
        ref_name: branch,
        repository,
    } = RefPayload::deserialize(payload)?;
    let repo = ForgeRepo {
        host: HOST.to_string(),
        host_url: HOST_URL.to_string(),
        repo_owner: repository.owner.login,
        repo_name: repository.name,
    };
    Ok(Some(if created {
        ForgeEvent::BranchCreated {
            html_url: branch_url(&repository.html_url, &branch),
            repo,
            branch,
        }
    } else {
        ForgeEvent::BranchDeleted { repo, branch }
    }))
}

/// ブランチの URL。`#` `%` `?` などは ref 名に使えるので、`/` で区切った各要素をエンコードする
fn branch_url(repository_url: &str, branch: &str) -> String {
    let path: Vec<_> = branch.split('/').map(urlencoding::encode).collect();
    format!("{repository_url}/tree/{}", path.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GitHub の push ペイロード（関係するフィールドを残して削ったもの）
    fn push_fixture() -> serde_json::Value {
        serde_json::json!({
            "ref": "refs/heads/main",
            "before": "0000000000000000000000000000000000000000",
            "after": "A3F92C1E7B81D4000000000000000000000000AA",
            "created": false,
            "deleted": false,
            "forced": true,
            "repository": {
                "id": 1,
                "name": "backend",
                "full_name": "acme/backend",
                "html_url": "https://github.com/acme/backend",
                "owner": { "name": "acme", "login": "acme", "id": 10 }
            },
            "pusher": { "name": "yupix", "email": "yupix@example.com" },
            "sender": { "login": "yupix", "id": 20 },
            "installation": { "id": 30 },
            "commits": [
                {
                    "id": "A3F92C1E7B81D4000000000000000000000000AA",
                    "tree_id": "b1",
                    "distinct": true,
                    "message": "fix: トークン期限切れを修正 TASK-1\n\n本文",
                    "timestamp": "2026-09-10T12:00:00+09:00",
                    "url": "https://github.com/acme/backend/commit/a3f92c1e7b81d4000000000000000000000000aa",
                    "author": { "name": "Yupix", "email": "yupix@example.com", "username": "yupix" },
                    "committer": { "name": "GitHub", "email": "noreply@github.com", "username": "web-flow" },
                    "added": [], "removed": [], "modified": ["src/main.rs"]
                },
                {
                    "id": "e7b81d4000000000000000000000000000000bb",
                    "tree_id": "b2",
                    "distinct": true,
                    "message": "chore: 作者が GitHub アカウントに結び付いていない",
                    "timestamp": "2026-09-10T03:00:00Z",
                    "url": "https://github.com/acme/backend/commit/e7b81d4000000000000000000000000000000bb",
                    "author": { "name": "someone", "email": "someone@example.com" },
                    "committer": { "name": "someone", "email": "someone@example.com" },
                    "added": [], "removed": [], "modified": []
                }
            ],
            "head_commit": null
        })
    }

    #[test]
    fn push_payload_becomes_normalized_event() {
        let event = push_event(&push_fixture()).expect("convert push");
        assert_eq!(
            event,
            ForgeEvent::Push {
                repo: ForgeRepo {
                    host: "github".into(),
                    host_url: "https://github.com".into(),
                    repo_owner: "acme".into(),
                    repo_name: "backend".into(),
                },
                ref_name: "refs/heads/main".into(),
                forced: true,
                // 新しいブランチの push（ゼロ SHA）は比較の起点にしない
                before: None,
                after: "a3f92c1e7b81d4000000000000000000000000aa".into(),
                commits_truncated: false,
                commits: vec![
                    ForgeCommit {
                        sha: "a3f92c1e7b81d4000000000000000000000000aa".into(),
                        message: "fix: トークン期限切れを修正 TASK-1\n\n本文".into(),
                        author_handle: "yupix".into(),
                        author_name: "Yupix".into(),
                        // オフセット付きの時刻は UTC に揃える
                        committed_at: "2026-09-10T03:00:00Z".parse().unwrap(),
                        html_url: "https://github.com/acme/backend/commit/a3f92c1e7b81d4000000000000000000000000aa".into(),
                    },
                    ForgeCommit {
                        sha: "e7b81d4000000000000000000000000000000bb".into(),
                        message: "chore: 作者が GitHub アカウントに結び付いていない".into(),
                        author_handle: String::new(),
                        author_name: "someone".into(),
                        committed_at: "2026-09-10T03:00:00Z".parse().unwrap(),
                        html_url: "https://github.com/acme/backend/commit/e7b81d4000000000000000000000000000000bb".into(),
                    },
                ],
            }
        );
    }

    /// ブランチ削除の push は commits が空で届く
    #[test]
    fn push_without_commits_is_accepted() {
        let mut payload = push_fixture();
        payload["deleted"] = true.into();
        payload["commits"] = serde_json::json!([]);
        let ForgeEvent::Push { commits, .. } = push_event(&payload).expect("convert push") else {
            panic!("push");
        };
        assert!(commits.is_empty());
    }

    /// 既存ブランチへの push は `before` を比較の起点として持ち回る
    #[test]
    fn push_to_an_existing_branch_keeps_the_compare_base() {
        let mut payload = push_fixture();
        payload["before"] = "B17CD9000000000000000000000000000000000A".into();

        let ForgeEvent::Push { before, .. } = push_event(&payload).expect("convert push") else {
            panic!("push");
        };
        assert_eq!(
            before.as_deref(),
            Some("b17cd9000000000000000000000000000000000a")
        );
    }

    /// SHA-256 の repo の push（64 桁）も、切らずに小文字で取り込む。ブランチを作った push の
    /// `before` は 64 桁のゼロ SHA になるので、比較の起点にしない（長さで判じない）
    #[test]
    fn a_sha_256_push_keeps_every_digit() {
        let sha256 = "A3F92C1E7B81D4".repeat(5)[..64].to_string();
        let mut payload = push_fixture();
        payload["before"] = "B17CD9".repeat(11)[..64].to_string().into();
        payload["after"] = sha256.clone().into();
        payload["commits"][0]["id"] = sha256.clone().into();

        let ForgeEvent::Push {
            before,
            after,
            commits,
            ..
        } = push_event(&payload).expect("convert push")
        else {
            panic!("push");
        };
        assert_eq!(
            before.as_deref(),
            Some("b17cd9".repeat(11)[..64].to_string().as_str())
        );
        assert_eq!(after, sha256.to_ascii_lowercase());
        assert_eq!(commits[0].sha, sha256.to_ascii_lowercase());

        let mut created = push_fixture();
        created["before"] = "0".repeat(64).into();
        let ForgeEvent::Push { before, .. } = push_event(&created).expect("convert push") else {
            panic!("push");
        };
        assert!(before.is_none(), "64 桁のゼロ SHA は比較の起点にならない");
    }

    /// SHA-256 の repo の PR の head（64 桁）も、切らずに小文字で取り込む
    #[test]
    fn a_sha_256_pull_request_head_keeps_every_digit() {
        let sha256 = "A3F92C1E7B81D4".repeat(5)[..64].to_string();
        let mut payload = pull_request_fixture("synchronize");
        payload["pull_request"]["head"]["sha"] = sha256.clone().into();
        let Some(ForgeEvent::PullRequest { head_sha, .. }) =
            pull_request_event(&payload).expect("convert")
        else {
            panic!("pull_request");
        };
        assert_eq!(head_sha, sha256.to_ascii_lowercase());
    }

    /// ブランチを作った push は、ゼロ SHA でなくても `created` で比較の起点を落とす
    #[test]
    fn created_branch_has_no_compare_base() {
        let mut payload = push_fixture();
        payload["created"] = true.into();
        payload["before"] = "b17cd9000000000000000000000000000000000a".into();

        let ForgeEvent::Push { before, .. } = push_event(&payload).expect("convert push") else {
            panic!("push");
        };
        assert!(before.is_none());
    }

    /// 上限ちょうどで届いた push は、新しい側が欠けている合図として切り詰め扱いにする
    /// （ペイロードに総件数を示すフィールドが無いので、件数そのものを合図に使う）
    #[test]
    fn push_at_the_commit_cap_is_marked_truncated() {
        let mut payload = push_fixture();
        let commit = payload["commits"][0].clone();
        payload["commits"] = serde_json::Value::Array(vec![commit; COMMITS_MAX]);

        let ForgeEvent::Push {
            commits,
            commits_truncated,
            after,
            ..
        } = push_event(&payload).expect("convert push")
        else {
            panic!("push");
        };
        assert_eq!(commits.len(), COMMITS_MAX);
        assert!(commits_truncated, "上限に達した push は取り直しの対象");
        assert_eq!(after, "a3f92c1e7b81d4000000000000000000000000aa");
    }

    #[test]
    fn payload_missing_repository_is_rejected() {
        let mut payload = push_fixture();
        payload.as_object_mut().unwrap().remove("repository");
        assert!(push_event(&payload).is_err());
    }

    /// GitHub の pull_request ペイロード（関係するフィールドを残して削ったもの）
    fn pull_request_fixture(action: &str) -> serde_json::Value {
        serde_json::json!({
            "action": action,
            "number": 87,
            "pull_request": {
                "id": 1001,
                "number": 87,
                "state": "open",
                "locked": false,
                "title": "feat: OAuth 対応 TASK-42",
                "body": "Closes TASK-43",
                "user": { "login": "yupix", "id": 20 },
                "html_url": "https://github.com/acme/backend/pull/87",
                "created_at": "2026-09-10T03:00:00Z",
                "updated_at": "2026-09-10T12:00:00+09:00",
                "closed_at": null,
                "merged_at": null,
                "merged": false,
                "head": { "label": "acme:feat/TASK-42-oauth", "ref": "feat/TASK-42-oauth", "sha": "A3F92C1E7B81D4000000000000000000000000AA",
                          "repo": { "id": 2, "name": "backend-fork", "full_name": "someone/backend-fork", "owner": { "login": "someone", "id": 11 } } },
                "base": { "label": "acme:main", "ref": "main", "sha": "b17cd9000000000000000000000000000000000a" }
            },
            "repository": {
                "id": 1,
                "name": "backend",
                "full_name": "acme/backend",
                "owner": { "login": "acme", "id": 10 }
            },
            "sender": { "login": "yupix", "id": 20 },
            "installation": { "id": 30 }
        })
    }

    fn expected_pull_request(action: PrAction, state: &str, merged_at: Option<&str>) -> ForgeEvent {
        ForgeEvent::PullRequest {
            repo: ForgeRepo {
                host: "github".into(),
                host_url: "https://github.com".into(),
                repo_owner: "acme".into(),
                repo_name: "backend".into(),
            },
            action,
            number: 87,
            title: "feat: OAuth 対応 TASK-42".into(),
            body: "Closes TASK-43".into(),
            author_handle: "yupix".into(),
            state: state.into(),
            draft: None,
            merged_at: merged_at.map(|at| at.parse().unwrap()),
            head_sha: "a3f92c1e7b81d4000000000000000000000000aa".into(),
            head_branch: "feat/TASK-42-oauth".into(),
            // フォークからの PR では送り先（repo）と違うリポジトリになる
            head_repo: Some(HeadRepo {
                owner: "someone".into(),
                name: "backend-fork".into(),
            }),
            html_url: "https://github.com/acme/backend/pull/87".into(),
            // オフセット付きの時刻は UTC に揃える
            updated_at: "2026-09-10T03:00:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn draft_is_preserved() {
        for draft in [true, false] {
            let mut payload = pull_request_fixture("opened");
            payload["pull_request"]["draft"] = draft.into();
            let Some(ForgeEvent::PullRequest { draft: actual, .. }) =
                pull_request_event(&payload).unwrap()
            else {
                panic!("expected PR");
            };
            assert_eq!(actual, Some(draft));
        }
    }

    #[test]
    fn pull_request_actions_become_normalized_events() {
        for (action, expected) in [
            ("opened", PrAction::Opened),
            ("ready_for_review", PrAction::ReadyForReview),
            ("converted_to_draft", PrAction::ConvertedToDraft),
            ("edited", PrAction::Edited),
            ("synchronize", PrAction::Synchronize),
            ("reopened", PrAction::Reopened),
        ] {
            assert_eq!(
                pull_request_event(&pull_request_fixture(action)).expect("convert"),
                Some(expected_pull_request(expected, "open", None)),
                "action: {action}"
            );
        }
    }

    #[test]
    fn closed_pull_request_carries_whether_it_was_merged() {
        let mut merged = pull_request_fixture("closed");
        merged["pull_request"]["state"] = "closed".into();
        merged["pull_request"]["merged"] = true.into();
        merged["pull_request"]["merged_at"] = "2026-09-10T03:00:00Z".into();
        assert_eq!(
            pull_request_event(&merged).expect("convert"),
            Some(expected_pull_request(
                PrAction::Closed { merged: true },
                "closed",
                Some("2026-09-10T03:00:00Z")
            ))
        );

        let mut unmerged = pull_request_fixture("closed");
        unmerged["pull_request"]["state"] = "closed".into();
        assert_eq!(
            pull_request_event(&unmerged).expect("convert"),
            Some(expected_pull_request(
                PrAction::Closed { merged: false },
                "closed",
                None
            ))
        );
    }

    /// 本文が空の PR は `body: null` で届く
    #[test]
    fn pull_request_without_body_has_empty_body() {
        let mut payload = pull_request_fixture("opened");
        payload["pull_request"]["body"] = serde_json::Value::Null;
        let Some(ForgeEvent::PullRequest { body, .. }) =
            pull_request_event(&payload).expect("convert")
        else {
            panic!("pull request event");
        };
        assert_eq!(body, "");
    }

    /// フォークが消えた PR は `head.repo: null` で届く
    #[test]
    fn pull_request_from_deleted_fork_has_no_head_repo() {
        let mut payload = pull_request_fixture("opened");
        payload["pull_request"]["head"]["repo"] = serde_json::Value::Null;
        let Some(ForgeEvent::PullRequest { head_repo, .. }) =
            pull_request_event(&payload).expect("convert")
        else {
            panic!("pull request event");
        };
        assert_eq!(head_repo, None);
    }

    /// 処理しない action は形を問わず捨てる（400 にしない）
    #[test]
    fn unhandled_pull_request_actions_are_ignored() {
        assert_eq!(
            pull_request_event(&pull_request_fixture("labeled")).expect("convert"),
            None
        );
        assert_eq!(
            pull_request_event(&serde_json::json!({ "action": "assigned" })).expect("convert"),
            None
        );
    }

    /// GitHub の create / delete ペイロード（関係するフィールドを残して削ったもの）
    fn ref_fixture(ref_type: &str) -> serde_json::Value {
        serde_json::json!({
            "ref": "feat/TASK-12-foo",
            "ref_type": ref_type,
            "master_branch": "main",
            "description": null,
            "pusher_type": "user",
            "repository": {
                "id": 1,
                "name": "backend",
                "full_name": "acme/backend",
                "html_url": "https://github.com/acme/backend",
                "owner": { "login": "acme", "id": 10 }
            },
            "sender": { "login": "yupix", "id": 20 },
            "installation": { "id": 30 }
        })
    }

    #[test]
    fn branch_create_and_delete_become_normalized_events() {
        let repo = ForgeRepo {
            host: "github".into(),
            host_url: "https://github.com".into(),
            repo_owner: "acme".into(),
            repo_name: "backend".into(),
        };
        assert_eq!(
            branch_event(&ref_fixture("branch"), true).expect("convert"),
            Some(ForgeEvent::BranchCreated {
                repo: repo.clone(),
                branch: "feat/TASK-12-foo".into(),
                html_url: "https://github.com/acme/backend/tree/feat/TASK-12-foo".into(),
            })
        );
        // delete のペイロードには master_branch / description が無い
        let mut deleted = ref_fixture("branch");
        let object = deleted.as_object_mut().unwrap();
        object.remove("master_branch");
        object.remove("description");
        assert_eq!(
            branch_event(&deleted, false).expect("convert"),
            Some(ForgeEvent::BranchDeleted {
                repo,
                branch: "feat/TASK-12-foo".into(),
            })
        );
    }

    #[test]
    fn branch_url_encodes_each_path_segment() {
        for (branch, url) in [
            (
                "feat/TASK-12#qa",
                "https://github.com/acme/backend/tree/feat/TASK-12%23qa",
            ),
            (
                "feat/100%-done",
                "https://github.com/acme/backend/tree/feat/100%25-done",
            ),
        ] {
            let mut payload = ref_fixture("branch");
            payload["ref"] = branch.into();
            let Some(ForgeEvent::BranchCreated { html_url, .. }) =
                branch_event(&payload, true).expect("convert")
            else {
                panic!("branch event expected");
            };
            assert_eq!(html_url, url);
        }
    }

    #[test]
    fn tag_create_and_delete_are_ignored() {
        assert_eq!(
            branch_event(&ref_fixture("tag"), true).expect("convert"),
            None
        );
        assert_eq!(
            branch_event(&ref_fixture("tag"), false).expect("convert"),
            None
        );
        assert_eq!(
            branch_event(&serde_json::json!({ "ref_type": "tag" }), true).expect("convert"),
            None
        );
    }

    #[test]
    fn branch_payload_missing_repository_is_rejected() {
        let mut payload = ref_fixture("branch");
        payload.as_object_mut().unwrap().remove("repository");
        assert!(branch_event(&payload, true).is_err());
    }
}
