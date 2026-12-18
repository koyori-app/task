//! PR への要約コメント（GitHub Issue Comments API）と、Approve・変更要求（Pull Request Reviews API）。
//!
//! レビュー指摘の一覧・状態は task 側が権威で、GitHub には**マーカー付きの
//! コメント 1 本**だけを置く。2 回目以降は同じコメントを編集して更新する。
//! マージ可になったら、レビュワー本人のトークンで、レビューした commit を本文なしで
//! Approve する。未解決の High / Medium があるときは、指摘を出した本人の名義で変更要求を出す
//! （インライン投稿はしない。仕様 `docs/dev/features/review-findings/github-comment.md`）。

// 受け入れ条件（docs/dev/features/review-findings/github-comment.md から移した。テストの無い条件はページの「未実装と既知の制限」に残す）
// - 要約コメントの持ち主: それぞれのコメントを自分のマーカーで見分ける（プロジェクトごとにマーカーが違う）
// - マーカーの先取り: 作成者が自分でないコメントは自分のものとみなさない

use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use uuid::Uuid;

use super::client::api_base;

const USER_AGENT: &str = "task-backend";
const API_VERSION: &str = "2022-11-28";

/// 自分が書いたコメントを特定するための印。本文の先頭に置く。
///
/// プロジェクト ID を含めるのは、同じリポジトリへ 2 つのプロジェクトが連携したときに
/// 互いのコメントを自分のものと誤認して交互に上書きするのを防ぐため（仕様 §7）。
#[must_use]
pub fn summary_marker(project_id: Uuid) -> String {
    format!("<!-- koyori-review-summary:{project_id} -->")
}

/// task が出した変更要求（`REQUEST_CHANGES`。承認の取り消しも含む）に付ける印。人の変更要求と見分け、
/// 承認し直してよいかの判定に使う。関数名と文字列は、GitHub に既にあるレビューと照合するため変えない。プロジェクトごとなのは [`summary_marker`] と同じ理由。
#[must_use]
pub fn revoke_marker(project_id: Uuid) -> String {
    format!("<!-- koyori-approval-revoked:{project_id} -->")
}

/// マーカー探索で読むコメントの最大ページ数（100 件 × 5 ページ）。
/// これを超えて遡らないのは、要約コメントは初回に作られるため実際には
/// 1 ページ目で見つかるのが普通で、長大な PR で全ページを舐める費用に
/// 見合わないため。見つからなければ新規投稿になる（重複は起きうるが、
/// 次回以降は新しい方が見つかって更新され続ける）。
const MAX_SEARCH_PAGES: u32 = 5;
const PER_PAGE: u32 = 100;

#[derive(Debug, Clone, Deserialize)]
struct IssueComment {
    id: i64,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    user: Option<CommentUser>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CommentUser {
    #[serde(default)]
    pub(crate) id: Option<i64>,
    #[serde(default)]
    pub(crate) login: Option<String>,
    #[serde(rename = "type", default)]
    pub(crate) kind: Option<String>,
}

impl CommentUser {
    /// 自分（GitHub App の bot）か。login は人間のアカウントでも名乗れるので種別も見る。
    fn is_bot(&self, bot_login: &str) -> bool {
        self.kind.as_deref() == Some("Bot") && self.login.as_deref() == Some(bot_login)
    }
}

impl IssueComment {
    /// このコメントが自分（GitHub App の bot）のものか。
    ///
    /// マーカーは PR の参加者なら誰でも本文に書けるので、マーカーだけで特定すると
    /// 第三者が先取りできる——App は他人のコメントを編集できないため更新は失敗し続け、
    /// 失敗はベストエフォートで握り潰されるので正式な要約が永久に作られない（仕様 §7）。
    fn is_written_by(&self, bot_login: &str) -> bool {
        self.user.as_ref().is_some_and(|u| u.is_bot(bot_login))
    }
}

/// PR に付いたレビューのうち、自分の承認を探すのに使う部分。
/// Forgejo のレビューもこの形（GitHub の `state` の語彙）に直して同じ判定に通す。
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct PullRequestReview {
    #[serde(default)]
    pub(crate) user: Option<CommentUser>,
    #[serde(default)]
    pub(crate) commit_id: Option<String>,
    #[serde(default)]
    pub(crate) state: Option<String>,
    #[serde(default)]
    pub(crate) body: Option<String>,
}

/// 本人の最後の決定（APPROVED / CHANGES_REQUESTED / DISMISSED）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Approved,
    Dismissed,
    /// `by_task` は本文に目印がある（task が出した変更要求・取り消し）こと
    ChangesRequested {
        by_task: bool,
    },
}

