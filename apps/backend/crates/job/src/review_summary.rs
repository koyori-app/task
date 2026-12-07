//! レビュー指摘の要約を PR コメントへ反映するジョブ。
//!
//! ラウンドの起票時と指摘の状態遷移時に投入される。GitHub には
//! マーカー付きのコメント 1 本だけを置き、以後は同じコメントを編集する
//! （仕様 `docs/dev/features/review-findings/github-comment.md`）。
//!
//! 失敗はベストエフォート: 投稿・編集に失敗しても API 側の起票・遷移は
//! 巻き戻さない。GitHub 連携の無いプロジェクトでは何もしない。
//!
//! マージ可（[`service::reviews::SummarySnapshot::merge_ready`]）になったら、
//! 最新ラウンドのレビュワー本人の名義（GitHub App のユーザー認可で得たトークン）で、
//! レビューした commit を Approve する。これもベストエフォート。
//! 同じ head でマージ可でなくなったら、その head にラウンドを出した全員の承認を
//! `REQUEST_CHANGES` で上書きして取り消し、未解決の High / Medium を自分のラウンドに持つ人には
//! （承認していなくても）変更を求める。マージ可に戻れば承認し直す。
//!
//! 同一 (project, pr) の更新要求は 1 本に合流させる（`service::github::review_summary_queue`）。
//! 遷移のたびに積むと同じコメントへ連続して書き込み、GitHub の
//! secondary rate limit に当たるため。実行区間も同じ単位でロックして直列化する
//! （並行して走ると、古い状態を読んだ側の書き込みが後から着いてコメントが巻き戻る）。

use std::sync::Arc;
use std::time::Duration;

use apalis::prelude::{BoxDynError, Data, TaskSink};
use apalis_postgres::{Config, PgPool, PostgresStorage};
use sea_orm::{ConnectionTrait, EntityTrait, QuerySelect, TransactionTrait};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::cache::redis::RedisConnection;
use common::settings::Settings;
use service::forge::integration::{GithubIntegration, Integration};
use service::github::pr_comments::{ApproveOutcome, RequestChangesOutcome};

use crate::JobState;

pub const QUEUE_NAME: &str = "review_summary";
pub const MAX_RETRIES: usize = 3;

/// キューを見に行く間隔。「更新待ち」フラグの TTL は、この刻みで待たされる時間より
/// 十分に長くないと、ジョブが走り出す前にフラグが切れて合流が効かなくなる。
pub const POLL_INTERVAL_SECS: u64 = 2;

/// 「更新待ち」フラグの TTL が、キューでの滞留に対して桁で余裕があること。
///
/// ここが短いと、ジョブが走り出してフラグを落とす前に期限が切れ、以後の遷移が
/// それぞれ別のジョブを積む。合流が効かなくなって同じコメントへ連続して書きに
/// 行くが、失敗はしないので外からは気づけない（仕様 §7）。どちらかの値を
/// 動かしたらビルドで止める。
const _: () = assert!(
    service::github::review_summary_queue::SUMMARY_PENDING_TTL_SECS >= POLL_INTERVAL_SECS * 30,
    "更新待ちフラグの TTL がキューの滞留に対して短すぎる"
);

/// 自分の番でなかったジョブを積み直すまでの待ち時間。
///
/// ロックの持ち主は GitHub を数回叩くので、待たずに積み直すと空振りを繰り返す。
/// 一方で長くすると、その分だけコメントの更新が遅れる。キューを見に行く刻み
/// ([`POLL_INTERVAL_SECS`]) より長く、人が気づく間隔よりは十分短く取る。
///
/// この積み直しは回数で打ち切らない。持ち主が落ちてロックが
/// [`SUMMARY_LOCK_TTL_SECS`](service::github::review_summary_queue::SUMMARY_LOCK_TTL_SECS)
/// で失効するまで待てるのが目的で、打ち切ると要約が古いまま止まる。
pub const LOCK_RETRY_DELAY_SECS: u64 = 5;

const _: () = assert!(
    LOCK_RETRY_DELAY_SECS > POLL_INTERVAL_SECS,
    "積み直しの待ちがキューの刻みより短いと空振りを繰り返す"
);

