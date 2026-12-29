//! レビュー指摘の要約を PR コメントへ反映するジョブ。
//!
//! ラウンドの起票時と指摘の状態遷移時に投入される。GitHub には
//! マーカー付きのコメント 1 本だけを置き、以後は同じコメントを編集する
//! （仕様 `docs/dev/features/review-findings/github-comment.md`）。
//!
//! 失敗はベストエフォート: 投稿・編集に失敗しても API 側の起票・遷移は
//! 巻き戻さない。GitHub・Forgejo の連携の無いプロジェクトでは何もしない。
//! Forgejo では要約コメントをインスタンスの Bot が書き、承認・変更要求はレビュワーが
//! Forgejo の OAuth で保存したトークンで出す（流れと判定は GitHub と同じ。[`Forge`]）。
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
use apalis_postgres::{PgPool, PostgresStorage};
use sea_orm::{ConnectionTrait, EntityTrait, QuerySelect, TransactionTrait};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::cache::redis::RedisConnection;
use common::settings::Settings;
use service::forge::integration::{
    ForgejoIntegration, GithubIntegration, GitlabIntegration, Integration,
};
use service::github::pr_comments::{
    ApproveOutcome, ApproveTarget, RequestChangesOutcome, RequestChangesTarget, RevokedReviewer,
};

use crate::JobState;

pub const QUEUE_NAME: &str = "review_summary";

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
    /// 投入時に見ていたホスト（`github` / `forgejo` / `gitlab`）。連携が無ければ空文字列。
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

pub type ReviewSummaryStorage = crate::JobStorage<ReviewSummaryJob>;

pub fn build_storage(pool: &PgPool, _settings: &Settings) -> PostgresStorage<ReviewSummaryJob> {
    PostgresStorage::new(pool).with_config(crate::storage_config(QUEUE_NAME))
}

/// ワーカーが使う backend。INSERT の通知（LISTEN）と、取りこぼしを拾う定期の poll を併用する。
/// ワーカーの世代ごとに作り直す（通知の接続は世代ごとに張る）。
pub fn worker_backend(
    storage: &PostgresStorage<ReviewSummaryJob>,
) -> crate::WorkerBackend<ReviewSummaryJob> {
    crate::worker_backend(storage, Duration::from_secs(POLL_INTERVAL_SECS))
}