impl PullRequestReview {
    /// 決定として読む。COMMENTED などは `None`（最後の決定を決めるときに飛ばす）。
    fn decision(&self, marker: &str) -> Option<Decision> {
        match self.state.as_deref() {
            Some("APPROVED") => Some(Decision::Approved),
            Some("DISMISSED") => Some(Decision::Dismissed),
            Some("CHANGES_REQUESTED") => Some(Decision::ChangesRequested {
                by_task: self.body.as_deref().is_some_and(|b| b.contains(marker)),
            }),
            _ => None,
        }
    }

    fn user_id(&self) -> Option<i64> {
        self.user.as_ref().and_then(|u| u.id)
    }
}

/// 本人のレビューの走査結果。
#[derive(Debug, Default)]
pub(crate) struct ReviewScan {
    /// 同じ commit への APPROVED か DISMISSED が 1 件でもある
    pub(crate) any_approved_or_dismissed: bool,
    /// 同じ commit への最後の決定。COMMENTED などは無視する
    last: Option<Decision>,
    /// commit を問わない最後の決定。GitHub は本人の最後の決定で変更要求の有無を決めるので、
    /// 前の head で task が出した取り消しが残っているかはこちらで見る
    last_any_commit: Option<Decision>,
    /// 上限までに一覧の終わりに届かなかった。`last` はその先にある決定を見落としている
    pub(crate) truncated: bool,
}

impl ReviewScan {
    /// 一覧（古い順）の 1 ページぶんを取り込む。login ではなく数値の ID で本人を見るのは、
    /// 改名しても同じ人と分かるようにするため。
    pub(crate) fn absorb(
        &mut self,
        reviews: &[PullRequestReview],
        commit_sha: &str,
        approver_id: i64,
        marker: &str,
    ) {
        for r in reviews {
            if r.user_id() != Some(approver_id) {
                continue;
            }
            let Some(decision) = r.decision(marker) else {
                continue;
            };
            self.last_any_commit = Some(decision);
            if r.commit_id.as_deref() != Some(commit_sha) {
                continue;
            }
            // 人に取り下げられた承認も含める。含めないと、取り下げた直後の遷移で
            // 同じ commit を承認し直し、人の判断と争う
            self.any_approved_or_dismissed |=
                matches!(decision, Decision::Approved | Decision::Dismissed);
            self.last = Some(decision);
        }
    }

    /// 最後の決定（commit を問わない）が task の変更要求・取り消しのまま残っている。
    /// 打ち切られたときは最後の決定が分からないので `false`。
    pub(crate) fn revoked_by_task(&self) -> bool {
        !self.truncated
            && self.last_any_commit == Some(Decision::ChangesRequested { by_task: true })
    }

    /// 出すべき変更要求。`own_blocking` は本人に未解決の High / Medium の指摘があること。
    pub(crate) fn change_request(&self, own_blocking: bool) -> Option<ChangeRequest> {
        if self.truncated {
            return None;
        }
        // 同じ commit の承認は、指摘の有無に関係なく取り消す（今の head にラウンドを出した人だけが対象）
        if self.last == Some(Decision::Approved) {
            return Some(ChangeRequest::Revoke);
        }
        // 前の head の変更要求が残っていれば GitHub 上は既に Changes requested なので重ねない
        let standing = matches!(
            self.last_any_commit,
            Some(Decision::ChangesRequested { .. })
        );
        (own_blocking && self.last.is_none() && !standing).then_some(ChangeRequest::New)
    }
}

/// [`ReviewScan::change_request`] が決める変更要求の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChangeRequest {
    /// 同じ commit への承認を上書きして取り消す
    Revoke,
    /// 承認していない人が新しく変更を求める
    New,
}

/// 満杯のページで上限に達した（その先にまだ続きがありうる）。
fn is_cut_off(page: u32, fetched: usize) -> bool {
    page == MAX_SEARCH_PAGES && fetched as u32 >= PER_PAGE
}