/// 更新対象の PR。ペイロードは ID・番号・リポジトリだけで、トークン等は載せない
/// （apalis のジョブは Postgres に平文で永続化される。リポジトリ名は機微情報ではない）。
///
/// リポジトリを載せるのは、**投入時と実行時で連携先が変わりうる**ため。
/// 「更新待ち」の印は投入側がラウンドの見たリポジトリで立てるので、実行側が
/// 現在の連携先を引き直すと別のキーを消しに行き、元の印が TTL のあいだ残る。
/// その間、そのリポジトリの遷移は合流で捨てられ、コメントが古いまま止まる。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewSummaryJob {
    pub project_id: Uuid,
    pub pr_number: i32,
    /// 投入時に見ていたリポジトリの所有者。連携が無ければ空文字列。
    pub repo_owner: String,
    /// 投入時に見ていたリポジトリ名。連携が無ければ空文字列。
    pub repo_name: String,
    /// 投入時に見ていたホスト（`github` / `forgejo`）。連携が無ければ空文字列。
    /// これを持たない旧いジョブは、リポジトリがあれば GitHub として読む（[`Self::host`]）
    #[serde(default)]
    pub host: String,
    /// 投入時に見ていたホストの URL。連携が無ければ空文字列
    #[serde(default)]
    pub host_url: String,
}

impl ReviewSummaryJob {
    /// 投入時のホストと URL。`host` の無い旧いジョブで、リポジトリがあれば GitHub。
    fn host(&self) -> (&str, &str) {
        if self.host.is_empty() && !self.repo_owner.is_empty() {
            (
                service::forge::integration::GITHUB_HOST,
                service::forge::integration::GITHUB_HOST_URL,
            )
        } else {
            (&self.host, &self.host_url)
        }
    }

    /// 印とロックの鍵。投入側 [`enqueue_best_effort`] も同じものを使う。
    ///
    /// GitHub と未連携は今までの形（`owner/name`）のまま。移行をまたいだ印とロックが
    /// 同じ鍵で効き続ける。ほかのホストは、同名のリポジトリと混ざらないようホストを前に付ける
    fn repo_key(&self) -> String {
        let repo = format!("{}/{}", self.repo_owner, self.repo_name);
        match self.host() {
            ("", _) => repo,
            (host, _) if host == service::forge::integration::GITHUB_HOST => repo,
            (host, host_url) => format!("{host}:{host_url}:{repo}"),
        }
    }
}

pub type ReviewSummaryStorage = PostgresStorage<ReviewSummaryJob>;

pub fn build_storage(pool: &PgPool, _settings: &Settings) -> ReviewSummaryStorage {
    PostgresStorage::new(pool).with_config(Config::default().queue(QUEUE_NAME))
}

/// ワーカーが使う backend。INSERT の通知（LISTEN）と、取りこぼしを拾う定期の poll を併用する。
/// ワーカーの世代ごとに作り直す（通知の接続は世代ごとに張る）。
pub fn worker_backend(storage: &ReviewSummaryStorage) -> crate::WorkerBackend<ReviewSummaryJob> {
    crate::worker_backend(storage, Duration::from_secs(POLL_INTERVAL_SECS))
}

