//! GitLab の Webhook のペイロードを、ホスト中立のイベント（`forge::events`）へ正規化する。
//!
//! 署名の検めは [`crate::gitlab::webhook`] が先に済ませる。ここは本文を初めて JSON として読み、
//! どの event・action を処理するかと、task の型への写し方を置く。
//!
//! 型の外れる本文は [`Dropped`] にする。理由は決め打ちの字だけで、本文の値を含めない
//! （serde の誤りの文は値を引くので、そのまま外へ出さない）。
//!
//! repo の名前と URL は、本文ではなく連携の行（`ForgeRepo`）から組み立てる。

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::forge::events::{ForgeCommit, ForgeEvent, ForgeRepo, PrAction};
use crate::forge::pull_requests::{HeadRepo, PullRequestSnapshot, head_is_in_repo};
use crate::gitlab::client::MergeRequest;
use crate::gitlab::projects::split_path_with_namespace;

/// 捨てた理由。ログに出してよい決め打ちの字だけを持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dropped(pub &'static str);

/// 本文を JSON として読む。
pub fn parse(body: &[u8]) -> Result<Value, Dropped> {
    serde_json::from_slice(body).map_err(|_| Dropped("body is not JSON"))
}

/// 本文の `project.id` と `project.path_with_namespace`。改名・移動の検知と、配信の宛先の確認に使う。
pub fn project_of(body: &Value) -> Option<(i64, &str)> {
    let project = body.get("project")?;
    Some((
        project.get("id")?.as_i64()?,
        project.get("path_with_namespace")?.as_str()?,
    ))
}

/// 本文を正規化する。処理しない event・action は空、処理する形なのに型が外れるときは [`Dropped`]。
///
/// `repo` は連携の行から作った識別、`repo_id` はその GitLab のプロジェクトの id。
/// Issue は番号（`iid`）だけを運び、ジョブが bot で取り直す。機密の Issue・Task などの
/// work item・note（MR の note を含む）・tag と、MR の承認は扱わない。
pub fn normalize(repo: &ForgeRepo, repo_id: i64, body: &Value) -> Result<Vec<ForgeEvent>, Dropped> {
    match body.get("object_kind").and_then(Value::as_str) {
        Some("push") => push(repo, body),
        Some("merge_request") => merge_request(repo, repo_id, body),
        Some("issue") => issue(repo, body),
        Some(_) => Ok(Vec::new()),
        None => Err(Dropped("object_kind is missing")),
    }
}

fn read<T: DeserializeOwned>(value: Option<&Value>, reason: &'static str) -> Result<T, Dropped> {
    T::deserialize(value.ok_or(Dropped(reason))?).map_err(|_| Dropped(reason))
}

/// 40 桁（SHA-1）か 64 桁（SHA-256）の 16 進を、小文字にして返す。
fn sha(value: &str) -> Result<String, Dropped> {
    if matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(Dropped("commit SHA is not 40 or 64 hex digits"))
    }
}

/// GitLab の時刻の字。RFC 3339 のほかに `2013-12-03 17:23:34 UTC` の形も届く。
fn time(value: &str) -> Result<DateTime<Utc>, Dropped> {
    DateTime::parse_from_rfc3339(value)
        .or_else(|_| DateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S %z"))
        .map(|at| at.with_timezone(&Utc))
        .or_else(|_| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S UTC")
                .map(|at| at.and_utc())
        })
        .map_err(|_| Dropped("timestamp is not readable"))
}

/// MR の番号。画面の `!12` の `iid` で、インスタンス全体の `id` ではない。
fn number(iid: i64) -> Result<i32, Dropped> {
    i32::try_from(iid)
        .ok()
        .filter(|n| *n > 0)
        .ok_or(Dropped("merge request iid is out of range"))
}

/// `/` で区切った各要素をエンコードする（`#` `%` `?` などは ref 名に使える）。
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(urlencoding::encode)
        .collect::<Vec<_>>()
        .join("/")
}

fn repo_url(repo: &ForgeRepo) -> String {
    format!(
        "{}/{}/{}",
        repo.host_url,
        encode_path(&repo.repo_owner),
        encode_path(&repo.repo_name)
    )
}