/// PR のレビュー一覧を全ページ（上限あり）辿り、1 ページずつ `absorb` に渡す。
/// 上限で打ち切ったら `true` を返す。
async fn for_each_review_page(
    http: &Client,
    token: &str,
    reviews_url: &str,
    mut absorb: impl FnMut(&[PullRequestReview]),
) -> Result<bool, anyhow::Error> {
    // 探索の上限はコメントと同じ。500 件を超えるレビューが付く PR は想定しない
    for page in 1..=MAX_SEARCH_PAGES {
        let page_url = format!("{reviews_url}?per_page={PER_PAGE}&page={page}");
        let res = request(http, Method::GET, &page_url, token).send().await?;
        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!("list pr reviews failed: {status}: {body}"));
        }
        let reviews = res.json::<Vec<PullRequestReview>>().await?;
        absorb(&reviews);
        if (reviews.len() as u32) < PER_PAGE {
            return Ok(false);
        }
        if is_cut_off(page, reviews.len()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 本人のレビューを全ページ（上限あり）辿って走査する。
async fn scan_reviews(
    http: &Client,
    token: &str,
    reviews_url: &str,
    commit_sha: &str,
    approver_id: i64,
    marker: &str,
) -> Result<ReviewScan, anyhow::Error> {
    let mut scan = ReviewScan::default();
    scan.truncated = for_each_review_page(http, token, reviews_url, |reviews| {
        scan.absorb(reviews, commit_sha, approver_id, marker);
    })
    .await?;
    Ok(scan)
}

/// 最後の決定（commit を問わない）が task の取り消しのまま残っている GitHub アカウント。
///
/// GitHub は stale な承認を push で取り下げても、変更要求は取り下げない。前の head で
/// 取り消した人は、本人が新しい head をレビューして承認で上書きするまでマージを止める。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokedReviewer {
    pub github_user_id: i64,
    pub login: String,
}

/// 一覧（古い順）を取り込み、人ごとの最後の決定を控える。
pub(crate) fn absorb_last_decisions(
    last: &mut std::collections::HashMap<i64, (String, Decision)>,
    reviews: &[PullRequestReview],
    marker: &str,
) {
    for r in reviews {
        let (Some(id), Some(decision)) = (r.user_id(), r.decision(marker)) else {
            continue;
        };
        let login = r
            .user
            .as_ref()
            .and_then(|u| u.login.clone())
            .unwrap_or_default();
        last.insert(id, (login, decision));
    }
}

pub(crate) fn revoked_from(
    last: std::collections::HashMap<i64, (String, Decision)>,
) -> Vec<RevokedReviewer> {
    let mut out: Vec<RevokedReviewer> = last
        .into_iter()
        .filter(|(_, (_, d))| *d == Decision::ChangesRequested { by_task: true })
        .map(|(github_user_id, (login, _))| RevokedReviewer {
            github_user_id,
            login,
        })
        .collect();
    // 要約コメントの本文を毎回同じにする
    out.sort_by(|a, b| {
        a.login
            .cmp(&b.login)
            .then(a.github_user_id.cmp(&b.github_user_id))
    });
    out
}

/// PR のレビュー一覧から [`RevokedReviewer`] を集める。読むだけなので App のトークンでよい。
/// 上限で打ち切ったら最後の決定が分からないので `None` を返す。
pub async fn revoked_reviewers(
    http: &Client,
    token: &str,
    owner: &str,
    repo: &str,
    number: i32,
    revoke_marker: &str,
) -> Result<Option<Vec<RevokedReviewer>>, anyhow::Error> {
    let url = format!("{}/repos/{owner}/{repo}/pulls/{number}/reviews", api_base());
    let mut last = std::collections::HashMap::new();
    let truncated = for_each_review_page(http, token, &url, |reviews| {
        absorb_last_decisions(&mut last, reviews, revoke_marker);
    })
    .await?;
    Ok((!truncated).then(|| revoked_from(last)))
}