pub async fn setup(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<ReviewSummaryStorage>, anyhow::Error> {
    PostgresStorage::setup(pool).await?;
    Ok(Arc::new(build_storage(pool, settings)))
}

pub async fn enqueue(
    storage: &ReviewSummaryStorage,
    job: ReviewSummaryJob,
) -> Result<(), anyhow::Error> {
    enqueue_after(storage, job, Duration::ZERO).await
}

/// `delay` 後に実行されるよう積む。0 なら即座に拾われる。
async fn enqueue_after(
    storage: &ReviewSummaryStorage,
    job: ReviewSummaryJob,
    delay: Duration,
) -> Result<(), anyhow::Error> {
    let mut storage = storage.clone();
    if delay.is_zero() {
        storage
            .push_task(crate::new_task(job))
            .await
            .map_err(|e| anyhow::anyhow!("push review summary job: {e}"))?;
        return Ok(());
    }

    storage
        .push_task(crate::new_task_after(job, delay))
        .await
        .map_err(|e| anyhow::anyhow!("push review summary job: {e}"))?;
    Ok(())
}

/// 更新待ちのジョブが無いときだけ投入する。
///
/// 投稿に失敗してもジョブ側の呼び出し元（API）を巻き込まないよう、
/// enqueue の失敗は警告に留める。合流の判定に使う Redis が落ちている場合も
/// 同じで、そのときは合流せずに積む（要約が止まるより、多めに書きに行く方がよい）。
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_best_effort(
    storage: &ReviewSummaryStorage,
    redis: &RedisConnection,
    project_id: Uuid,
    host: &str,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
) {
    enqueue_best_effort_after(
        storage,
        redis,
        ReviewSummaryJob {
            project_id,
            pr_number,
            repo_owner: repo_owner.to_owned(),
            repo_name: repo_name.to_owned(),
            host: host.to_owned(),
            host_url: host_url.to_owned(),
        },
        Duration::ZERO,
    )
    .await
}

/// [`enqueue_best_effort`] の、実行を `delay` だけ後ろへずらす版。
async fn enqueue_best_effort_after(
    storage: &ReviewSummaryStorage,
    redis: &RedisConnection,
    job: ReviewSummaryJob,
    delay: Duration,
) {
    // 印の鍵とペイロードのリポジトリは必ず同じもとから作る。別々に渡すと、
    // 実行側が「印を立てたのと違うキー」を消しに行く形に戻せてしまう
    let repo = job.repo_key();
    let (project_id, pr_number) = (job.project_id, job.pr_number);
    match service::github::review_summary_queue::try_mark_pending(
        redis, project_id, &repo, pr_number,
    )
    .await
    {
        Ok(false) => {
            // 既に積まれているジョブが、実行時に最新状態を読み直して反映する
            tracing::debug!(%project_id, pr_number, "review summary update is already pending");
            return;
        }
        Ok(true) => {}
        Err(e) => {
            tracing::warn!(error = %e, %project_id, pr_number, "review summary pending flag failed");
        }
    }

    if let Err(e) = enqueue_after(storage, job, delay).await {
        tracing::warn!(error = %e, %project_id, pr_number, "enqueue review summary failed");
        // 積めなかったフラグを残すと、TTL のあいだ以降の更新まで合流で捨てられる
        if let Err(e) = service::github::review_summary_queue::clear_pending(
            redis, project_id, &repo, pr_number,
        )
        .await
        {
            tracing::warn!(error = %e, %project_id, pr_number, "clear review summary pending failed");
        }
    }
}

pub async fn process(job: ReviewSummaryJob, state: Data<JobState>) -> Result<(), BoxDynError> {
    // 印とロックの鍵は**投入時のリポジトリ**。実行時の連携先で引き直すと、投入側が
    // 立てた印と別のキーを触ることになり、元の印が TTL のあいだ残ってそのリポジトリの
    // 遷移が合流で捨てられる（コメントが古いまま止まる）
    let repo_key = job.repo_key();

    // 投稿先も集計の範囲も、この 1 行から決める。別々に引くと、その間に連携を
    // 差し替えられたとき「旧リポジトリのラウンドを新リポジトリへ投稿する」が起きる
    let integration = service::reviews::current_integration(&state.db, job.project_id).await?;
    let repo = service::reviews::RepoRef::from_integration(integration.as_ref());

    // 投入から実行までの間に連携が差し替わっていたら、このジョブの出番は終わり。
    // 印だけ落として抜ける（残すと、そのリポジトリの以降の遷移が捨てられる）。
    // 新しい連携先ぶんの更新は、そちらの遷移が自前で積む
    let (job_host, job_host_url) = job.host();
    if repo.owner != job.repo_owner
        || repo.name != job.repo_name
        || repo.host != job_host
        || repo.host_url != job_host_url
    {
        tracing::info!(
            project_id = %job.project_id,
            pr = job.pr_number,
            enqueued_for = %repo_key,
            current = %format!("{}:{}:{}/{}", repo.host, repo.host_url, repo.owner, repo.name),
            "linked repository changed since enqueue; skipping"
        );
        if let Err(e) = service::github::review_summary_queue::clear_pending(
            &state.redis_client,
            job.project_id,
            &repo_key,
            job.pr_number,
        )
        .await
        {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "clear review summary pending failed");
        }
        return Ok(());
    }

    // 同じ PR を更新中のジョブがいる間は投稿しない。並行して走ると、先に古い
    // 状態を読んだ側の書き込みが後から着き、コメントが巻き戻ったまま次の遷移まで
    // 直らない
    let Some(token) = service::github::review_summary_queue::try_acquire_update_lock(
        &state.redis_client,
        job.project_id,
        &repo_key,
        job.pr_number,
    )
    .await?
    else {
        // 自分の番ではないだけで、失敗ではない。ジョブの再試行に任せると
        // バックオフが無いぶん数ミリ秒で試行回数を使い切り、「更新待ち」の印だけが
        // 残って生きたジョブが 1 本も無い状態になる（印の TTL のあいだ、以降の
        // 遷移は合流で捨てられる）。印を落として積み直し、待つのはキューに任せる
        tracing::info!(
            project_id = %job.project_id,
            pr = job.pr_number,
            "another review summary update is running; re-enqueueing"
        );
        requeue_after_lock_conflict(&job, &state, &repo_key).await;
        return Ok(());
    };

    let result = update_summary(&job, &state, integration.as_ref(), &repo, &repo_key).await;

    if let Err(e) = service::github::review_summary_queue::release_update_lock(
        &state.redis_client,
        job.project_id,
        &repo_key,
        job.pr_number,
        &token,
    )
    .await
    {
        // 残すと TTL のあいだ後続が全部再試行に回る
        tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "release review summary lock failed");
    }

    result
}