/// MR の画面の URL。`host_url` のサブパスと、入れ子の group を含む名前空間を保つ。
pub fn merge_request_url(repo: &ForgeRepo, number: i32) -> String {
    format!("{}/-/merge_requests/{number}", repo_url(repo))
}

#[derive(Deserialize)]
struct Push {
    #[serde(rename = "ref")]
    ref_name: String,
    before: String,
    after: String,
    total_commits_count: u64,
    commits: Vec<PushCommit>,
}

#[derive(Deserialize)]
struct PushCommit {
    id: String,
    message: String,
    timestamp: String,
    author: CommitAuthor,
}

#[derive(Deserialize)]
struct CommitAuthor {
    name: String,
}

fn is_zero(sha: &str) -> bool {
    sha.bytes().all(|b| b == b'0')
}

/// GitLab にはブランチの作成と削除の event が無く、`before` か `after` がゼロの push で届く。
fn push(repo: &ForgeRepo, body: &Value) -> Result<Vec<ForgeEvent>, Dropped> {
    let push: Push = read(Some(body), "push payload has an unexpected shape")?;
    let Some(branch) = push.ref_name.strip_prefix("refs/heads/") else {
        return Err(Dropped("push ref is not a branch"));
    };
    if branch.is_empty() {
        return Err(Dropped("push ref is not a branch"));
    }
    let before = sha(&push.before)?;
    let after = sha(&push.after)?;
    if is_zero(&after) {
        return Ok(vec![ForgeEvent::BranchDeleted {
            repo: repo.clone(),
            branch: branch.to_string(),
        }]);
    }
    let url = repo_url(repo);
    let mut events = Vec::new();
    let before = if is_zero(&before) {
        events.push(ForgeEvent::BranchCreated {
            repo: repo.clone(),
            branch: branch.to_string(),
            html_url: format!("{url}/-/tree/{}", encode_path(branch)),
        });
        None
    } else {
        Some(before)
    };
    let commits_truncated = push.total_commits_count > push.commits.len() as u64;
    let commits = push
        .commits
        .into_iter()
        .map(|commit| {
            let id = sha(&commit.id)?;
            Ok(ForgeCommit {
                html_url: format!("{url}/-/commit/{id}"),
                sha: id,
                message: commit.message,
                // 本文の作者には login が無い（`user_username` は push した人で、作者ではない）
                author_handle: String::new(),
                author_name: commit.author.name,
                committed_at: time(&commit.timestamp)?,
            })
        })
        .collect::<Result<Vec<_>, Dropped>>()?;
    // 新しいブランチをコミット無しで作った push は、ブランチの作成だけ
    if !commits.is_empty() {
        events.push(ForgeEvent::Push {
            repo: repo.clone(),
            ref_name: push.ref_name.clone(),
            // GitLab の push には force かどうかが載らない
            forced: false,
            before,
            after,
            commits_truncated,
            commits,
        });
    }
    Ok(events)
}

#[derive(Deserialize)]
struct User {
    id: i64,
    username: String,
}

#[derive(Deserialize)]
struct Attributes {
    iid: i64,
    title: String,
    #[serde(default)]
    description: Option<String>,
    state: String,
    draft: bool,
    author_id: i64,
    source_branch: String,
    #[serde(default)]
    source_project_id: Option<i64>,
    /// フォークが消えていると `null`
    #[serde(default)]
    source: Option<SourceProject>,
    last_commit: LastCommit,
    updated_at: String,
    #[serde(default)]
    merged_at: Option<String>,
    /// コードが変わった `update` にだけ付く
    #[serde(default)]
    oldrev: Option<String>,
}

#[derive(Deserialize)]
struct SourceProject {
    path_with_namespace: String,
}

#[derive(Deserialize)]
struct LastCommit {
    id: String,
}

#[derive(Deserialize)]
struct DraftChange {
    previous: bool,
    current: bool,
}

/// head のリポジトリ。送り先と同じ名前になるのは、プロジェクトの ID が一致したときだけ。
///
/// パスは改名の後に別のプロジェクトへ割り当てられるので、`fork`（配信か控えの値。表示に使う）が
/// 送り先と同名でも ID が違えば分からない扱いにする。
fn head_repo(
    repo: &ForgeRepo,
    repo_id: i64,
    source_project_id: Option<i64>,
    fork: Option<HeadRepo>,
) -> Option<HeadRepo> {
    if source_project_id == Some(repo_id) {
        return Some(HeadRepo {
            owner: repo.repo_owner.clone(),
            name: repo.repo_name.clone(),
        });
    }
    fork.filter(|fork| !head_is_in_repo(Some(fork), repo))
}