/// PR のメタ情報のうち、表示用にキャッシュするもの。
#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestMeta {
    pub title: String,
    pub user: Option<PullRequestUser>,
    /// 現在の PR head。レビューした commit との照合に使う（仕様 §7）
    #[serde(default)]
    pub head: Option<PullRequestHead>,
    /// `open` / `closed`。閉じた PR は Approve しない
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestHead {
    pub sha: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestUser {
    pub login: String,
    /// GitHub のユーザー ID（数値）。改名しても変わらないので、レビュワー本人との照合に使う
    #[serde(default)]
    pub id: Option<i64>,
}

fn request(http: &Client, method: Method, url: &str, token: &str) -> reqwest::RequestBuilder {
    http.request(method, url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", API_VERSION)
        .header("User-Agent", USER_AGENT)
}

/// PR のタイトル・作者・現在の head・開閉状態を取る。
pub async fn fetch_pull_request(
    http: &Client,
    token: &str,
    owner: &str,
    repo: &str,
    number: i32,
) -> Result<PullRequestMeta, anyhow::Error> {
    let url = format!("{}/repos/{owner}/{repo}/pulls/{number}", api_base());
    let res = request(http, Method::GET, &url, token).send().await?;
    let status = res.status();
    if !status.is_success() {
        let body = res.text().await.unwrap_or_default();
        return Err(anyhow::anyhow!(
            "fetch pull request failed: {status}: {body}"
        ));
    }
    Ok(res.json::<PullRequestMeta>().await?)
}

/// 自分が書いたマーカー付きのコメントを探す。無ければ `None`。
///
/// 条件は「マーカー一致」かつ「作成者が自分の bot」の両方。第三者が同じマーカーを
/// 書いたコメントは無視する（無視しないと、編集できないコメントを掴んで更新が
/// 失敗し続ける。仕様 §7）。
async fn find_summary_comment(
    http: &Client,
    token: &str,
    owner: &str,
    repo: &str,
    number: i32,
    marker: &str,
    bot_login: &str,
) -> Result<Option<i64>, anyhow::Error> {
    for page in 1..=MAX_SEARCH_PAGES {
        let url = format!(
            "{}/repos/{owner}/{repo}/issues/{number}/comments?per_page={PER_PAGE}&page={page}",
            api_base()
        );
        let res = request(http, Method::GET, &url, token).send().await?;
        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!("list pr comments failed: {status}: {body}"));
        }
        let comments = res.json::<Vec<IssueComment>>().await?;
        let fetched = comments.len();

        if let Some(found) = comments.into_iter().find(|c| {
            c.body.as_deref().is_some_and(|b| b.contains(marker)) && c.is_written_by(bot_login)
        }) {
            return Ok(Some(found.id));
        }
        if (fetched as u32) < PER_PAGE {
            break;
        }
    }
    Ok(None)
}

/// 要約コメントの投稿先と本文。
pub struct SummaryCommentTarget<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
    pub number: i32,
    /// 自分のコメントを見分ける印（[`summary_marker`]）
    pub marker: &'a str,
    /// 自分の GitHub App の bot login（`{app-name}[bot]`）
    pub bot_login: &'a str,
    /// 前回投稿したコメントの控え。あれば探索を飛ばす
    pub known_comment_id: Option<i64>,
    pub body: &'a str,
}

/// 要約コメントを作るか、既にあれば同じコメントを更新する。
///
/// `known_comment_id` は前回投稿したコメントの控え。あれば探索せずに直接更新する。
/// 更新が **404（コメントが存在しない）を返したときだけ**控えを捨てて作り直す——
/// レート制限や 5xx でも作り直すと、一時障害のたびにコメントが増え、古い方が
/// 「マージ可」と書かれたまま PR に残る（仕様 §7）。
///
/// 戻り値は使ったコメント ID。呼び出し側は控えとして保存する。
pub async fn upsert_summary_comment(
    http: &Client,
    token: &str,
    target: &SummaryCommentTarget<'_>,
) -> Result<i64, anyhow::Error> {
    let SummaryCommentTarget {
        owner,
        repo,
        number,
        marker,
        bot_login,
        known_comment_id,
        body,
    } = *target;
    let payload = serde_json::json!({ "body": body });

    // 控えがあれば探索を飛ばす。無ければ（初回・控えを失ったとき）探す
    let existing = match known_comment_id {
        Some(id) => Some(id),
        None => find_summary_comment(http, token, owner, repo, number, marker, bot_login).await?,
    };

    if let Some(comment_id) = existing {
        let url = format!(
            "{}/repos/{owner}/{repo}/issues/comments/{comment_id}",
            api_base()
        );
        let res = request(http, Method::PATCH, &url, token)
            .json(&payload)
            .send()
            .await?;
        let status = res.status();
        if status.is_success() {
            return Ok(comment_id);
        }
        if status != StatusCode::NOT_FOUND {
            let text = res.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "update pr comment failed: {status}: {text}"
            ));
        }
        // 404 のときだけ「手で消された」と見なして作り直す
        tracing::info!(
            comment_id,
            pr = number,
            "summary comment is gone; creating a new one"
        );
    }

    let url = format!(
        "{}/repos/{owner}/{repo}/issues/{number}/comments",
        api_base()
    );
    let res = request(http, Method::POST, &url, token)
        .json(&payload)
        .send()
        .await?;
    let status = res.status();
    if !status.is_success() {
        let text = res.text().await.unwrap_or_default();
        return Err(anyhow::anyhow!(
            "create pr comment failed: {status}: {text}"
        ));
    }
    Ok(res.json::<IssueComment>().await?.id)
}