/// 「自分の番ではない」ジョブを、少し待ってから積み直す。
///
/// 印を先に落とすのは、[`enqueue_best_effort`] が印の有無で合流を決めるため。
/// 落としてから積むまでの間に別の遷移が積んだときは、そちらが最新状態を読むので
/// 自分は積まなくてよい（`enqueue_best_effort` が印で弾く）。
async fn requeue_after_lock_conflict(job: &ReviewSummaryJob, state: &JobState, repo_key: &str) {
    if let Err(e) = service::github::review_summary_queue::clear_pending(
        &state.redis_client,
        job.project_id,
        repo_key,
        job.pr_number,
    )
    .await
    {
        // 落とせないと印だけが残る。印の TTL が切れるまで以降の遷移が捨てられるので、
        // 積み直しても拾い直せない。ここは警告に留めて次の遷移に委ねる
        tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "clear review summary pending failed");
        return;
    }

    enqueue_best_effort_after(
        &state.review_summary_storage,
        &state.redis_client,
        job.clone(),
        Duration::from_secs(LOCK_RETRY_DELAY_SECS),
    )
    .await;
}

/// ロックを取った状態で、最新の集計を読んでコメントへ反映する。
///
/// `integration` は [`process`] が 1 回だけ引いた行。ここで引き直すと、その間に
/// 連携を差し替えられたとき集計の範囲と投稿先がずれる。
async fn update_summary(
    job: &ReviewSummaryJob,
    state: &JobState,
    integration: Option<&Integration>,
    repo: &service::reviews::RepoRef,
    repo_key: &str,
) -> Result<(), BoxDynError> {
    // 状態を読む前に落とす。順序を逆にすると、読んだ後・落とす前の遷移が
    // 合流で捨てられて要約に出ない。先に落として取りこぼす側は
    // ジョブが 1 本余計に積まれるだけで済む
    if let Err(e) = service::github::review_summary_queue::clear_pending(
        &state.redis_client,
        job.project_id,
        repo_key,
        job.pr_number,
    )
    .await
    {
        tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "clear review summary pending failed");
    }

    let Some(github) = state.settings.github_app.as_ref() else {
        tracing::warn!("github app is not configured; skipping review summary");
        return Ok(());
    };

    // 連携の無いプロジェクトでは投稿しない（起票・管理自体は task 側で完結する）
    let Some(Integration::Github(integration)) = integration else {
        tracing::debug!(project_id = %job.project_id, "no github integration; skipping review summary");
        return Ok(());
    };

    let token = service::github::installation_token(
        &state.http_client,
        github,
        integration.installation_id,
    )
    .await?;

    // 表示用の PR メタは取れたときだけ更新する。取れなくても要約は出す
    // （PR 番号だけで用は足りるので、ここで止めると本題を落とす）。
    // 同じ応答に現在の head が入っているので、鮮度の照合にも使う（仕様 §7）
    let (current_head_sha, pr_is_open, pr_author_github_id) =
        match service::github::pr_comments::fetch_pull_request(
            &state.http_client,
            &token,
            &integration.repo_owner,
            &integration.repo_name,
            job.pr_number,
        )
        .await
        {
            Ok(meta) => {
                let head = meta.head.as_ref().map(|h| h.sha.clone());
                let txn = state.db.begin().await?;
                // 起票時の next_round と同じ行を先にロックし、対象取得と更新の間の
                // ラウンド追加を防ぐ（作者だけ埋まり、通知されないラウンドを作らない）。
                entity::projects::Entity::find_by_id(job.project_id)
                    .lock(sea_orm::sea_query::LockType::Update)
                    .one(&txn)
                    .await?;
                // 作者を控えるのと通知を 1 つの txn にまとめる。控えた後に落ちると、
                // 次の実行では「作者が NULL のラウンド」が無くなって通知だけ抜ける
                let unnotified = service::reviews::rounds_without_pr_author(
                    &txn,
                    job.project_id,
                    repo,
                    job.pr_number,
                )
                .await?;
                service::reviews::cache_pr_meta(
                    &txn,
                    job.project_id,
                    repo,
                    job.pr_number,
                    &meta.title,
                    meta.user.as_ref().map(|u| u.login.as_str()),
                    head.as_deref(),
                )
                .await?;
                notify_pr_author(&txn, &meta, unnotified).await?;
                txn.commit().await?;
                (
                    head,
                    meta.state.as_deref() == Some("open"),
                    meta.user.as_ref().and_then(|u| u.id),
                )
            }
            Err(e) => {
                // 取れなければ鮮度を確かめられない。本文は「鮮度不明」になり、
                // マージ可は出さない（仕様 §7）
                tracing::warn!(error = %e, pr = job.pr_number, "fetch pull request meta failed");
                (None, false, None)
            }
        };

    // 指摘一覧への導線。アプリの公開 URL は既存の
    // `email_verification_app_url`（メール本文のリンクに使うもの）を流用する。
    // プロジェクトとテナントの表示 ID を引いて、画面と同じ URL を組み立てる
    let base = state
        .settings
        .email_verification_app_url
        .trim_end_matches('/')
        .to_string();
    let findings_url = if base.is_empty() {
        None
    } else {
        review_findings_url(&state.db, &base, job.project_id, job.pr_number).await?
    };

    let mut snapshot = service::reviews::summary_snapshot(
        &state.db,
        job.project_id,
        repo,
        job.pr_number,
        current_head_sha,
        findings_url,
    )
    .await?;
    // 現在の連携先で出したラウンドが 1 件も無ければ書かない。連携を差し替えた直後の
    // PR がこれに当たる（旧リポジトリのラウンドはこの範囲に入らない。仕様 §7）
    if !snapshot.has_rounds {
        tracing::debug!(
            project_id = %job.project_id,
            pr = job.pr_number,
            "no round for the linked repository; skipping review summary"
        );
        return Ok(());
    }

    // 指摘が片付いて今の head を見たラウンドがあっても、前の head で task が承認を
    // 取り消した人の変更要求は GitHub に残る（push で取り下げられるのは承認だけ）。
    // その人が今の head にラウンドを出すまではマージ可にしない
    if let (true, true, Some(commit_sha)) = (
        pr_is_open,
        snapshot.clean_and_fresh(),
        snapshot.latest_head_sha.clone(),
    ) {
        snapshot.awaiting_rereview =
            awaiting_rereview(job, state, integration, repo, &token, &commit_sha).await?;
    }

    // マーカーはプロジェクトごと。同じリポジトリを見る別プロジェクトのコメントと
    // 取り違えない（仕様 §7）
    let marker = service::github::pr_comments::summary_marker(job.project_id);
    let updated_at = chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string();
    let body = service::reviews::render_summary_comment(&snapshot, &marker, &updated_at);

    // 控えがあれば探索を飛ばす。無ければ「マーカー一致 かつ 自分の bot」で探す
    let known_comment_id =
        service::reviews::summary_comment_id(&state.db, job.project_id, repo, job.pr_number)
            .await?;
    let bot_login = format!("{}[bot]", github.github_app_name);

    let comment_id = service::github::pr_comments::upsert_summary_comment(
        &state.http_client,
        &token,
        &service::github::pr_comments::SummaryCommentTarget {
            owner: &integration.repo_owner,
            repo: &integration.repo_name,
            number: job.pr_number,
            marker: &marker,
            bot_login: &bot_login,
            known_comment_id,
            body: &body,
        },
    )
    .await?;

    if known_comment_id != Some(comment_id) {
        service::reviews::cache_summary_comment_id(
            &state.db,
            job.project_id,
            repo,
            job.pr_number,
            comment_id,
        )
        .await?;
    }

    tracing::info!(
        project_id = %job.project_id,
        pr = job.pr_number,
        comment_id,
        "review summary comment updated"
    );

    // merge_ready は現在の head とレビューした commit の一致まで見ている
    if let (true, true, Some(commit_sha), Some(reviewer_id)) = (
        snapshot.merge_ready(),
        pr_is_open,
        snapshot.latest_head_sha.as_deref(),
        snapshot.latest_reviewer_id,
    ) {
        approve_as_reviewer(
            job,
            state,
            integration,
            &ApproveRequest {
                commit_sha,
                reviewer_id,
                only_after_revoke: false,
                pr_author_github_id,
            },
        )
        .await;
        // 前に取り消した他のレビュワーの承認も戻す。残すと、その人の変更要求が
        // 保護ブランチでマージを止め続ける。取り消されていない人は承認しない
        match service::reviews::reviewer_ids_at_head(
            &state.db,
            job.project_id,
            repo,
            job.pr_number,
            commit_sha,
        )
        .await
        {
            Ok(ids) => {
                for other in ids.into_iter().filter(|id| *id != reviewer_id) {
                    approve_as_reviewer(
                        job,
                        state,
                        integration,
                        &ApproveRequest {
                            commit_sha,
                            reviewer_id: other,
                            only_after_revoke: true,
                            pr_author_github_id,
                        },
                    )
                    .await;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "load reviewers failed; skipping approval restoration");
            }
        }
    } else if let (true, true, Some(true), Some(commit_sha)) = (
        pr_is_open,
        snapshot.blocking > 0,
        snapshot.head_is_fresh(),
        snapshot.latest_head_sha.as_deref(),
    ) {
        // 未解決の指摘がある間は変更要求を出し、承認があれば取り消す。head が違うときは
        // 何もしない（push 後の古い承認は branch protection に任せる）。
        // 再レビュー待ちだけのときも出さない（本文は未解決の指摘を理由にしている）
        request_changes_as_reviewers(
            job,
            state,
            integration,
            repo,
            &snapshot,
            commit_sha,
            pr_author_github_id,
        )
        .await;
    }
    Ok(())
}