fn merge_request(repo: &ForgeRepo, repo_id: i64, body: &Value) -> Result<Vec<ForgeEvent>, Dropped> {
    let attributes = body.get("object_attributes");
    let action = attributes
        .and_then(|a| a.get("action"))
        .and_then(Value::as_str)
        .ok_or(Dropped("merge request action is missing"))?;
    if !matches!(action, "open" | "update" | "close" | "reopen" | "merge") {
        return Ok(Vec::new());
    }
    let mr: Attributes = read(attributes, "merge request payload has an unexpected shape")?;
    let user: User = read(
        body.get("user"),
        "merge request user has an unexpected shape",
    )?;
    let updated_at = time(&mr.updated_at)?;
    let merged_at = mr.merged_at.as_deref().map(time).transpose()?;
    let action = match action {
        "open" => PrAction::Opened,
        "close" => PrAction::Closed { merged: false },
        "reopen" => PrAction::Reopened,
        "merge" => PrAction::Closed { merged: true },
        _ => update_action(&mr, body)?,
    };
    let state = match mr.state.as_str() {
        // `locked` はマージの途中の一時の状態
        "opened" | "locked" => "open",
        "closed" | "merged" => "closed",
        _ => return Err(Dropped("merge request state is unknown")),
    };
    let merged_at = if mr.state == "merged" || action == (PrAction::Closed { merged: true }) {
        merged_at.or(Some(updated_at))
    } else {
        None
    };
    let fork = mr
        .source
        .as_ref()
        .and_then(|source| split_path_with_namespace(&source.path_with_namespace))
        .map(|(owner, name)| HeadRepo { owner, name });
    let head_repo = head_repo(repo, repo_id, mr.source_project_id, fork);
    let number = number(mr.iid)?;
    Ok(vec![ForgeEvent::PullRequest {
        repo: repo.clone(),
        action,
        number,
        title: mr.title,
        body: mr.description.unwrap_or_default(),
        // 本文には作者の login が無い。event を起こした人が作者のときだけ分かる
        author_handle: if user.id == mr.author_id {
            user.username
        } else {
            String::new()
        },
        state: state.to_string(),
        draft: Some(mr.draft),
        merged_at,
        head_sha: sha(&mr.last_commit.id)?,
        head_branch: mr.source_branch,
        head_repo,
        html_url: merge_request_url(repo, number),
        updated_at,
    }])
}

/// `update` は、コードが変わったか（`oldrev`）、draft が切り替わったか（`changes.draft`）、
/// それ以外の編集かに分ける。両方のときはコミットの同期を優先する（draft の切り替わりは、
/// `apply_pull_request` が PR 行との差でも見る）。
fn update_action(mr: &Attributes, body: &Value) -> Result<PrAction, Dropped> {
    if mr.oldrev.is_some() {
        return Ok(PrAction::Synchronize);
    }
    let Some(draft) = body.get("changes").and_then(|c| c.get("draft")) else {
        return Ok(PrAction::Edited);
    };
    let draft: DraftChange = read(Some(draft), "draft change has an unexpected shape")?;
    Ok(match (draft.previous, draft.current) {
        (true, false) => PrAction::ReadyForReview,
        (false, true) => PrAction::ConvertedToDraft,
        _ => PrAction::Edited,
    })
}

/// Issue と Service Desk の Issue は `object_attributes.type` が `Issue`（webhook events の頁の
/// Work item events）。機密の配信はここでも捨てる（取り直した答えでもう一度確かめる）。
fn issue(repo: &ForgeRepo, body: &Value) -> Result<Vec<ForgeEvent>, Dropped> {
    #[derive(Deserialize)]
    struct Attributes {
        #[serde(rename = "type")]
        kind: String,
        action: String,
        iid: i64,
        #[serde(default)]
        confidential: bool,
    }
    let issue: Attributes = read(
        body.get("object_attributes"),
        "issue payload has an unexpected shape",
    )?;
    if body.get("event_type").and_then(Value::as_str) == Some("confidential_issue")
        || issue.confidential
        || issue.kind != "Issue"
        || !matches!(
            issue.action.as_str(),
            "open" | "update" | "close" | "reopen"
        )
    {
        return Ok(Vec::new());
    }
    Ok(vec![ForgeEvent::Issue {
        repo: repo.clone(),
        number: i32::try_from(issue.iid)
            .ok()
            .filter(|n| *n > 0)
            .ok_or(Dropped("issue iid is out of range"))?,
    }])
}