pub async fn setup(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<ReviewSummaryStorage>, anyhow::Error> {
    PostgresStorage::setup(pool).await?;
    Ok(Arc::new(crate::JobStorage(build_storage(pool, settings))))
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
    let mut storage = storage.0.clone();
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

/// [`enqueue_best_effort`] に加えて、同じリポジトリの同じ PR／MR を連携している**他の**プロジェクトの
/// 要約のジョブも積む。
///
/// 要約はプロジェクトごとに判じ、Bot の review の状態は PR／MR に一つしかない。プロジェクト B の要約が、
/// A の未解決の指摘のために承認や解除を見送ると、A の指摘が片付いても B のジョブは積まれず、承認や
/// 解除が出ないまま残る。指摘の遷移・ラウンドの作成・引き継ぎ・指摘の編集のどこでも、操作した
/// プロジェクトだけでなく同じ PR／MR を連携する他のプロジェクトのジョブも積み、各ジョブが実行時に
/// 最新の状態を読み直して決める。他のプロジェクトの中身（指摘）は読まず、積むだけ。
///
/// 他のプロジェクトを引けなくても、操作したプロジェクトのジョブは積む（ベストエフォート）。
/// 連携先が差し替わった後（ラウンドの見たリポジトリと今の連携先が違う）は、他を探す鍵を作れないので、
/// 操作したプロジェクトの分だけ積む。
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_best_effort_with_peers(
    storage: &ReviewSummaryStorage,
    redis: &RedisConnection,
    db: &service::DbHandle,
    project_id: Uuid,
    host: &str,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
) {
    enqueue_best_effort(
        storage, redis, project_id, host, host_url, repo_owner, repo_name, pr_number,
    )
    .await;
    let peers = match peer_repos(
        db, project_id, host, host_url, repo_owner, repo_name, pr_number,
    )
    .await
    {
        Ok(peers) => peers,
        Err(e) => {
            tracing::warn!(error = %e, %project_id, pr_number, "list the other projects on the pull request failed; their summaries are not enqueued");
            return;
        }
    };
    for peer in peers {
        enqueue_best_effort(
            storage,
            redis,
            peer.project_id,
            &peer.host,
            &peer.host_url,
            &peer.owner,
            &peer.name,
            pr_number,
        )
        .await;
    }
}

/// 他のプロジェクトの要約のジョブを積むための、各プロジェクト自身の連携先（名前は各自の連携の行の表記）。
struct PeerRepo {
    project_id: Uuid,
    host: String,
    host_url: String,
    owner: String,
    name: String,
}

async fn peer_repos(
    db: &service::DbHandle,
    project_id: Uuid,
    host: &str,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    pr_number: i32,
) -> Result<Vec<PeerRepo>, sea_orm::DbErr> {
    let Some(own) = service::forge::integration::find_for_project(db, project_id).await? else {
        return Ok(Vec::new());
    };
    let own_repo = service::reviews::RepoRef::from_integration(Some(&own));
    // GitHub の名前は大小を区別しない。ほかは文字どおり同じときだけ
    let same_name = |a: &str, b: &str| {
        if host == service::forge::integration::GITHUB_HOST {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    if own_repo.host != host
        || own_repo.host_url != host_url
        || !same_name(&own_repo.owner, repo_owner)
        || !same_name(&own_repo.name, repo_name)
    {
        return Ok(Vec::new());
    }
    let key = service::reviews::pull_request_key(&own, pr_number);
    Ok(
        service::reviews::other_project_integrations(db, project_id, &key)
            .await?
            .iter()
            .map(|other| {
                let repo = service::reviews::RepoRef::from_integration(Some(other));
                PeerRepo {
                    project_id: other.project_id(),
                    host: repo.host,
                    host_url: repo.host_url,
                    owner: repo.owner,
                    name: repo.name,
                }
            })
            .collect(),
    )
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
    process_with_limits(job, state, service::reviews::ReviewStateLimits::default()).await
}

/// [`process`] の本体。Bot の review の状態を変える区間の上限（`limits`）を試験で縮められるよう分けてある
pub async fn process_with_limits(
    job: ReviewSummaryJob,
    state: Data<JobState>,
    limits: service::reviews::ReviewStateLimits,
) -> Result<(), BoxDynError> {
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
        // 自分の番ではないだけで、失敗ではない。失敗にして再試行に任せると、
        // 試行の回数を使い、使い切れば Sentry に出る。待つ間も「更新待ち」の印が
        // 残るので、以降の遷移は合流で捨てられる。印を落として積み直し、
        // 待つのはキューに任せる
        tracing::info!(
            project_id = %job.project_id,
            pr = job.pr_number,
            "another review summary update is running; re-enqueueing"
        );
        requeue_after_lock_conflict(&job, &state, &repo_key).await;
        return Ok(());
    };

    // panic でも放す。残すと次の試行が自分のロックを他人のものと見て積み直し、試行の上限が効かない
    crate::worker::finally_unwind(
        update_summary(
            &job,
            &state,
            integration.as_ref(),
            &repo,
            &repo_key,
            &limits,
        ),
        async {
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
        },
    )
    .await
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

/// 投稿先のホストごとの操作。判定と流れは共通で、API の呼び方と資格情報だけが違う。
///
/// GitHub は App のインストールのトークンと App の bot、Forgejo はインスタンスの Bot の
/// トークンで読み書きし、承認と変更要求はどちらもレビュワー本人のトークンで出す。
enum Forge<'a> {
    Github {
        integration: &'a GithubIntegration,
        app_token: String,
        /// 要約コメントの持ち主（`{app-name}[bot]`）
        bot_login: String,
    },
    Forgejo {
        integration: &'a ForgejoIntegration,
        bot: service::forgejo::client::ForgejoClient,
        /// 要約コメントの持ち主（Bot のユーザー ID）
        bot_user_id: i64,
    },
    /// 要約の note を出し、Bot の名義で変更の要求を付けて外す。承認はしない
    /// （`service::gitlab::review_summary`）
    Gitlab {
        integration: &'a GitlabIntegration,
        bot: service::gitlab::client::GitlabClient,
        /// 要約の note の持ち主（Bot の利用者 id）
        bot_user_id: i64,
    },
}

/// 投稿の前に読む PR の状態。
struct PrMeta {
    title: String,
    author_login: Option<String>,
    /// 作者のホスト上のユーザー ID。改名しても変わらないので、レビュワー本人との照合に使う
    author_id: Option<i64>,
    head_sha: Option<String>,
    open: bool,
}

/// レビュワー本人のトークンと、そのホスト上のユーザー ID。
struct ReviewerToken {
    access_token: String,
    user_id: i64,
}

impl Forge<'_> {
    fn host_name(&self) -> &'static str {
        match self {
            Self::Github { .. } => "GitHub",
            Self::Forgejo { .. } => "Forgejo",
            Self::Gitlab { .. } => "GitLab",
        }
    }

    fn owner(&self) -> &str {
        match self {
            Self::Github { integration, .. } => &integration.repo_owner,
            Self::Forgejo { integration, .. } => &integration.repo_owner,
            Self::Gitlab { integration, .. } => &integration.repo_owner,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Github { integration, .. } => &integration.repo_name,
            Self::Forgejo { integration, .. } => &integration.repo_name,
            Self::Gitlab { integration, .. } => &integration.repo_name,
        }
    }

    /// PR の作者の task のユーザーを引くときのホスト。
    fn identity(&self) -> (&str, &str) {
        match self {
            Self::Github { .. } => (
                service::forge::integration::GITHUB_HOST,
                service::forge::integration::GITHUB_HOST_URL,
            ),
            Self::Forgejo { integration, .. } => (
                service::forge::integration::FORGEJO_HOST,
                &integration.host_url,
            ),
            Self::Gitlab { integration, .. } => (
                service::forge::integration::GITLAB_HOST,
                &integration.host_url,
            ),
        }
    }

    async fn fetch_pull_request(
        &self,
        state: &JobState,
        number: i32,
    ) -> Result<PrMeta, anyhow::Error> {
        match self {
            Self::Github { app_token, .. } => {
                let meta = service::github::pr_comments::fetch_pull_request(
                    &state.http_client,
                    app_token,
                    self.owner(),
                    self.name(),
                    number,
                )
                .await?;
                Ok(PrMeta {
                    author_login: meta.user.as_ref().map(|u| u.login.clone()),
                    author_id: meta.user.as_ref().and_then(|u| u.id),
                    head_sha: meta.head.map(|h| h.sha),
                    open: meta.state.as_deref() == Some("open"),
                    title: meta.title,
                })
            }
            Self::Forgejo { bot, .. } => {
                let pr = service::forgejo::pr_comments::fetch_pull_request(
                    bot,
                    self.owner(),
                    self.name(),
                    number,
                )
                .await?;
                Ok(PrMeta {
                    author_login: Some(pr.user.login),
                    author_id: Some(pr.user.id),
                    head_sha: Some(pr.head.sha),
                    open: pr.state == "open",
                    title: pr.title,
                })
            }
            Self::Gitlab {
                integration, bot, ..
            } => {
                let mr = bot
                    .merge_request(
                        &service::gitlab::client::ProjectRef::Id(integration.repo_id),
                        i64::from(number),
                    )
                    .await?;
                Ok(PrMeta {
                    author_login: Some(mr.author.username),
                    author_id: Some(mr.author.id),
                    head_sha: mr.sha,
                    open: mr.state == "opened",
                    title: mr.title,
                })
            }
        }
    }

    async fn upsert_summary_comment(
        &self,
        state: &JobState,
        number: i32,
        marker: &str,
        known_comment_id: Option<i64>,
        body: &str,
    ) -> Result<i64, anyhow::Error> {
        match self {
            Self::Github {
                app_token,
                bot_login,
                ..
            } => {
                service::github::pr_comments::upsert_summary_comment(
                    &state.http_client,
                    app_token,
                    &service::github::pr_comments::SummaryCommentTarget {
                        owner: self.owner(),
                        repo: self.name(),
                        number,
                        marker,
                        bot_login,
                        known_comment_id,
                        body,
                    },
                )
                .await
            }
            Self::Forgejo {
                bot, bot_user_id, ..
            } => Ok(service::forgejo::pr_comments::upsert_summary_comment(
                bot,
                &service::forgejo::pr_comments::SummaryCommentTarget {
                    owner: self.owner(),
                    repo: self.name(),
                    number,
                    marker,
                    bot_user_id: *bot_user_id,
                    known_comment_id,
                    body,
                },
            )
            .await?),
            Self::Gitlab {
                integration,
                bot,
                bot_user_id,
            } => Ok(service::gitlab::review_summary::upsert_summary_note(
                bot,
                &service::gitlab::review_summary::SummaryNote {
                    repo_id: integration.repo_id,
                    number,
                    marker,
                    bot_user_id: *bot_user_id,
                    known_note_id: known_comment_id,
                    body,
                },
            )
            .await?),
        }
    }

    async fn revoked_reviewers(
        &self,
        state: &JobState,
        number: i32,
        marker: &str,
    ) -> Result<Option<Vec<RevokedReviewer>>, anyhow::Error> {
        match self {
            Self::Github { app_token, .. } => {
                service::github::pr_comments::revoked_reviewers(
                    &state.http_client,
                    app_token,
                    self.owner(),
                    self.name(),
                    number,
                    marker,
                )
                .await
            }
            Self::Forgejo { bot, .. } => Ok(service::forgejo::pr_comments::revoked_reviewers(
                bot,
                self.owner(),
                self.name(),
                number,
                marker,
            )
            .await?),
            // 変更の要求を出さないので、取り消した人も無い
            Self::Gitlab { .. } => Ok(Some(Vec::new())),
        }
    }

    /// `user_ids` のうち、このホストと連携している人のホスト上のユーザー ID。
    async fn linked_user_ids(
        &self,
        state: &JobState,
        user_ids: &[Uuid],
    ) -> Result<Vec<i64>, anyhow::Error> {
        match self {
            Self::Github { .. } => {
                service::oauth::github_app::github_app_user_ids(&state.db, user_ids).await
            }
            Self::Forgejo { integration, .. } => {
                service::oauth::forgejo::forgejo_user_ids(
                    &state.db,
                    &integration.host_url,
                    user_ids,
                )
                .await
            }
            Self::Gitlab { .. } => Ok(Vec::new()),
        }
    }

    /// レビュワー本人のトークン。連携が無ければ `None`。残りの期限が `min_lifetime` に足りなければ、
    /// 使う前に更新して保存し直す（更新の余裕を `min_lifetime` に広げる）。
    async fn reviewer_token(
        &self,
        state: &JobState,
        reviewer_id: Uuid,
        min_lifetime: Duration,
    ) -> Result<Option<ReviewerToken>, anyhow::Error> {
        let margin_secs = i64::try_from(min_lifetime.as_secs()).unwrap_or(i64::MAX);
        match self {
            Self::Github { .. } => Ok(
                service::oauth::github_app::github_app_user_token_with_margin(
                    &state.db,
                    &state.http_client,
                    &state.oauth_settings,
                    reviewer_id,
                    margin_secs,
                )
                .await?
                .map(|t| ReviewerToken {
                    access_token: t.access_token,
                    user_id: t.github_user_id,
                }),
            ),
            Self::Forgejo { integration, .. } => {
                Ok(service::oauth::forgejo::forgejo_user_token_with_margin(
                    &state.db,
                    &state.oauth_settings,
                    &integration.host_url,
                    reviewer_id,
                    margin_secs,
                )
                .await?
                .map(|t| ReviewerToken {
                    access_token: t.access_token,
                    user_id: t.forgejo_user_id,
                }))
            }
            Self::Gitlab { .. } => Ok(None),
        }
    }

    /// 本人の名義で投稿する Forgejo のクライアント。
    fn user_client(
        state: &JobState,
        integration: &ForgejoIntegration,
        token: &str,
    ) -> Result<service::forgejo::client::ForgejoClient, anyhow::Error> {
        let settings = state
            .settings
            .forgejo
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("forgejo is not configured"))?;
        service::forgejo::client::user_client(settings, &integration.host_url, token)
    }

    async fn approve(
        &self,
        state: &JobState,
        token: &str,
        target: &ApproveTarget<'_>,
    ) -> Result<ApproveOutcome, anyhow::Error> {
        match self {
            Self::Github { .. } => {
                service::github::pr_comments::approve_pull_request(
                    &state.http_client,
                    token,
                    target,
                )
                .await
            }
            Self::Forgejo { integration, .. } => {
                let client = Self::user_client(state, integration, token)?;
                service::forgejo::pr_comments::approve_pull_request(&client, target).await
            }
            Self::Gitlab { .. } => Err(anyhow::anyhow!("gitlab approvals are not supported")),
        }
    }

    async fn request_changes(
        &self,
        state: &JobState,
        token: &str,
        target: &RequestChangesTarget<'_>,
    ) -> Result<RequestChangesOutcome, anyhow::Error> {
        match self {
            Self::Github { .. } => {
                service::github::pr_comments::request_changes(&state.http_client, token, target)
                    .await
            }
            Self::Forgejo { integration, .. } => {
                let client = Self::user_client(state, integration, token)?;
                service::forgejo::pr_comments::request_changes(&client, target).await
            }
            Self::Gitlab { .. } => Err(anyhow::anyhow!("gitlab change requests are not supported")),
        }
    }
}