/// Approve の対象。
pub struct ApproveTarget<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
    pub number: i32,
    /// レビューした commit。承認はこの commit に付ける
    pub commit_sha: &'a str,
    /// 承認する人（トークンの持ち主）の GitHub ユーザー ID
    pub approver_id: i64,
    /// 取り消しの目印（[`revoke_marker`]）。task が取り消した後なら承認し直す
    pub revoke_marker: &'a str,
    /// true なら、最後の決定が task の取り消しのときだけ承認する（承認し直し専用。
    /// 取り消されていない人を新しく承認しない）。それ以外は `AlreadyApproved` を返す
    pub only_after_revoke: bool,
}

/// [`approve_pull_request`] の結果。
#[derive(Debug, PartialEq, Eq)]
pub enum ApproveOutcome {
    Approved,
    /// 同じ commit への本人の承認（取り下げ済みを含む）が既にある
    AlreadyApproved,
    /// GitHub が受け付けなかった（422）。PR 作者本人は自分の PR を承認できない
    Unprocessable(String),
}

/// レビュワー本人のトークン（`token`）で、PR を `commit_sha` に対して Approve する。
/// 本人の承認（取り下げ済みを含む）が既にあれば何もしない。ただし最後の決定が
/// task の取り消し（目印付きの `CHANGES_REQUESTED`）なら承認し直す。
///
/// `commit_id` は必ず明示する。省くと GitHub は最新の commit に付けるので、判定と投稿の
/// 間に push されると、レビューしていない commit を承認してしまう。
pub async fn approve_pull_request(
    http: &Client,
    token: &str,
    target: &ApproveTarget<'_>,
) -> Result<ApproveOutcome, anyhow::Error> {
    let ApproveTarget {
        owner,
        repo,
        number,
        commit_sha,
        approver_id,
        revoke_marker,
        only_after_revoke,
    } = *target;
    let url = format!("{}/repos/{owner}/{repo}/pulls/{number}/reviews", api_base());

    let scan = scan_reviews(http, token, &url, commit_sha, approver_id, revoke_marker).await?;
    // 取り消しは前の head で出したものでも照合する。呼び出し側はこの commit をレビューした
    // 人だけを渡すので、新しい head を見ていない人を承認することにはならない。
    // 打ち切られたときは最後の決定が分からないので、目印による承認し直しはしない
    let revoked_by_task = scan.revoked_by_task();
    if !revoked_by_task && (scan.any_approved_or_dismissed || only_after_revoke) {
        return Ok(ApproveOutcome::AlreadyApproved);
    }

    let payload = serde_json::json!({ "event": "APPROVE", "commit_id": commit_sha });
    let res = request(http, Method::POST, &url, token)
        .json(&payload)
        .send()
        .await?;
    let status = res.status();
    if status == StatusCode::UNPROCESSABLE_ENTITY {
        return Ok(ApproveOutcome::Unprocessable(
            res.text().await.unwrap_or_default(),
        ));
    }
    if !status.is_success() {
        let text = res.text().await.unwrap_or_default();
        return Err(anyhow::anyhow!(
            "approve pull request failed: {status}: {text}"
        ));
    }
    Ok(ApproveOutcome::Approved)
}

/// 変更要求の対象。
pub struct RequestChangesTarget<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
    pub number: i32,
    /// 変更を求める commit。`REQUEST_CHANGES` もこの commit に付ける
    pub commit_sha: &'a str,
    /// 変更を求める人（トークンの持ち主）の GitHub ユーザー ID
    pub reviewer_id: i64,
    /// 本人に未解決の High / Medium の指摘があるか。無ければ新しく変更を求めない
    /// （同じ commit の承認の取り消しは、これに関係なく行う）
    pub own_blocking: bool,
    /// 本文に入れる目印（[`revoke_marker`]）
    pub revoke_marker: &'a str,
    /// 指摘一覧の URL。あれば本文に添える
    pub findings_url: Option<&'a str>,
}