/// API で取り直した MR を、PR の共通処理に渡す形にする。API の応答は head の repo の path を
/// 持たないので、フォークの名前（`fork`）は配信か控えの値を引き継ぐ。送り先と同じかは ID で決める。
pub fn snapshot(
    mr: MergeRequest,
    repo: &ForgeRepo,
    repo_id: i64,
    fork: Option<HeadRepo>,
) -> Option<PullRequestSnapshot> {
    let state = match mr.state.as_str() {
        "opened" | "locked" => "open",
        "closed" | "merged" => "closed",
        _ => return None,
    };
    Some(PullRequestSnapshot {
        title: mr.title,
        body: mr.description.unwrap_or_default(),
        author_handle: mr.author.username,
        state: state.to_string(),
        draft: Some(mr.draft),
        merged_at: (mr.state == "merged").then(|| mr.merged_at.unwrap_or(mr.updated_at)),
        head_sha: mr.sha?.to_ascii_lowercase(),
        head_branch: mr.source_branch,
        head_repo: head_repo(repo, repo_id, mr.source_project_id, fork),
        html_url: mr.web_url,
        updated_at: mr.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HOST_URL: &str = "https://gitlab.example.org/gl";
    const REPO_ID: i64 = 15;
    const SHA1: &str = "e59094b8de0f2f91abbe4760a52d9137260252d8";
    const SHA256: &str = "9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08";

    fn repo() -> ForgeRepo {
        ForgeRepo {
            host: "gitlab".into(),
            host_url: HOST_URL.into(),
            repo_owner: "group/sub".into(),
            repo_name: "app".into(),
        }
    }

    fn run(body: Value) -> Result<Vec<ForgeEvent>, Dropped> {
        normalize(&repo(), REPO_ID, &body)
    }

    fn one(body: Value) -> ForgeEvent {
        let mut events = run(body).expect("normalize");
        assert_eq!(events.len(), 1, "{events:?}");
        events.remove(0)
    }

    // 本文の形は GitLab の webhook events の頁の payload の例に沿う
    fn push(before: &str, after: &str, commits: &[&str], total: u64) -> Value {
        json!({
            "object_kind": "push",
            "event_name": "push",
            "before": before,
            "after": after,
            "ref": "refs/heads/feat/a#1",
            "user_username": "pusher",
            "project": { "id": REPO_ID, "path_with_namespace": "group/sub/app" },
            "commits": commits.iter().map(|id| json!({
                "id": id,
                "message": "fix: TASK-1",
                "timestamp": "2012-01-03T23:36:29+02:00",
                "url": "https://elsewhere.example/ignored",
                "author": { "name": "Jordi", "email": "jordi@example.org" },
            })).collect::<Vec<_>>(),
            "total_commits_count": total,
        })
    }

    #[test]
    fn push_maps_commits_and_builds_urls_from_the_integration() {
        let ForgeEvent::Push {
            repo,
            ref_name,
            before,
            after,
            commits_truncated,
            commits,
            forced,
        } = one(push(SHA1, SHA256, &[SHA256], 1))
        else {
            panic!("push");
        };
        assert_eq!(repo.repo_owner, "group/sub");
        assert_eq!(ref_name, "refs/heads/feat/a#1");
        assert_eq!(before.as_deref(), Some(SHA1));
        assert_eq!(after, SHA256.to_ascii_lowercase());
        assert!(!commits_truncated);
        assert!(!forced);
        assert_eq!(commits[0].sha, SHA256.to_ascii_lowercase());
        assert_eq!(
            commits[0].html_url,
            format!(
                "{HOST_URL}/group/sub/app/-/commit/{}",
                SHA256.to_ascii_lowercase()
            )
        );
        assert_eq!(commits[0].author_handle, "");
        assert_eq!(commits[0].author_name, "Jordi");
        assert_eq!(
            commits[0].committed_at.to_rfc3339(),
            "2012-01-03T21:36:29+00:00"
        );
    }

    #[test]
    fn push_marks_truncation_by_the_total_count() {
        let ForgeEvent::Push {
            commits_truncated, ..
        } = one(push(SHA1, SHA1, &[SHA1], 21))
        else {
            panic!("push");
        };
        assert!(commits_truncated);
    }

    #[test]
    fn zero_before_creates_the_branch_and_zero_after_deletes_it() {
        for zero in ["0".repeat(40), "0".repeat(64)] {
            let events = run(push(&zero, SHA1, &[SHA1], 1)).unwrap();
            let [
                ForgeEvent::BranchCreated {
                    branch, html_url, ..
                },
                ForgeEvent::Push { before, .. },
            ] = events.as_slice()
            else {
                panic!("{events:?}");
            };
            assert_eq!(branch, "feat/a#1");
            assert_eq!(
                html_url,
                &format!("{HOST_URL}/group/sub/app/-/tree/feat/a%231")
            );
            assert_eq!(before, &None);

            // コミットの無い新しいブランチは作成だけ
            assert!(matches!(
                one(push(&zero, SHA1, &[], 0)),
                ForgeEvent::BranchCreated { .. }
            ));
            assert!(matches!(
                one(push(SHA1, &zero, &[], 0)),
                ForgeEvent::BranchDeleted { .. }
            ));
        }
    }

    fn mr(action: &str) -> Value {
        json!({
            "object_kind": "merge_request",
            "event_type": "merge_request",
            "user": { "id": 1, "username": "alice" },
            "project": { "id": REPO_ID, "path_with_namespace": "group/sub/app" },
            "object_attributes": {
                // `id` はインスタンス全体の番号で、MR の番号は `iid`
                "id": 93,
                "iid": 16,
                "action": action,
                "title": "feat: TASK-1",
                "description": "本文",
                "state": "opened",
                "draft": false,
                "author_id": 1,
                "source_branch": "feat/TASK-1",
                "source_project_id": REPO_ID,
                "last_commit": { "id": SHA256 },
                "updated_at": "2026-01-16T05:56:25.000Z",
                "merged_at": null,
                "url": "https://elsewhere.example/ignored",
            },
            "changes": {},
        })
    }

    fn pr_action(body: Value) -> PrAction {
        let ForgeEvent::PullRequest { action, .. } = one(body) else {
            panic!("pull request");
        };
        action
    }

    #[test]
    fn merge_request_fields_use_iid_and_the_integration() {
        let ForgeEvent::PullRequest {
            repo,
            action,
            number,
            title,
            body,
            author_handle,
            state,
            draft,
            merged_at,
            head_sha,
            head_branch,
            head_repo,
            html_url,
            updated_at,
        } = one(mr("open"))
        else {
            panic!("pull request");
        };
        assert_eq!(repo.repo_owner, "group/sub");
        assert_eq!(action, PrAction::Opened);
        assert_eq!(number, 16);
        assert_eq!((title.as_str(), body.as_str()), ("feat: TASK-1", "本文"));
        assert_eq!(author_handle, "alice");
        assert_eq!((state.as_str(), draft), ("open", Some(false)));
        assert_eq!(merged_at, None);
        assert_eq!(head_sha, SHA256.to_ascii_lowercase());
        assert_eq!(head_branch, "feat/TASK-1");
        assert_eq!(
            head_repo,
            Some(HeadRepo {
                owner: "group/sub".into(),
                name: "app".into()
            })
        );
        assert_eq!(
            html_url,
            format!("{HOST_URL}/group/sub/app/-/merge_requests/16")
        );
        assert_eq!(updated_at.to_rfc3339(), "2026-01-16T05:56:25+00:00");
    }

    #[test]
    fn merge_request_actions_map_to_pr_actions() {
        assert_eq!(pr_action(mr("open")), PrAction::Opened);
        assert_eq!(pr_action(mr("reopen")), PrAction::Reopened);
        assert_eq!(pr_action(mr("update")), PrAction::Edited);

        let mut pushed = mr("update");
        pushed["object_attributes"]["oldrev"] = json!(SHA1);
        pushed["changes"] = json!({ "draft": { "previous": true, "current": false } });
        assert_eq!(pr_action(pushed), PrAction::Synchronize);

        for (previous, current, expected) in [
            (true, false, PrAction::ReadyForReview),
            (false, true, PrAction::ConvertedToDraft),
            (false, false, PrAction::Edited),
        ] {
            let mut body = mr("update");
            body["changes"] = json!({ "draft": { "previous": previous, "current": current } });
            assert_eq!(pr_action(body), expected);
        }

        let mut closed = mr("close");
        closed["object_attributes"]["state"] = json!("closed");
        let ForgeEvent::PullRequest {
            action,
            state,
            merged_at,
            ..
        } = one(closed)
        else {
            panic!("close");
        };
        assert_eq!(action, PrAction::Closed { merged: false });
        assert_eq!((state.as_str(), merged_at), ("closed", None));

        let mut merged = mr("merge");
        merged["object_attributes"]["state"] = json!("merged");
        merged["object_attributes"]["merged_at"] = json!("2026-01-16 06:00:00 UTC");
        let ForgeEvent::PullRequest {
            action,
            state,
            merged_at,
            ..
        } = one(merged.clone())
        else {
            panic!("merge");
        };
        assert_eq!(action, PrAction::Closed { merged: true });
        assert_eq!(state, "closed");
        assert_eq!(merged_at.unwrap().to_rfc3339(), "2026-01-16T06:00:00+00:00");
        // `merged_at` が無くても、マージはマージ
        merged["object_attributes"]["merged_at"] = Value::Null;
        let ForgeEvent::PullRequest {
            merged_at,
            updated_at,
            ..
        } = one(merged)
        else {
            panic!("merge");
        };
        assert_eq!(merged_at, Some(updated_at));
    }

    #[test]
    fn fork_head_is_read_from_the_source_project_and_unknown_author_is_empty() {
        let mut body = mr("update");
        body["user"] = json!({ "id": 2, "username": "bob" });
        body["object_attributes"]["source_project_id"] = json!(99);
        body["object_attributes"]["source"] =
            json!({ "path_with_namespace": "forker/nested/app-fork" });
        let ForgeEvent::PullRequest {
            head_repo,
            author_handle,
            ..
        } = one(body.clone())
        else {
            panic!("pull request");
        };
        assert_eq!(
            head_repo,
            Some(HeadRepo {
                owner: "forker/nested".into(),
                name: "app-fork".into()
            })
        );
        assert_eq!(author_handle, "");
        body["object_attributes"]["source"] = Value::Null;
        let ForgeEvent::PullRequest { head_repo, .. } = one(body) else {
            panic!("pull request");
        };
        assert_eq!(head_repo, None);
    }

    #[test]
    fn head_repo_is_the_target_only_when_the_project_id_matches() {
        let named = |owner: &str, name: &str| {
            Some(HeadRepo {
                owner: owner.into(),
                name: name.into(),
            })
        };
        let target = named("group/sub", "app");
        let fork = named("forker", "app");
        // 改名で空いたパスを使う別のプロジェクト
        let same_name = named("Group/Sub", "App");
        for (id, given, expected) in [
            (Some(REPO_ID), None, target.clone()),
            (Some(REPO_ID), fork.clone(), target.clone()),
            (Some(99), fork.clone(), fork.clone()),
            (Some(99), same_name.clone(), None),
            (Some(99), None, None),
            (None, fork.clone(), fork.clone()),
            (None, same_name, None),
        ] {
            assert_eq!(
                head_repo(&repo(), REPO_ID, id, given.clone()),
                expected,
                "{id:?} {given:?}"
            );
        }
    }

    #[test]
    fn approvals_notes_issues_and_tags_are_ignored() {
        for action in ["approval", "approved", "unapproval", "unapproved", "label"] {
            assert_eq!(run(mr(action)), Ok(Vec::new()), "{action}");
        }
        for body in [
            json!({ "object_kind": "note", "object_attributes": { "noteable_type": "MergeRequest" },
                    "merge_request": { "iid": 16 }, "user": { "id": 1, "username": "alice" } }),
            json!({ "object_kind": "note", "object_attributes": { "noteable_type": "Issue" } }),
            json!({ "object_kind": "issue", "event_type": "confidential_issue",
                    "object_attributes": { "action": "open", "type": "Issue", "iid": 1 } }),
            json!({ "object_kind": "issue", "event_type": "issue",
                    "object_attributes": { "action": "update", "type": "Issue", "iid": 1,
                                           "confidential": true } }),
            json!({ "object_kind": "issue",
                    "object_attributes": { "action": "open", "type": "Task", "iid": 1 } }),
            json!({ "object_kind": "work_item",
                    "object_attributes": { "action": "open", "type": "Task", "iid": 1 } }),
            json!({ "object_kind": "tag_push", "ref": "refs/tags/v1" }),
        ] {
            assert_eq!(run(body.clone()), Ok(Vec::new()), "{body}");
        }
    }

    #[test]
    fn issue_events_carry_only_the_iid() {
        for action in ["open", "update", "close", "reopen"] {
            let event = one(json!({
                "object_kind": "issue",
                "event_type": "issue",
                "object_attributes": { "id": 9001, "iid": 12, "action": action, "type": "Issue",
                                       "title": "t", "confidential": false },
            }));
            assert_eq!(
                event,
                ForgeEvent::Issue {
                    repo: repo(),
                    number: 12
                }
            );
        }
    }

    #[test]
    fn unexpected_shapes_are_dropped_with_a_fixed_reason() {
        // 本文の値は理由に混ざらない
        let secret = "SECRET-VALUE";
        let mut wrong_iid = mr("open");
        wrong_iid["object_attributes"]["iid"] = json!(secret);
        let mut huge_iid = mr("open");
        huge_iid["object_attributes"]["iid"] = json!(i64::from(i32::MAX) + 1);
        // 切り詰めると小さな正の番号（5）になる値
        let mut wrapping_iid = mr("open");
        wrapping_iid["object_attributes"]["iid"] = json!((1_i64 << 32) + 5);
        let mut short_sha = mr("open");
        short_sha["object_attributes"]["last_commit"]["id"] = json!("e59094b8");
        let mut not_hex = mr("open");
        not_hex["object_attributes"]["last_commit"]["id"] = json!("g".repeat(40));
        let mut wrong_state = mr("open");
        wrong_state["object_attributes"]["state"] = json!(secret);
        let mut wrong_time = mr("open");
        wrong_time["object_attributes"]["updated_at"] = json!(secret);
        let mut tag_ref = push(SHA1, SHA1, &[SHA1], 1);
        tag_ref["ref"] = json!("refs/tags/v1");
        let mut bad_commit = push(SHA1, SHA1, &[secret], 1);
        bad_commit["total_commits_count"] = json!(1);
        for body in [
            wrong_iid,
            huge_iid,
            wrapping_iid,
            short_sha,
            not_hex,
            wrong_state,
            wrong_time,
            tag_ref,
            bad_commit,
            json!({ "object_kind": "push", "before": secret }),
            json!({ "object_kind": "merge_request", "object_attributes": {} }),
            json!({ "ref": secret }),
        ] {
            let dropped = run(body.clone()).expect_err("dropped");
            assert!(!dropped.0.contains(secret), "{dropped:?}");
        }
        assert_eq!(
            parse(b"not json SECRET-VALUE"),
            Err(Dropped("body is not JSON"))
        );
    }

    #[test]
    fn api_snapshot_follows_the_merge_request() {
        let mr: MergeRequest = serde_json::from_value(json!({
            "id": 93, "iid": 16, "project_id": REPO_ID,
            "source_project_id": 99, "target_project_id": REPO_ID, "title": "t", "description": null,
            "state": "merged", "draft": false, "sha": SHA256, "source_branch": "feat",
            "target_branch": "main", "web_url": "https://gitlab.example.org/gl/x",
            "author": { "id": 1, "username": "alice", "name": "A" },
            "updated_at": "2026-01-16T05:56:25.000Z", "merged_at": null,
        }))
        .unwrap();
        let snapshot = snapshot(mr, &repo(), REPO_ID, None).unwrap();
        assert_eq!(snapshot.state, "closed");
        assert_eq!(snapshot.merged_at, Some(snapshot.updated_at));
        assert_eq!(snapshot.head_sha, SHA256.to_ascii_lowercase());
        assert_eq!(snapshot.author_handle, "alice");
    }
}