/// 投稿の失敗のうち、ジョブを失敗にして再試行するもの。
///
/// 承認・変更要求の失敗はふつう再試行しても同じ失敗を繰り返すだけなので warn に留めるが、
/// Forgejo がレビューを送った値と違う `state`（保留など）で記録したときは、承認したつもりで
/// 何も効いていない。エラーとして残し、ジョブの再試行に任せる。
/// Forgejo の一時的な失敗（5xx・429・接続・タイムアウト。トークン更新を含む）も再試行する。
/// 再実行しても要約は同じコメントの編集、承認・変更要求は既にあれば送らないので重ならない。
/// GitHub の経路は従来どおり warn に留める。
fn must_retry(forge: &Forge<'_>, error: &anyhow::Error) -> bool {
    use service::forgejo::client::ForgejoError;
    if error.is::<service::forgejo::pr_comments::ReviewStateMismatch>() {
        return true;
    }
    let transient_status = |s: u16| s >= 500 || s == 429;
    matches!(forge, Forge::Forgejo { .. })
        && error.chain().any(|cause| {
            if let Some(e) = cause.downcast_ref::<ForgejoError>() {
                matches!(e, ForgejoError::Transport(_)) || e.status().is_some_and(transient_status)
            } else if let Some(e) = cause.downcast_ref::<reqwest::Error>() {
                e.is_timeout()
                    || e.is_connect()
                    || e.status().is_some_and(|s| transient_status(s.as_u16()))
            } else {
                false
            }
        })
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
    limits: &service::reviews::ReviewStateLimits,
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

    // 連携の無いプロジェクトでは投稿しない（起票・管理自体は task 側で完結する）
    let forge = match integration {
        Some(Integration::Github(integration)) => {
            let Some(github) = state.settings.github_app.as_ref() else {
                tracing::warn!("github app is not configured; skipping review summary");
                return Ok(());
            };
            Forge::Github {
                integration,
                app_token: service::github::installation_token(
                    &state.http_client,
                    github,
                    integration.installation_id,
                )
                .await?,
                bot_login: format!("{}[bot]", github.github_app_name),
            }
        }
        Some(Integration::Forgejo(integration)) => {
            let Some(forgejo) = state.settings.forgejo.as_ref() else {
                tracing::warn!("forgejo is not configured; skipping review summary");
                return Ok(());
            };
            let bot = service::forgejo::client::bot_client(forgejo, &integration.host_url)?;
            // shortcut: Bot の ID をジョブごとに 1 回引く。要約は合流するので回数は少ない。
            // 増えたら Redis に 1 時間ほど控える
            let bot_user_id = bot.current_user().await?.id;
            Forge::Forgejo {
                integration,
                bot,
                bot_user_id,
            }
        }
        Some(Integration::Gitlab(integration)) => {
            let Some(gitlab) = state.settings.gitlab.as_ref() else {
                tracing::warn!("gitlab is not configured; skipping review summary");
                return Ok(());
            };
            let bot = service::gitlab::client::bot_client(gitlab, &integration.host_url)?;
            let bot_user_id = match bot.current_user().await {
                Ok(user) => user.id,
                Err(e) if matches!(e.status(), Some(401 | 403)) => {
                    tracing::warn!(error = %e, project_id = %job.project_id, "gitlab refused the bot token; skipping review summary");
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
            };
            Forge::Gitlab {
                integration,
                bot,
                bot_user_id,
            }
        }
        None => {
            tracing::debug!(project_id = %job.project_id, "no forge integration; skipping review summary");
            return Ok(());
        }
    };

    // 表示用の PR メタは取れたときだけ更新する。取れなくても要約は出す
    // （PR 番号だけで用は足りるので、ここで止めると本題を落とす）。
    // 同じ応答に現在の head が入っているので、鮮度の照合にも使う（仕様 §7）
    // ホストから読む間に webhook が PR 行を新しくしたら、メタを書かない（古い題・head で上書きしない）
    let seen_updated_at =
        service::reviews::find_pull_request(&state.db, job.project_id, repo, job.pr_number)
            .await?
            .map(|pull_request| pull_request.updated_at);
    let (current_head_sha, pr_is_open, pr_author_id) =
        match forge.fetch_pull_request(state, job.pr_number).await {
            Ok(meta) => {
                let txn = state.db.begin().await?;
                // PR 行が無い（ラウンドが無い）なら、メタは書かず通知もしない
                if let Some(pull_request) =
                    service::reviews::find_pull_request(&txn, job.project_id, repo, job.pr_number)
                        .await?
                {
                    // ロックは PR 行 → プロジェクト行の順に取る（webhook の PR 行の UPSERT →
                    // 通知の FK 検査と同じ順。逆にすると循環する）
                    service::reviews::record_pull_request_meta(
                        &txn,
                        pull_request.id,
                        // 読む前に行が無かった（その間に起票された）なら、今の行を基準にする
                        seen_updated_at.unwrap_or(pull_request.updated_at),
                        &meta.title,
                        meta.author_login.as_deref(),
                        meta.head_sha.as_deref(),
                    )
                    .await?;
                    // 起票時の next_round と同じ行をロックし、対象取得と印の間の
                    // ラウンド追加を防ぐ（印だけ付き、通知されないラウンドを作らない）。
                    entity::projects::Entity::find_by_id(job.project_id)
                        .lock(sea_orm::sea_query::LockType::Update)
                        .one(&txn)
                        .await?;
                    // 通知と印を 1 つの txn にまとめる。作者が取れなければ印を付けず、次の実行でやり直す
                    if meta.author_login.is_some() {
                        let unnotified = service::reviews::rounds_awaiting_author_notice(
                            &txn,
                            job.project_id,
                            repo,
                            job.pr_number,
                        )
                        .await?;
                        let review_ids: Vec<Uuid> =
                            unnotified.iter().map(|round| round.id).collect();
                        let (host, host_url) = forge.identity();
                        notify_pr_author(
                            &txn,
                            host,
                            host_url,
                            meta.author_login.as_deref(),
                            unnotified,
                        )
                        .await?;
                        service::reviews::mark_author_notified(&txn, &review_ids).await?;
                    }
                }
                txn.commit().await?;
                (meta.head_sha, meta.open, meta.author_id)
            }
            // GitLab の一時的な失敗は、再試行すれば鮮度まで出せる
            Err(e)
                if matches!(forge, Forge::Gitlab { .. })
                    && e.downcast_ref::<service::gitlab::client::GitlabError>()
                        .is_some_and(service::gitlab::review_summary::is_transient) =>
            {
                return Err(e.into());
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
    // 取り消した人の変更要求はホストに残る（push で取り下げられるのは承認だけ）。
    // その人が今の head にラウンドを出すまではマージ可にしない
    if let (true, true, Some(commit_sha)) = (
        pr_is_open,
        snapshot.clean_and_fresh(),
        snapshot.latest_head_sha.clone(),
    ) {
        snapshot.awaiting_rereview =
            awaiting_rereview(job, state, &forge, repo, &commit_sha).await?;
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
    let comment_id = match forge
        .upsert_summary_comment(state, job.pr_number, &marker, known_comment_id, &body)
        .await
    {
        Ok(id) => id,
        // Bot の権限の不足は再送しても変わらない
        Err(e)
            if matches!(forge, Forge::Gitlab { .. })
                && matches!(
                    e.downcast_ref::<service::gitlab::client::GitlabError>()
                        .and_then(|e| e.status()),
                    Some(401 | 403)
                ) =>
        {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "gitlab refused the review summary note");
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };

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

    // GitLab は Bot の名義の変更の要求だけを付けて外す。Bot の承認は必須の承認の数に
    // 数えられうるので付けず、本人の名義は書き込める本人の token が無いので出せない
    if let Forge::Gitlab {
        integration,
        bot,
        bot_user_id,
    } = &forge
    {
        let decision = service::gitlab::review_summary::decide_bot_review(
            pr_is_open,
            snapshot.merge_ready(),
            snapshot.blocking,
            snapshot.head_is_fresh(),
        );
        if let Some(head_sha) = snapshot.latest_head_sha.as_deref()
            && decision != service::gitlab::review_summary::BotReview::Leave
        {
            change_bot_review_in_section(
                job,
                state,
                integration,
                bot,
                *bot_user_id,
                repo,
                head_sha,
                decision,
                limits,
            )
            .await?;
        }
        return Ok(());
    }

    // GitHub と Forgejo は、レビュワー本人の名義で承認と変更要求を出す。Bot の review の状態は
    // PR ごとに一つなので、同じ PR を連携する他のプロジェクトのジョブと、PR ごとのロックで直列にする
    let Some(integration) = integration else {
        return Ok(());
    };
    // merge_ready は現在の head とレビューした commit の一致まで見ている
    let change = if let (true, true, Some(commit_sha), Some(reviewer_id)) = (
        snapshot.merge_ready(),
        pr_is_open,
        snapshot.latest_head_sha.as_deref(),
        snapshot.latest_reviewer_id,
    ) {
        Some(ReviewChange::Approve {
            commit_sha,
            reviewer_id,
        })
    } else if let (true, true, Some(true), Some(commit_sha)) = (
        pr_is_open,
        snapshot.blocking > 0,
        snapshot.head_is_fresh(),
        snapshot.latest_head_sha.as_deref(),
    ) {
        // 未解決の指摘がある間は変更要求を出し、承認があれば取り消す。head が違うときは
        // 何もしない（push 後の古い承認は branch protection に任せる）。
        // 再レビュー待ちだけのときも出さない（本文は未解決の指摘を理由にしている）
        Some(ReviewChange::RequestChanges { commit_sha })
    } else {
        None
    };
    if let Some(change) = change {
        change_reviews_in_section(
            job,
            state,
            &forge,
            integration,
            repo,
            &snapshot,
            pr_author_id,
            change,
            limits,
        )
        .await?;
    }
    Ok(())
}

/// 本人の名義で出す、Bot の review の状態の変更。
#[derive(Debug, Clone, Copy)]
enum ReviewChange<'a> {
    /// マージ可になった PR を、最新のラウンドの人の名義で承認し、取り消されていた他の人の承認も戻す
    Approve {
        commit_sha: &'a str,
        reviewer_id: Uuid,
    },
    /// 未解決の指摘がある PR に、変更要求を出し、承認を取り消す
    RequestChanges { commit_sha: &'a str },
}

/// 区間の前に引いた、レビュワー一人分のトークンの結果。
enum PrefetchedToken {
    Ready(ReviewerToken),
    /// そのホストと連携していない
    NotLinked,
    /// 引けなかったが、再試行しても変わらない失敗。承認も変更要求も出さない
    Skipped,
}

/// 区間の前に引いたレビュワー本人のトークン。
///
/// トークンの更新は pool の接続を引いて forge を叩くので、ロックを握った区間の内では呼ばない
/// （区間の内の DB は握った transaction だけを使う）。区間の内で読み直した人がここに無ければ、
/// 区間の前後で人が増えたということで、区間を Err で終えて再試行に任せる（黙って飛ばさない）。
struct ReviewerTokens(std::collections::HashMap<Uuid, PrefetchedToken>);

impl ReviewerTokens {
    /// `ids` の人のトークンを引く。残りの期限が `min_lifetime` に足りないトークンは、使う前に更新させる
    /// （区間の間に切れて、途中の人から 401 になるのを避ける）。更新に失敗した時は、一時的な失敗なら Err
    /// （ジョブの再試行）、そうでなければその人は承認しない。
    async fn load(
        job: &ReviewSummaryJob,
        state: &JobState,
        forge: &Forge<'_>,
        ids: &[Uuid],
        min_lifetime: Duration,
    ) -> Result<Self, BoxDynError> {
        let host = forge.host_name();
        let mut tokens = std::collections::HashMap::new();
        for &reviewer_id in ids {
            if tokens.contains_key(&reviewer_id) {
                continue;
            }
            let entry = match forge.reviewer_token(state, reviewer_id, min_lifetime).await {
                Ok(Some(token)) => PrefetchedToken::Ready(token),
                Ok(None) => {
                    tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "reviewer has not linked the host; skipping");
                    PrefetchedToken::NotLinked
                }
                Err(e) if must_retry(forge, &e) => {
                    tracing::error!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "load reviewer's token failed temporarily");
                    return Err(e.into());
                }
                Err(e) => {
                    tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "load reviewer's token failed");
                    PrefetchedToken::Skipped
                }
            };
            tokens.insert(reviewer_id, entry);
        }
        Ok(Self(tokens))
    }

    /// 使えるトークン。連携が無い人と、引けなかった人は `Ok(None)`。
    /// 区間の前に引いていない人は Err（区間を終えて再試行に任せる）。
    fn get(&self, reviewer_id: Uuid) -> Result<Option<&ReviewerToken>, BoxDynError> {
        match self.0.get(&reviewer_id) {
            Some(PrefetchedToken::Ready(token)) => Ok(Some(token)),
            Some(PrefetchedToken::NotLinked | PrefetchedToken::Skipped) => Ok(None),
            None => Err("the reviewer set changed while taking the lock; retrying".into()),
        }
    }
}

/// GitHub と Forgejo の Bot の review の状態（承認・変更要求・その取り消し）を変える区間。
/// 同じ PR を連携する全てのプロジェクトのジョブで、PR ごとのロック
/// （[`service::reviews::lock_review_state`]）を同じ鍵・同じ順で取って直列にする。
///
/// 順は、要約の更新のロック（Redis）→ 要約の transaction を閉じる → このロック。ロックを取った後に
/// 他のプロジェクトの状態と自分の状態を読み直して決め、forge の読み → 撃つ → 確かめの全てを区間の内で行う。
/// 区間全体は `limits.section_timeout` で包み、越えたら rollback でロックを外して Err（ジョブの再試行）に
/// する。承認は本人の最新の状態を見て済んでいれば何もしないので、途中で切れて再試行しても続きから進む。
///
/// 区間の内の DB の読みは全て、ロックを持つ transaction で行う。トークンは区間の前に引く（[`ReviewerTokens`]）。
#[allow(clippy::too_many_arguments)]
async fn change_reviews_in_section(
    job: &ReviewSummaryJob,
    state: &JobState,
    forge: &Forge<'_>,
    integration: &Integration,
    repo: &service::reviews::RepoRef,
    snapshot: &service::reviews::SummarySnapshot,
    pr_author_id: Option<i64>,
    change: ReviewChange<'_>,
    limits: &service::reviews::ReviewStateLimits,
) -> Result<(), BoxDynError> {
    let commit_sha = match change {
        ReviewChange::Approve { commit_sha, .. } | ReviewChange::RequestChanges { commit_sha } => {
            commit_sha
        }
    };

    // 区間の前に、承認や変更要求を出しうる人のトークンを引く
    let action = match change {
        ReviewChange::Approve { .. } => service::reviews::AutoReviewAction::Approve,
        ReviewChange::RequestChanges { .. } => service::reviews::AutoReviewAction::RequestChanges,
    };
    let mut ids = match service::reviews::reviewer_ids_at_head(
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
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "load reviewers failed; skipping review state change");
            return Ok(());
        }
    };
    if let ReviewChange::Approve { reviewer_id, .. } = change {
        ids.push(reviewer_id);
    }
    // 本人が自動の承認・変更要求を OFF にした人は、トークンを引く前に外す
    // （OFF の人の期限切れトークンの更新失敗で、他の人を止めない）。
    // 設定を読めない時は許可扱いにしない（Err でジョブの再試行に任せる）
    let enabled = service::reviews::enabled_reviewers(&state.db, &ids, action).await?;
    ids.retain(|id| enabled.contains(id));
    if ids.is_empty() {
        tracing::info!(project_id = %job.project_id, pr = job.pr_number, "no reviewer enabled the automatic review action; skipping");
        return Ok(());
    }
    let tokens = ReviewerTokens::load(
        job,
        state,
        forge,
        &ids,
        limits.section_timeout + TOKEN_SPARE,
    )
    .await?;

    let key = service::reviews::pull_request_key(integration, job.pr_number);
    let txn = service::reviews::lock_review_state(&state.db, &key, limits.lock_timeout).await?;
    let section = async {
        match change {
            ReviewChange::Approve {
                commit_sha,
                reviewer_id,
            } => {
                // 同じリポジトリを連携した別のプロジェクトが、同じ head に未解決の High / Medium を持つ間は
                // 承認しない（承認し直しも同じ）。承認は本人の名義で、そのプロジェクトが出した変更要求を
                // 上書きしてしまう。ロックを取った後に読み直す。確かめられない時は承認せず、
                // ジョブの再試行に任せる
                if service::reviews::other_project_blocks_at_head(
                    &txn,
                    job.project_id,
                    &key,
                    commit_sha,
                )
                .await?
                {
                    tracing::info!(project_id = %job.project_id, pr = job.pr_number, "another project still has unresolved findings at this head; not approving");
                    return Ok(());
                }
                // 前に取り消した他のレビュワーの承認も戻す。残すと、その人の変更要求が
                // 保護ブランチでマージを止め続ける。取り消されていない人は承認しない
                let mut candidates = service::reviews::reviewer_ids_at_head(
                    &txn,
                    job.project_id,
                    repo,
                    job.pr_number,
                    commit_sha,
                )
                .await?;
                if !candidates.contains(&reviewer_id) {
                    candidates.push(reviewer_id);
                }
                // ロックを取った後に設定を読み直す。ここで初めて対象になった人は
                // トークンを引いていないので、ReviewerTokens::get が Err で再試行に回す
                let enabled = service::reviews::enabled_reviewers(
                    &txn,
                    &candidates,
                    service::reviews::AutoReviewAction::Approve,
                )
                .await?;
                if enabled.contains(&reviewer_id) {
                    approve_as_reviewer(
                        job,
                        state,
                        forge,
                        &ApproveRequest {
                            commit_sha,
                            reviewer_id,
                            only_after_revoke: false,
                            pr_author_id,
                        },
                        &tokens,
                    )
                    .await?;
                }
                for other in candidates
                    .into_iter()
                    .filter(|id| *id != reviewer_id && enabled.contains(id))
                {
                    approve_as_reviewer(
                        job,
                        state,
                        forge,
                        &ApproveRequest {
                            commit_sha,
                            reviewer_id: other,
                            only_after_revoke: true,
                            pr_author_id,
                        },
                        &tokens,
                    )
                    .await?;
                }
                Ok(())
            }
            ReviewChange::RequestChanges { commit_sha } => {
                // 付与の側も、ロックを取った後に自分の未解決を読み直す（片付いた後に付けない）
                if !service::reviews::project_blocks_at_head(
                    &txn,
                    job.project_id,
                    repo,
                    job.pr_number,
                    commit_sha,
                )
                .await?
                {
                    tracing::info!(project_id = %job.project_id, pr = job.pr_number, "the findings were resolved before the lock was taken; not requesting changes");
                    return Ok(());
                }
                request_changes_as_reviewers(
                    job,
                    state,
                    forge,
                    &txn,
                    repo,
                    snapshot,
                    commit_sha,
                    pr_author_id,
                    &tokens,
                )
                .await
            }
        }
    };
    match tokio::time::timeout(limits.section_timeout, section).await {
        // forge の状態を変え、確かめの読み直しまで済ませてから外す
        Ok(Ok(())) => {
            txn.commit().await?;
            Ok(())
        }
        Ok(Err(e)) => {
            let _ = txn.rollback().await;
            Err(e)
        }
        Err(_) => {
            let _ = txn.rollback().await;
            tracing::warn!(project_id = %job.project_id, pr = job.pr_number, "changing the review state took too long; releasing the lock and retrying");
            Err("review state section timed out".into())
        }
    }
}