/// [`request_changes`] の結果。
#[derive(Debug, PartialEq, Eq)]
pub enum RequestChangesOutcome {
    /// 承認していない人に、新しく変更要求を出した
    Requested,
    /// 同じ commit への承認を変更要求で上書きした
    Revoked,
    /// 出す必要がない（決定が既にある・本人に未解決の指摘が無い）
    NotNeeded,
    /// レビューが多く、一覧の終わりまで読めなかった。最後の決定が分からないので何もしない
    Truncated,
    /// GitHub が受け付けなかった（422）
    Unprocessable(String),
}

/// 変更要求の本文。先頭に目印を置き、指摘一覧の URL があれば添える。
pub(crate) fn change_request_body(
    kind: ChangeRequest,
    revoke_marker: &str,
    findings_url: Option<&str>,
) -> String {
    let mut body = match kind {
        ChangeRequest::Revoke => format!(
            "{revoke_marker}\ntask に未解決の High / Medium の指摘があるため、先に出した承認を取り下げます。解消してマージ可になれば承認し直します。"
        ),
        ChangeRequest::New => format!(
            "{revoke_marker}\ntask に未解決の High / Medium の指摘があるため、変更を求めます。解消してマージ可になれば承認します。"
        ),
    };
    if let Some(u) = findings_url {
        body.push_str(&format!("\n\n指摘一覧: {u}"));
    }
    body
}