/// task が変更を求めたまま（最後の決定が目印付きの `REQUEST_CHANGES`）で、
/// `commit_sha` にラウンドを出していない人の GitHub login を返す。
///
/// その人の変更要求は、本人が承認で上書きするまで保護ブランチでマージを止める。
/// 新しい head を見ていない人を代わりに承認はしないので、再レビューを待つ。
/// 今の head にラウンドを出した人は、マージ可になれば承認し直す（`approve_as_reviewer`）。
///
/// レビュー一覧の取得失敗や打ち切りはベストエフォートで、待ちなしとして扱い warn に残す。
async fn awaiting_rereview(
    job: &ReviewSummaryJob,
    state: &JobState,
    integration: &GithubIntegration,
    repo: &service::reviews::RepoRef,
    app_token: &str,
    commit_sha: &str,
) -> Result<Vec<String>, BoxDynError> {
    let marker = service::github::pr_comments::revoke_marker(job.project_id);
    let revoked = match service::github::pr_comments::revoked_reviewers(
        &state.http_client,
        app_token,
        &integration.repo_owner,
        &integration.repo_name,
        job.pr_number,
        &marker,
    )
    .await
    {
        Ok(Some(revoked)) => revoked,
        Ok(None) => {
            tracing::warn!(project_id = %job.project_id, pr = job.pr_number, "too many reviews to find revoked reviewers; not waiting for re-review");
            return Ok(Vec::new());
        }
        Err(e) => {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "list reviews failed; not waiting for re-review");
            return Ok(Vec::new());
        }
    };
    if revoked.is_empty() {
        return Ok(Vec::new());
    }

    let reviewers = service::reviews::reviewer_ids_at_head(
        &state.db,
        job.project_id,
        repo,
        job.pr_number,
        commit_sha,
    )
    .await?;
    let reviewed_here =
        service::oauth::github_app::github_app_user_ids(&state.db, &reviewers).await?;
    Ok(revoked
        .into_iter()
        .filter(|r| !reviewed_here.contains(&r.github_user_id))
        .map(|r| r.login)
        .collect())
}