/// トークンの残りの期限に、区間の上限へ足す余裕。
const TOKEN_SPARE: Duration = Duration::from_secs(60);

/// GitLab の Bot の review の状態を変える区間。同じ MR を連携する全てのプロジェクトのジョブで、付与と
/// 解除を MR ごとのロック（[`service::reviews::lock_review_state`]）で直列にする。ロックを取った後に
/// 読み直して決め直し、forge の読み → 撃つ → 確かめの読み直しの全てを区間の内で行う。区間全体は
/// `limits.section_timeout` で包み、越えたら rollback でロックを外して Err（ジョブの再試行）にする。
/// 区間の内の DB の読みは全て、ロックを持つ transaction で行う。
#[allow(clippy::too_many_arguments)]
async fn change_bot_review_in_section(
    job: &ReviewSummaryJob,
    state: &JobState,
    integration: &GitlabIntegration,
    bot: &service::gitlab::client::GitlabClient,
    bot_user_id: i64,
    repo: &service::reviews::RepoRef,
    head_sha: &str,
    decision: service::gitlab::review_summary::BotReview,
    limits: &service::reviews::ReviewStateLimits,
) -> Result<(), BoxDynError> {
    use service::gitlab::review_summary::BotReview;
    let key = service::reviews::ForgePullRequestKey {
        host: service::forge::integration::GITLAB_HOST,
        host_url: &integration.host_url,
        repo_id: Some(integration.repo_id),
        owner: &integration.repo_owner,
        name: &integration.repo_name,
        number: job.pr_number,
    };
    let txn = service::reviews::lock_review_state(&state.db, &key, limits.lock_timeout).await?;
    let section = async {
        let mut decision = decision;
        // Bot は GitLab のインスタンスで一人で、変更の要求は MR にただ一つ。同じ MR を連携している
        // 他のプロジェクトが同じ head に未解決の指摘を持つ間は、そちらが付けたものを外さない。
        // ロックを取った後に読み直す（読んでから外すまでの間に、他方が付けることが無いように）。
        // 読めない時は外さずジョブの再試行に任せる（外した後は付け直せないため）
        if decision == BotReview::ClearRequest
            && service::reviews::other_project_blocks_at_head(&txn, job.project_id, &key, head_sha)
                .await?
        {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, "another project still has unresolved findings at this head; leaving the bot's change request");
            decision = BotReview::Leave;
        }
        // 付与の側も、ロックを取った後に自分の未解決を読み直す（片付いた後に付けない）
        if decision == BotReview::RequestChanges
            && !service::reviews::project_blocks_at_head(
                &txn,
                job.project_id,
                repo,
                job.pr_number,
                head_sha,
            )
            .await?
        {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, "the findings were resolved before the lock was taken; not requesting changes");
            decision = BotReview::Leave;
        }
        apply_bot_review(
            job,
            state,
            bot,
            &service::gitlab::review_summary::ReviewTarget {
                repo_id: integration.repo_id,
                number: job.pr_number,
                bot_user_id,
            },
            head_sha,
            decision,
        )
        .await
    };
    match tokio::time::timeout(limits.section_timeout, section).await {
        // forge の状態を変え、確かめの読み直しまで済ませてから外す
        Ok(Ok(())) => {
            txn.commit().await?;
            Ok(())
        }
        Ok(Err(e)) => {
            let _ = txn.rollback().await;
            Err(e)
        }
        Err(_) => {
            let _ = txn.rollback().await;
            tracing::warn!(project_id = %job.project_id, pr = job.pr_number, "changing the bot's review state took too long; releasing the lock and retrying");
            Err("gitlab review state section timed out".into())
        }
    }
}