/// 本人のトークンで `REQUEST_CHANGES` を出す。
///
/// 同じ commit への最後の決定が APPROVED なら、その承認を上書きして取り消す。決定が無く、
/// 本人に未解決の High / Medium の指摘があり、前の head の変更要求も残っていなければ、
/// 新しく変更を求める。それ以外（変更要求済み・人の取り下げなど）は人の判断と争わず何もしない。
/// dismiss は保護ブランチで管理者権限が要り、人の取り下げと区別できないので使わない。
pub async fn request_changes(
    http: &Client,
    token: &str,
    target: &RequestChangesTarget<'_>,
) -> Result<RequestChangesOutcome, anyhow::Error> {
    let RequestChangesTarget {
        owner,
        repo,
        number,
        commit_sha,
        reviewer_id,
        own_blocking,
        revoke_marker,
        findings_url,
    } = *target;
    let url = format!("{}/repos/{owner}/{repo}/pulls/{number}/reviews", api_base());

    let scan = scan_reviews(http, token, &url, commit_sha, reviewer_id, revoke_marker).await?;
    if scan.truncated {
        return Ok(RequestChangesOutcome::Truncated);
    }
    let Some(kind) = scan.change_request(own_blocking) else {
        return Ok(RequestChangesOutcome::NotNeeded);
    };

    let body = change_request_body(kind, revoke_marker, findings_url);
    let payload = serde_json::json!({
        "event": "REQUEST_CHANGES",
        "commit_id": commit_sha,
        "body": body,
    });
    let res = request(http, Method::POST, &url, token)
        .json(&payload)
        .send()
        .await?;
    let status = res.status();
    if status == StatusCode::UNPROCESSABLE_ENTITY {
        return Ok(RequestChangesOutcome::Unprocessable(
            res.text().await.unwrap_or_default(),
        ));
    }
    if !status.is_success() {
        let text = res.text().await.unwrap_or_default();
        return Err(anyhow::anyhow!("request changes failed: {status}: {text}"));
    }
    Ok(match kind {
        ChangeRequest::Revoke => RequestChangesOutcome::Revoked,
        ChangeRequest::New => RequestChangesOutcome::Requested,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_is_an_html_comment_so_it_stays_invisible() {
        let marker = summary_marker(Uuid::new_v4());
        assert!(marker.starts_with("<!--"));
        assert!(marker.ends_with("-->"));
    }

    /// マーカーはプロジェクトごとに違う（同じリポジトリを見る 2 プロジェクトが
    /// 互いのコメントを自分のものと誤認しない）。
    #[test]
    fn markers_differ_per_project() {
        assert_ne!(
            summary_marker(Uuid::new_v4()),
            summary_marker(Uuid::new_v4())
        );
    }

    /// マーカーが一致しても、書いたのが自分の bot でなければ自分のコメントではない。
    /// マーカーは PR の参加者なら誰でも本文に書ける。
    #[test]
    fn a_third_party_comment_is_not_ours() {
        let ours = IssueComment {
            id: 1,
            body: Some("marker".into()),
            user: Some(CommentUser {
                id: None,
                login: Some("koyori-task[bot]".into()),
                kind: Some("Bot".into()),
            }),
        };
        assert!(ours.is_written_by("koyori-task[bot]"));

        // 人間が同じマーカーを書いただけ
        let impostor = IssueComment {
            id: 2,
            body: Some("marker".into()),
            user: Some(CommentUser {
                id: None,
                login: Some("koyori-task[bot]".into()),
                kind: Some("User".into()),
            }),
        };
        assert!(!impostor.is_written_by("koyori-task[bot]"));

        // 別の App の bot
        let other_bot = IssueComment {
            id: 3,
            body: Some("marker".into()),
            user: Some(CommentUser {
                id: None,
                login: Some("other[bot]".into()),
                kind: Some("Bot".into()),
            }),
        };
        assert!(!other_bot.is_written_by("koyori-task[bot]"));

        // 作成者が分からないコメント
        let unknown = IssueComment {
            id: 4,
            body: Some("marker".into()),
            user: None,
        };
        assert!(!unknown.is_written_by("koyori-task[bot]"));
    }

    fn review(id: i64, commit: &str, state: &str, body: Option<&str>) -> PullRequestReview {
        PullRequestReview {
            user: Some(CommentUser {
                id: Some(id),
                login: Some("someone".into()),
                kind: Some("User".into()),
            }),
            commit_id: Some(commit.into()),
            state: Some(state.into()),
            body: body.map(Into::into),
        }
    }

    fn scan(reviews: &[PullRequestReview]) -> ReviewScan {
        let mut s = ReviewScan::default();
        s.absorb(reviews, "abc", 42, "MARK");
        s
    }

    /// 対象は「同じ GitHub ユーザー ID・同じ commit」のレビューだけ。
    #[test]
    fn only_the_approvers_reviews_of_the_same_commit_count() {
        let s = scan(&[
            review(42, "old", "APPROVED", None),
            review(7, "abc", "APPROVED", None),
        ]);
        assert_eq!(s.last, None);
        assert!(!s.any_approved_or_dismissed);

        let s = scan(&[review(42, "abc", "DISMISSED", None)]);
        assert_eq!(s.last, Some(Decision::Dismissed));
        assert!(s.any_approved_or_dismissed);
    }

    /// 最後の決定は COMMENTED を飛ばして決める。
    #[test]
    fn the_last_decision_skips_comments() {
        let s = scan(&[
            review(42, "abc", "APPROVED", None),
            review(42, "abc", "COMMENTED", None),
        ]);
        assert_eq!(s.last, Some(Decision::Approved));
    }

    /// 目印があるときだけ task の取り消しとみなす。
    #[test]
    fn changes_requested_is_ours_only_with_the_marker() {
        let ours = scan(&[
            review(42, "abc", "APPROVED", None),
            review(42, "abc", "CHANGES_REQUESTED", Some("MARK\n説明")),
        ]);
        assert_eq!(
            ours.last,
            Some(Decision::ChangesRequested { by_task: true })
        );
        assert!(ours.any_approved_or_dismissed);

        let human = scan(&[review(42, "abc", "CHANGES_REQUESTED", Some("直して"))]);
        assert_eq!(
            human.last,
            Some(Decision::ChangesRequested { by_task: false })
        );
    }

    /// 出すべき変更要求は、本人の決定の履歴と未解決の指摘の有無から決まる。
    #[test]
    fn a_change_request_is_decided_from_the_scan() {
        // 決定なし: 本人に未解決の指摘があるときだけ新しく出す
        let none = scan(&[review(42, "abc", "COMMENTED", None)]);
        assert_eq!(none.change_request(true), Some(ChangeRequest::New));
        assert_eq!(none.change_request(false), None);

        // 同じ commit の承認は、指摘の有無に関係なく取り消す
        let approved = scan(&[review(42, "abc", "APPROVED", None)]);
        assert_eq!(approved.change_request(true), Some(ChangeRequest::Revoke));
        assert_eq!(approved.change_request(false), Some(ChangeRequest::Revoke));

        // 同じ commit で変更要求済み（目印の有無を問わない）・取り下げ済みなら出さない
        for decisions in [
            vec![review(42, "abc", "CHANGES_REQUESTED", Some("MARK"))],
            vec![review(42, "abc", "CHANGES_REQUESTED", Some("直して"))],
            vec![review(42, "abc", "DISMISSED", None)],
            vec![
                review(42, "abc", "APPROVED", None),
                review(42, "abc", "DISMISSED", None),
            ],
        ] {
            assert_eq!(scan(&decisions).change_request(true), None, "{decisions:?}");
        }

        // 前の commit の承認だけなら新しく出す。前の commit の変更要求が残っていれば重ねない
        let older_approval = scan(&[review(42, "old", "APPROVED", None)]);
        assert_eq!(
            older_approval.change_request(true),
            Some(ChangeRequest::New)
        );
        for body in [Some("MARK"), Some("直して")] {
            let older_cr = scan(&[review(42, "old", "CHANGES_REQUESTED", body)]);
            assert_eq!(older_cr.change_request(true), None, "{body:?}");
        }

        // 打ち切られたら最後の決定が分からないので何もしない
        let mut cut = scan(&[review(42, "abc", "APPROVED", None)]);
        cut.truncated = true;
        assert_eq!(cut.change_request(true), None);
    }

    /// 上限のページが満杯のままのときだけ、打ち切られたと見なす。
    #[test]
    fn a_scan_is_cut_off_only_when_the_last_allowed_page_is_full() {
        assert!(is_cut_off(MAX_SEARCH_PAGES, PER_PAGE as usize));
        assert!(!is_cut_off(MAX_SEARCH_PAGES, PER_PAGE as usize - 1));
        assert!(!is_cut_off(MAX_SEARCH_PAGES - 1, PER_PAGE as usize));
    }

    /// 前の head で出した取り消しも、最後の決定なら残っているとみなす（GitHub は push で
    /// 変更要求を取り下げない）。同じ commit の判定（`last`）には混ぜない。
    #[test]
    fn a_revocation_on_an_older_head_is_still_the_last_decision() {
        let s = scan(&[
            review(42, "old", "APPROVED", None),
            review(42, "old", "CHANGES_REQUESTED", Some("MARK")),
        ]);
        assert_eq!(s.last, None);
        assert!(s.revoked_by_task());

        // 本人がその後に人として決定を出していれば、取り消しは残っていない
        let s = scan(&[
            review(42, "old", "CHANGES_REQUESTED", Some("MARK")),
            review(42, "abc", "CHANGES_REQUESTED", Some("直して")),
        ]);
        assert!(!s.revoked_by_task());

        let mut cut = scan(&[review(42, "old", "CHANGES_REQUESTED", Some("MARK"))]);
        cut.truncated = true;
        assert!(!cut.revoked_by_task(), "打ち切られたら分からない");
    }

    /// 人ごとの最後の決定が目印付きの変更要求の人だけを、login 順に返す。
    #[test]
    fn revoked_reviewers_are_those_whose_last_decision_is_ours() {
        let named = |id: i64, login: &str, commit: &str, state: &str, body: Option<&str>| {
            let mut r = review(id, commit, state, body);
            r.user.as_mut().expect("user").login = Some(login.into());
            r
        };
        let mut last = std::collections::HashMap::new();
        absorb_last_decisions(
            &mut last,
            &[
                named(1, "zed", "h1", "APPROVED", None),
                named(1, "zed", "h1", "CHANGES_REQUESTED", Some("MARK")),
                named(2, "amy", "h1", "CHANGES_REQUESTED", Some("MARK")),
                named(2, "amy", "h2", "COMMENTED", None),
                // 取り消しの後に承認し直された
                named(3, "bob", "h1", "CHANGES_REQUESTED", Some("MARK")),
                named(3, "bob", "h2", "APPROVED", None),
                // 人の変更要求
                named(4, "cat", "h1", "CHANGES_REQUESTED", Some("直して")),
            ],
            "MARK",
        );
        assert_eq!(
            revoked_from(last),
            vec![
                RevokedReviewer {
                    github_user_id: 2,
                    login: "amy".into()
                },
                RevokedReviewer {
                    github_user_id: 1,
                    login: "zed".into()
                },
            ]
        );
    }

    #[test]
    fn revoke_marker_differs_per_project() {
        assert_ne!(revoke_marker(Uuid::new_v4()), revoke_marker(Uuid::new_v4()));
    }
}