/// [`approve_as_reviewer`] の宛先と条件。
#[derive(Clone, Copy)]
struct ApproveRequest<'a> {
    commit_sha: &'a str,
    reviewer_id: Uuid,
    only_after_revoke: bool,
    /// PR 作者の GitHub ユーザー ID。取れなければ `None`
    pr_author_github_id: Option<i64>,
}

/// 本人が PR の作者か。GitHub は自分の PR への Approve / Request changes を 422 で拒み、
/// 何も残らないので、同じ試みを遷移のたびに繰り返さないよう投稿の前に飛ばす。
/// 作者が分からないときは `false`（従来どおり試みる）。
fn is_pr_author(pr_author_github_id: Option<i64>, reviewer_github_id: i64) -> bool {
    pr_author_github_id == Some(reviewer_github_id)
}

/// レビュワー本人の名義で、PR を `commit_sha` に対して Approve する。
/// `only_after_revoke` は、task が取り消した承認の承認し直し専用。
///
/// 本人の承認なので、GitHub の規則（PR 作者は自分の PR を承認できない・write 権限が要る・
/// Code Owners）がそのまま効く。bot 名義では task のゲートの写しになり、空のラウンド
/// 1 本で GitHub 側の承認条件まで満たせてしまう（仕様 §2）ので、連携が無いときも
/// bot では代わりに承認しない。
///
/// 失敗してもジョブは失敗にしない。コメントは更新済みで、再試行は同じ失敗を繰り返す
/// だけ。取りこぼしは次の遷移・ラウンドで拾い直す。
async fn approve_as_reviewer(
    job: &ReviewSummaryJob,
    state: &JobState,
    integration: &GithubIntegration,
    request: &ApproveRequest<'_>,
) {
    let ApproveRequest {
        commit_sha,
        reviewer_id,
        only_after_revoke,
        pr_author_github_id,
    } = *request;
    let token = match service::oauth::github_app::github_app_user_token(
        &state.db,
        &state.http_client,
        &state.oauth_settings,
        reviewer_id,
    )
    .await
    {
        Ok(Some(token)) => token,
        Ok(None) => {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "reviewer has not linked GitHub for approvals; skipping approval");
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "load reviewer's GitHub token failed");
            return;
        }
    };

    if is_pr_author(pr_author_github_id, token.github_user_id) {
        tracing::debug!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "reviewer is the pull request author; skipping approval");
        return;
    }

    match service::github::pr_comments::approve_pull_request(
        &state.http_client,
        &token.access_token,
        &service::github::pr_comments::ApproveTarget {
            owner: &integration.repo_owner,
            repo: &integration.repo_name,
            number: job.pr_number,
            commit_sha,
            approver_id: token.github_user_id,
            revoke_marker: &service::github::pr_comments::revoke_marker(job.project_id),
            only_after_revoke,
        },
    )
    .await
    {
        Ok(ApproveOutcome::Approved) => {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, commit_sha, %reviewer_id, "pull request approved by reviewer");
        }
        Ok(ApproveOutcome::AlreadyApproved) => {}
        // PR 作者がレビュワーだと GitHub が拒む。仕組みどおりの結果なので warn にしない
        Ok(ApproveOutcome::Unprocessable(body)) => {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, body, "GitHub declined the approval");
        }
        // 401 は連携が取り消された、403 はリポジトリへの権限が無いか App の権限が足りない
        Err(e) => {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "approve pull request failed");
        }
    }
}