/// GitLab の Bot の review の状態を、要約の結果に合わせる。失敗はベストエフォートで、
/// 撃ち直せば直りうる失敗（`429`・`5xx`・通信）だけジョブの再試行に任せる。
/// 要約の note は先に更新済みで、再実行しても同じ note の編集になる。
///
/// 撃って GitLab が状態を変えなかった MR の head は覚え、同じ head では二度と撃たない
/// （[`service::gitlab::review_summary::apply_bot_review`]）。落ちた事は覚えた時の 1 度だけ warn に残す。
async fn apply_bot_review(
    job: &ReviewSummaryJob,
    state: &JobState,
    bot: &service::gitlab::client::GitlabClient,
    target: &service::gitlab::review_summary::ReviewTarget,
    head_sha: &str,
    decision: service::gitlab::review_summary::BotReview,
) -> Result<(), BoxDynError> {
    use service::gitlab::review_summary::{
        self as gitlab_review, BotReviewResult, ReviewAttempt, ReviewStateOutcome,
    };
    let repo_key = job.repo_key();
    let attempt = ReviewAttempt {
        project_id: job.project_id,
        repo: &repo_key,
        pr_number: job.pr_number,
        head_sha,
    };
    let result =
        gitlab_review::apply_bot_review(bot, &state.redis_client, &attempt, target, decision).await;
    match result {
        Ok(BotReviewResult::NoAction | BotReviewResult::GaveUpEarlier) => {}
        Ok(BotReviewResult::MemoryUnavailable) => {
            tracing::warn!(project_id = %job.project_id, pr = job.pr_number, ?decision, "could not read what was tried before; leaving the bot's review state alone");
        }
        Ok(BotReviewResult::Done(ReviewStateOutcome::Requested)) => {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, "gitlab change request set by the bot");
        }
        Ok(BotReviewResult::Done(ReviewStateOutcome::Cleared)) => {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, "gitlab change request cleared by the bot");
        }
        Ok(BotReviewResult::Done(ReviewStateOutcome::NotRecorded)) => {
            tracing::warn!(project_id = %job.project_id, pr = job.pr_number, ?decision, head_sha, "gitlab did not change the bot's review state (old version, reviewer slot taken, or no permission to request changes); not trying again for this head");
        }
        Ok(BotReviewResult::Done(ReviewStateOutcome::Unreadable)) => {
            tracing::warn!(project_id = %job.project_id, pr = job.pr_number, ?decision, "too many reviewers to find the bot's review state; leaving it alone");
        }
        Ok(BotReviewResult::Done(ReviewStateOutcome::HumanReviewer)) => {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, "a human reviewer is assigned; leaving the review state to them");
        }
        Ok(BotReviewResult::Done(
            ReviewStateOutcome::AlreadyRequested | ReviewStateOutcome::NothingToClear,
        )) => {}
        Err(e) if service::gitlab::review_summary::is_transient(&e) => {
            tracing::error!(error = %e, project_id = %job.project_id, pr = job.pr_number, "gitlab review state change failed temporarily");
            return Err(e.into());
        }
        Err(e) => {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "gitlab review state change failed");
        }
    }
    Ok(())
}

/// task が変更を求めたまま（最後の決定が目印付きの `REQUEST_CHANGES`）で、
/// `commit_sha` にラウンドを出していない人のホスト上の login を返す。
///
/// その人の変更要求は、本人が承認で上書きするまで保護ブランチでマージを止める。
/// 新しい head を見ていない人を代わりに承認はしないので、再レビューを待つ。
/// 今の head にラウンドを出した人は、マージ可になれば承認し直す（`approve_as_reviewer`）。
///
/// レビュー一覧の取得失敗や打ち切りはベストエフォートで、待ちなしとして扱い warn に残す。
async fn awaiting_rereview(
    job: &ReviewSummaryJob,
    state: &JobState,
    forge: &Forge<'_>,
    repo: &service::reviews::RepoRef,
    commit_sha: &str,
) -> Result<Vec<String>, BoxDynError> {
    let marker = service::github::pr_comments::revoke_marker(job.project_id);
    let revoked = match forge.revoked_reviewers(state, job.pr_number, &marker).await {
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
    let reviewed_here = forge.linked_user_ids(state, &reviewers).await?;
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
    /// PR 作者のホスト上のユーザー ID。取れなければ `None`
    pr_author_id: Option<i64>,
}

/// 本人が PR の作者か。ホストは自分の PR への承認・変更要求を 422 で拒み、
/// 何も残らないので、同じ試みを遷移のたびに繰り返さないよう投稿の前に飛ばす。
/// 作者が分からないときは `false`（従来どおり試みる）。
fn is_pr_author(pr_author_id: Option<i64>, reviewer_host_id: i64) -> bool {
    pr_author_id == Some(reviewer_host_id)
}

/// レビュワー本人の名義で、PR を `commit_sha` に対して承認する。
/// `only_after_revoke` は、task が取り消した承認の承認し直し専用。
///
/// 本人の承認なので、ホストの規則（PR 作者は自分の PR を承認できない・write 権限が要る・
/// Code Owners）がそのまま効く。bot 名義では task のゲートの写しになり、空のラウンド
/// 1 本でホスト側の承認条件まで満たせてしまう（仕様 §2）ので、連携が無いときも
/// bot では代わりに承認しない。
///
/// 失敗はふつうジョブを失敗にしない。コメントは更新済みで、再試行は同じ失敗を繰り返す
/// だけ。取りこぼしは次の遷移・ラウンドで拾い直す。例外は [`must_retry`]。
async fn approve_as_reviewer(
    job: &ReviewSummaryJob,
    state: &JobState,
    forge: &Forge<'_>,
    request: &ApproveRequest<'_>,
    tokens: &ReviewerTokens,
) -> Result<(), BoxDynError> {
    let ApproveRequest {
        commit_sha,
        reviewer_id,
        only_after_revoke,
        pr_author_id,
    } = *request;
    let host = forge.host_name();
    let Some(token) = tokens.get(reviewer_id)? else {
        tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "no usable token for the reviewer; skipping approval");
        return Ok(());
    };

    if is_pr_author(pr_author_id, token.user_id) {
        tracing::debug!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "reviewer is the pull request author; skipping approval");
        return Ok(());
    }

    match forge
        .approve(
            state,
            &token.access_token,
            &ApproveTarget {
                owner: forge.owner(),
                repo: forge.name(),
                number: job.pr_number,
                commit_sha,
                approver_id: token.user_id,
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
        // PR 作者がレビュワーだとホストが拒む。仕組みどおりの結果なので warn にしない
        Ok(ApproveOutcome::Unprocessable(body)) => {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, body, "host declined the approval");
        }
        Err(e) if must_retry(forge, &e) => {
            tracing::error!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "approval was not recorded as an approval");
            return Err(e.into());
        }
        // 401 は連携が取り消された、403 はリポジトリへの権限が無いか App の権限が足りない
        Err(e) => {
            tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "approve pull request failed");
        }
    }
    Ok(())
}