/// マージ可でなくなった PR で、今の head に対するラウンドを出した全レビュワーについて、
/// 承認の取り消しと、自分のラウンドに未解決の High / Medium がある人の変更要求を出す。
///
/// 承認したのが前のラウンドの人の場合があるので、最新ラウンドの作成者だけにしない。
/// 判定は [`service::github::pr_comments::request_changes`]。失敗はベストエフォート。
async fn request_changes_as_reviewers(
    job: &ReviewSummaryJob,
    state: &JobState,
    integration: &GithubIntegration,
    repo: &service::reviews::RepoRef,
    snapshot: &service::reviews::SummarySnapshot,
    commit_sha: &str,
    pr_author_github_id: Option<i64>,
) {
    let reviewers = match service::reviews::reviewer_ids_at_head(
        &state.db,
        job.project_id,
        repo,
        job.pr_number,
        commit_sha,
    )
    .await
    {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "load reviewers failed; skipping change requests");
            return;
        }
    };
    let blocking_owners: std::collections::HashSet<Uuid> =
        match service::reviews::reviewer_ids_with_blocking_findings(
            &state.db,
            job.project_id,
            repo,
            job.pr_number,
        )
        .await
        {
            Ok(ids) => ids.into_iter().collect(),
            Err(e) => {
                tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "load reviewers with blocking findings failed; skipping change requests");
                return;
            }
        };
    let marker = service::github::pr_comments::revoke_marker(job.project_id);

    for reviewer_id in reviewers {
        let token = match service::oauth::github_app::github_app_user_token(
            &state.db,
            &state.http_client,
            &state.oauth_settings,
            reviewer_id,
        )
        .await
        {
            Ok(Some(token)) => token,
            Ok(None) => {
                tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "reviewer has not linked GitHub; skipping change request");
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "load reviewer's GitHub token failed");
                continue;
            }
        };

        if is_pr_author(pr_author_github_id, token.github_user_id) {
            tracing::debug!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "reviewer is the pull request author; skipping change request");
            continue;
        }

        match service::github::pr_comments::request_changes(
            &state.http_client,
            &token.access_token,
            &service::github::pr_comments::RequestChangesTarget {
                owner: &integration.repo_owner,
                repo: &integration.repo_name,
                number: job.pr_number,
                commit_sha,
                reviewer_id: token.github_user_id,
                own_blocking: blocking_owners.contains(&reviewer_id),
                revoke_marker: &marker,
                findings_url: snapshot.findings_url.as_deref(),
            },
        )
        .await
        {
            Ok(RequestChangesOutcome::Requested) => {
                tracing::info!(project_id = %job.project_id, pr = job.pr_number, commit_sha, %reviewer_id, "changes requested by reviewer");
            }
            Ok(RequestChangesOutcome::Revoked) => {
                tracing::info!(project_id = %job.project_id, pr = job.pr_number, commit_sha, %reviewer_id, "approval revoked");
            }
            Ok(RequestChangesOutcome::NotNeeded) => {}
            Ok(RequestChangesOutcome::Truncated) => {
                tracing::warn!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "too many reviews to find the last decision; skipping change request");
            }
            Ok(RequestChangesOutcome::Unprocessable(body)) => {
                tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, body, "GitHub declined the change request");
            }
            Err(e) => {
                tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "request changes failed");
            }
        }
    }
}