/// マージ可でなくなった PR で、今の head に対するラウンドを出した全レビュワーについて、
/// 承認の取り消しと、自分のラウンドに未解決の High / Medium がある人の変更要求を出す。
///
/// 承認したのが前のラウンドの人の場合があるので、最新ラウンドの作成者だけにしない。
/// 判定は [`service::github::pr_comments::request_changes`]。失敗はベストエフォート
/// （例外は [`must_retry`]）。
#[allow(clippy::too_many_arguments)]
async fn request_changes_as_reviewers<C: ConnectionTrait>(
    job: &ReviewSummaryJob,
    state: &JobState,
    forge: &Forge<'_>,
    db: &C,
    repo: &service::reviews::RepoRef,
    snapshot: &service::reviews::SummarySnapshot,
    commit_sha: &str,
    pr_author_id: Option<i64>,
    tokens: &ReviewerTokens,
) -> Result<(), BoxDynError> {
    let reviewers = match service::reviews::reviewer_ids_at_head(
        db,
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
            return Ok(());
        }
    };
    // ロックを取った後に設定を読み直す。OFF の人はトークンを引く前に飛ばし、
    // ここで初めて対象になった人は ReviewerTokens::get が Err で再試行に回す
    let enabled = service::reviews::enabled_reviewers(
        db,
        &reviewers,
        service::reviews::AutoReviewAction::RequestChanges,
    )
    .await?;
    let blocking_owners: std::collections::HashSet<Uuid> =
        match service::reviews::reviewer_ids_with_blocking_findings(
            db,
            job.project_id,
            repo,
            job.pr_number,
        )
        .await
        {
            Ok(ids) => ids.into_iter().collect(),
            Err(e) => {
                tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, "load reviewers with blocking findings failed; skipping change requests");
                return Ok(());
            }
        };
    let marker = service::github::pr_comments::revoke_marker(job.project_id);
    let host = forge.host_name();

    for reviewer_id in reviewers {
        if !enabled.contains(&reviewer_id) {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "reviewer disabled automatic change requests; skipping");
            continue;
        }
        let Some(token) = tokens.get(reviewer_id)? else {
            tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "no usable token for the reviewer; skipping change request");
            continue;
        };

        if is_pr_author(pr_author_id, token.user_id) {
            tracing::debug!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, "reviewer is the pull request author; skipping change request");
            continue;
        }

        match forge
            .request_changes(
                state,
                &token.access_token,
                &RequestChangesTarget {
                    owner: forge.owner(),
                    repo: forge.name(),
                    number: job.pr_number,
                    commit_sha,
                    reviewer_id: token.user_id,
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
                tracing::info!(project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, body, "host declined the change request");
            }
            Err(e) if must_retry(forge, &e) => {
                tracing::error!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "change request was not recorded as a change request");
                return Err(e.into());
            }
            Err(e) => {
                tracing::warn!(error = %e, project_id = %job.project_id, pr = job.pr_number, %reviewer_id, host, "request changes failed");
            }
        }
    }
    Ok(())
}

/// PR の作者へ、その人が知らないまま増えていたラウンドを知らせる。
///
/// 初回の起票時点では作者が分からないので、この要約ジョブがホストから取得して補う。
///
/// 冪等: 宛先は印（`author_notified_at`）が無いラウンドだけで、印が付くのは
/// ラウンドごとに 1 回きり。起票時に通知済みの場合も通知側で重複を除く。
async fn notify_pr_author<C: ConnectionTrait>(
    db: &C,
    host: &str,
    host_url: &str,
    login: Option<&str>,
    rounds: Vec<entity::reviews::Model>,
) -> Result<(), BoxDynError> {
    let Some(login) = login else {
        return Ok(());
    };
    let Some(author_id) =
        service::forge::identity::user_id_for_login(db, host, host_url, login).await?
    else {
        return Ok(());
    };
    for round in rounds {
        // 自分で出したラウンドは自分に知らせない
        if round.reviewer_id == author_id || round.carried_by == Some(author_id) {
            continue;
        }
        let findings = service::reviews::round_findings(db, round.id).await?;
        service::events::pull_request::dispatch(
            db,
            service::events::pull_request::PullRequestEvent::ReviewAuthorResolved {
                review: &round,
                findings: &findings,
                author_id,
            },
        )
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