/// PR の作者へ、その人が知らないまま増えていたラウンドを知らせる。
///
/// 初回の起票時点では作者が分からないので、この要約ジョブが GitHub から取得して補う。
///
/// 冪等: 宛先は「`pr_author` が NULL だったラウンド」だけで、その列が NULL から
/// 埋まるのはラウンドごとに 1 回きり。起票時に通知済みの場合も通知側で重複を除く。
async fn notify_pr_author<C: ConnectionTrait>(
    db: &C,
    meta: &service::github::pr_comments::PullRequestMeta,
    rounds: Vec<entity::reviews::Model>,
) -> Result<(), BoxDynError> {
    let Some(login) = meta.user.as_ref().map(|u| u.login.as_str()) else {
        return Ok(());
    };
    let Some(author_id) = service::forge::identity::user_id_for_login(
        db,
        service::forge::integration::GITHUB_HOST,
        service::forge::integration::GITHUB_HOST_URL,
        login,
    )
    .await?
    else {
        return Ok(());
    };
    for round in rounds {
        // 自分で出したラウンドは自分に知らせない
        if round.reviewer_id == author_id || round.carried_by == Some(author_id) {
            continue;
        }
        let findings = service::reviews::round_findings(db, round.id).await?;
        service::notifications::notify_review_round_created_to(db, &round, &findings, author_id)
            .await?;
    }
    Ok(())
}

/// 画面の指摘一覧 URL（`/{tenant}/projects/{KEY}/reviews?pr=N`）。
/// プロジェクトかテナントが引けなければリンクを出さない（間違った URL より無い方がよい）。
async fn review_findings_url(
    db: &sea_orm::DatabaseConnection,
    base: &str,
    project_id: Uuid,
    pr_number: i32,
) -> Result<Option<String>, anyhow::Error> {
    let Some(project) = entity::projects::Entity::find_by_id(project_id)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let Some(tenant) = entity::tenants::Entity::find_by_id(project.tenant_id)
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(format!(
        "{base}/{}/projects/{}/reviews?pr={pr_number}",
        tenant.display_id, project.key
    )))
}

pub fn worker_concurrency(settings: &Settings) -> usize {
    settings.github_webhook_worker_concurrency
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ジョブペイロードは Postgres の apalis.jobs に平文で永続化されるため、
    /// トークン等の機微情報を含めてはならない。
    ///
    /// リポジトリ名は機微情報ではないので載せてよい（載せないと、投入時と実行時で
    /// 連携先が変わったときに印の鍵がずれる）。
    #[test]
    fn payload_contains_no_sensitive_fields() {
        let job = ReviewSummaryJob {
            project_id: Uuid::new_v4(),
            pr_number: 618,
            repo_owner: "koyori-app".into(),
            repo_name: "task".into(),
            host: "forgejo".into(),
            host_url: "https://code.example.org".into(),
        };
        let value = serde_json::to_value(&job).expect("serialize job");
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("payload is a JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "host",
                "host_url",
                "pr_number",
                "project_id",
                "repo_name",
                "repo_owner"
            ]
        );
    }

    /// `host` の無い旧いジョブ（移行の前に積まれたもの）は GitHub のジョブとして読み、
    /// 印とロックの鍵も今までの `owner/name` のまま
    #[test]
    fn old_payload_without_host_is_read_as_github() {
        let job: ReviewSummaryJob = serde_json::from_value(serde_json::json!({
            "project_id": Uuid::nil(),
            "pr_number": 10,
            "repo_owner": "org",
            "repo_name": "app",
        }))
        .expect("deserialize old job");
        assert_eq!(job.host(), ("github", "https://github.com"));
        assert_eq!(job.repo_key(), "org/app");

        // 未連携のラウンドはホストも空のまま
        let unlinked: ReviewSummaryJob = serde_json::from_value(serde_json::json!({
            "project_id": Uuid::nil(),
            "pr_number": 10,
            "repo_owner": "",
            "repo_name": "",
        }))
        .expect("deserialize unlinked job");
        assert_eq!(unlinked.host(), ("", ""));
        assert_eq!(unlinked.repo_key(), "/");
    }

    /// 同名のリポジトリでも、GitHub と Forgejo の印・ロックは別の鍵になる
    #[test]
    fn repo_key_separates_hosts() {
        let job = |host: &str, host_url: &str| ReviewSummaryJob {
            project_id: Uuid::nil(),
            pr_number: 10,
            repo_owner: "org".into(),
            repo_name: "app".into(),
            host: host.into(),
            host_url: host_url.into(),
        };
        assert_eq!(job("github", "https://github.com").repo_key(), "org/app");
        assert_eq!(
            job("forgejo", "https://code.example.org").repo_key(),
            "forgejo:https://code.example.org:org/app"
        );
    }
}
