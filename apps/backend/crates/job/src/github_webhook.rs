//! GitHub Webhook イベント処理ジョブ。

use std::sync::Arc;
use std::time::Duration;

use apalis::prelude::{BoxDynError, Data, TaskSink};
use apalis_postgres::{Config, PgPool, PostgresStorage};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::settings::Settings;
use sea_orm::TransactionTrait;
use service::forge::events::{ForgeEvent, ForgeRepo, PrAction};
use service::forge::integration::{
    self, FORGEJO_HOST, ForgejoIntegration, GITLAB_HOST, GitlabIntegration,
};
use service::forge::pull_requests::{HostUnavailable, PullRequestSnapshot};

use service::gitlab::commits::PushCommits;

use crate::JobState;

pub const QUEUE_NAME: &str = "github_webhook";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubWebhookJob {
    pub integration_id: Uuid,
    pub project_id: Uuid,
    pub event: String,
    pub delivery_id: Option<String>,
    /// 正規化していないイベントのペイロード。`forge_event` があるときは持たない（Null）
    pub payload: serde_json::Value,
    /// 受信口で正規化したイベント。これを足す前に積まれたジョブには無い
    #[serde(default)]
    pub forge_event: Option<ForgeEvent>,
    /// 切り詰められた push の取り直しの続き（次に読むページ）。
    /// ホストからの配信では常に `None`（このジョブが自分で積む）
    #[serde(default)]
    pub backfill_page: Option<u32>,
    /// ホストが一時的に答えなかったために、遅らせて積み直した回数。
    /// ホストからの配信では常に 0（このジョブが自分で積む）
    #[serde(default)]
    pub host_retry: u8,
    /// コミット一覧の一時の失敗から積み直した PR の続きか。PR 行は最初のジョブで確定しているので、
    /// 共通処理（PR の取り直しを含む）を飛ばしてコミットの同期から再開する。これを足す前に積まれた
    /// 続きには無く、PR の処理からやり直す
    #[serde(default)]
    pub resume_commit_sync: bool,
}

/// ホストが答えないときに積み直すまでの待ち。合計は 63 分で、GitHub の一次レート制限の
/// 窓（1 時間）より長い。使い切ったら、作者の権限は聞けないものとして確定し、PR の取り直しと
/// コミット一覧はジョブを失敗にする。
const HOST_RETRY_DELAYS: [Duration; 6] = [
    Duration::from_secs(60),
    Duration::from_secs(2 * 60),
    Duration::from_secs(4 * 60),
    Duration::from_secs(8 * 60),
    Duration::from_secs(16 * 60),
    Duration::from_secs(32 * 60),
];

/// `retry` 回積み直したジョブが、次に積み直すまでの待ち。使い切っていれば `None`。
/// ホストが示した時間（`hinted`）の方が長ければ、それに従う（上限 1 時間）。
fn host_retry_delay(retry: u8, hinted: Option<Duration>) -> Option<Duration> {
    let delay = *HOST_RETRY_DELAYS.get(usize::from(retry))?;
    let max = Duration::from_secs(service::github::snippets::MAX_PAUSE_SECS);
    Some(delay.max(hinted.unwrap_or_default()).min(max))
}

pub type GithubWebhookStorage = crate::JobStorage<GithubWebhookJob>;

pub fn build_storage(pool: &PgPool, _settings: &Settings) -> PostgresStorage<GithubWebhookJob> {
    PostgresStorage::new(pool).with_config(Config::default().queue(QUEUE_NAME))
}

/// ワーカーが使う backend。INSERT の通知（LISTEN）と、取りこぼしを拾う定期の poll を併用する。
/// ワーカーの世代ごとに作り直す（通知の接続は世代ごとに張る）。
pub fn worker_backend(
    storage: &PostgresStorage<GithubWebhookJob>,
) -> crate::WorkerBackend<GithubWebhookJob> {
    crate::worker_backend(storage, Duration::from_secs(2))
}

pub async fn setup(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<GithubWebhookStorage>, anyhow::Error> {
    PostgresStorage::setup(pool).await?;
    Ok(Arc::new(crate::JobStorage(build_storage(pool, settings))))
}

pub async fn enqueue(
    storage: &GithubWebhookStorage,
    job: GithubWebhookJob,
) -> Result<(), anyhow::Error> {
    let mut storage = storage.0.clone();
    storage
        .push_task(crate::new_task(job))
        .await
        .map_err(|e| anyhow::anyhow!("push github webhook job: {e}"))?;
    Ok(())
}

/// 受信記録とジョブ投入を 1 トランザクションで確定する
/// （docs/dev/features/tasks/github-tasks/webhook.md の「冪等性」）。
///
/// 同じ配信の受信記録がすでにあれば何も積まず `false` を返す（ホストの再送）。
/// ジョブ投入に失敗したら受信記録ごとロールバックするので、再送は初回として処理される。
/// 呼ぶのは署名検証を通した後に限る（先に記録すると配信 ID を先取りされる）。
pub async fn enqueue_delivery(
    pool: &crate::JobPool,
    host: &str,
    host_url: &str,
    delivery_id: &str,
    jobs: Vec<GithubWebhookJob>,
) -> Result<bool, anyhow::Error> {
    enqueue_keyed(
        pool,
        host,
        host_url,
        Some(delivery_id),
        jobs,
        Duration::ZERO,
    )
    .await
}

/// [`enqueue_delivery`] の中身。`key` が無ければ台帳を使わずに積む。
/// `delay` が 0 でなければ、実行をその分だけ後ろへずらす。
async fn enqueue_keyed(
    pool: &crate::JobPool,
    host: &str,
    host_url: &str,
    key: Option<&str>,
    jobs: Vec<GithubWebhookJob>,
    delay: Duration,
) -> Result<bool, anyhow::Error> {
    let mut tx = pool.0.begin().await?;
    if let Some(key) = key {
        let recorded = sqlx::query(
            "INSERT INTO forge_webhook_deliveries (id, host, host_url, delivery_id, created_at)
             VALUES (gen_random_uuid(), $1, $2, $3, now())
             ON CONFLICT (host, host_url, delivery_id) DO NOTHING",
        )
        .bind(host)
        .bind(host_url)
        .bind(key)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if !recorded {
            return Ok(false);
        }
    }

    let tasks = jobs
        .iter()
        .map(|job| {
            serde_json::to_vec(job).map(|job| {
                if delay.is_zero() {
                    crate::new_task(job)
                } else {
                    crate::new_task_after(job, delay)
                }
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !tasks.is_empty() {
        // storage.push はプールから別接続を取るので、同じトランザクションに入れるには直接流す
        apalis_postgres::queries::push_tasks(&mut *tx, QUEUE_NAME, tasks).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// 続きのページを読むジョブを組み立てる。
///
/// ペイロードのコミットは最初のジョブで処理済みで、続きの経路（`backfill_page` が `Some`）
/// では読まないので運ばない。続きが生まれるのはホストの上限で切り詰められた push
/// （2048 件）だけなので、そのまま複製すると数百 KB をページ数ぶん apalis.jobs
/// （Postgres に永続化される）へ書くことになる。取り直しに使う `before` / `after` /
/// `repo` は引き継ぐ。
fn backfill_continuation(job: &GithubWebhookJob, next_page: u32) -> GithubWebhookJob {
    let mut next = job.clone();
    next.backfill_page = Some(next_page);
    if let Some(ForgeEvent::Push { commits, .. }) = &mut next.forge_event {
        commits.clear();
    }
    next
}

/// 続きのジョブを一度だけ積むための鍵。
///
/// ページ N がページ N+1 を積んだあと、N の完了が記録される前にワーカーが落ちると N は
/// 再実行される。素朴に積み直すと続きのジョブがページごとに増えるので、受信記録と同じ
/// 台帳（`forge_webhook_deliveries`）へこの鍵を入れ、取れたときだけ積む。
/// ホストの配信 ID は UUID なので、`backfill:` 前置と `after` / ページで名前空間が分かれる。
fn backfill_schedule_key(job: &GithubWebhookJob, after: &str, page: u32) -> String {
    let delivery = job.delivery_id.as_deref().unwrap_or("-");
    format!(
        "backfill:{delivery}:{}:{}:{after}:{page}",
        job.integration_id, job.project_id
    )
}

/// `host_retry` 回目の積み直しを一度だけ積むための台帳の鍵。配信 ID の無いジョブは
/// 見分けられないので `None`。
fn host_retry_key(job: &GithubWebhookJob, host_retry: u8) -> Option<String> {
    let delivery = job.delivery_id.as_deref()?;
    Some(format!(
        "host-retry:{delivery}:{}:{}:{host_retry}",
        job.integration_id, job.project_id
    ))
}

/// このジョブの続きがもう積まれているか。
///
/// 続きを積んだ後、完了の記録の前にワーカーが落ちると、同じ試行がすぐにもう一度走る。
/// そのままホストに聞くと、続きを待たせている時刻より早く聞くことになる。
async fn already_deferred(
    state: &JobState,
    job: &GithubWebhookJob,
    repo: &ForgeRepo,
) -> Result<bool, anyhow::Error> {
    let Some(key) = host_retry_key(job, job.host_retry.saturating_add(1)) else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM forge_webhook_deliveries
         WHERE host = $1 AND host_url = $2 AND delivery_id = $3)",
    )
    .bind(&repo.host)
    .bind(&repo.host_url)
    .bind(key)
    .fetch_one(&state.pg_pool.0)
    .await?)
}

/// ホストが答えなかった PR のジョブを、回数を 1 つ進めて遅らせて積み直す。
///
/// 積んだ後、完了の記録の前にワーカーが落ちると同じ試行がもう一度走るので、続きは台帳の鍵で
/// 1 つに保つ。配信 ID の無いジョブは見分けられないので、鍵を使わずに積む。
async fn defer_pull_request(
    state: &JobState,
    job: &GithubWebhookJob,
    repo: &ForgeRepo,
    delay: Duration,
    resume_commit_sync: bool,
) -> Result<(), anyhow::Error> {
    let mut next = job.clone();
    next.host_retry += 1;
    next.resume_commit_sync = resume_commit_sync;
    let host_retry = next.host_retry;
    let key = host_retry_key(job, host_retry);
    let scheduled = enqueue_keyed(
        &state.pg_pool,
        &repo.host,
        &repo.host_url,
        key.as_deref(),
        vec![next],
        // 実行時刻は秒に切り捨てて入るので、ホストが示した時刻より早くならないよう 1 秒足す
        delay + Duration::from_secs(1),
    )
    .await?;
    tracing::info!(
        integration_id = %job.integration_id,
        project_id = %job.project_id,
        delivery_id = ?job.delivery_id,
        host_retry,
        delay_secs = delay.as_secs(),
        scheduled,
        "forge pull request job deferred: the host did not answer"
    );
    Ok(())
}

/// PR の処理の失敗のうち、ホストの一時の失敗を遅らせて積み直し、このジョブは済ませる。
/// 積み直しを使い切ったものと、DB・設定・直らない応答の失敗は、そのまま返してキューの再試行に任せる。
async fn defer_host_failure(
    state: &JobState,
    job: &GithubWebhookJob,
    repo: &ForgeRepo,
    number: i32,
    e: anyhow::Error,
    resume_commit_sync: bool,
) -> Result<(), BoxDynError> {
    let delay = e
        .downcast_ref::<HostUnavailable>()
        .and_then(|host| host_retry_delay(job.host_retry, host.retry_after));
    let Some(delay) = delay else {
        return Err(e.into());
    };
    tracing::warn!(
        error = %e,
        project_id = %job.project_id,
        number,
        "the host is temporarily unavailable"
    );
    defer_pull_request(state, job, repo, delay, resume_commit_sync).await?;
    Ok(())
}

/// GitLab の受け口が積んだ配信か（`event` の前置きで見分ける。GitHub の event 名とは混ざらない）。
fn is_gitlab_delivery(job: &GithubWebhookJob) -> bool {
    job.event.starts_with("gitlab:")
}

/// `issues` はタスクへ反映し、正規化済みの `push` はコミットを、`pull_request` は PR を、
/// `create` / `delete` はブランチをタスクへリンクする。それ以外は受信をログに残すのみ。
pub async fn process(job: GithubWebhookJob, state: Data<JobState>) -> Result<(), BoxDynError> {
    // 受け口が正規化を始める前に積まれた GitLab の配信は、本文を持たないので取り込めない。
    // 何もせず済ませる（GitHub の経路へ落とさない）
    if is_gitlab_delivery(&job) && job.forge_event.is_none() {
        tracing::info!(
            integration_id = %job.integration_id,
            project_id = %job.project_id,
            event = %job.event,
            delivery_id = ?job.delivery_id,
            "gitlab webhook queued without a normalized event; dropped"
        );
        return Ok(());
    }

    // Forgejo の接続は繋ぎ直すたびに行の id（世代）が変わる。受信時の世代の行が無ければ、
    // 解除・切り替えの前に積まれたジョブなので何も書かない
    let forgejo = match job.forge_event.as_ref().map(event_repo) {
        Some(repo) if repo.host == FORGEJO_HOST => {
            match integration::find_forgejo_by_id(&state.db, job.integration_id).await? {
                Some(row) if row.project_id == job.project_id => Some(row),
                _ => {
                    tracing::info!(
                        integration_id = %job.integration_id,
                        project_id = %job.project_id,
                        delivery_id = ?job.delivery_id,
                        "forgejo webhook job skipped: the integration was disconnected or replaced"
                    );
                    return Ok(());
                }
            }
        }
        _ => None,
    };
    let gitlab = match job.forge_event.as_ref().map(event_repo) {
        Some(repo) if repo.host == GITLAB_HOST => {
            match integration::find_gitlab_by_id(&state.db, job.integration_id).await? {
                Some(row) if row.project_id == job.project_id => Some(row),
                _ => {
                    tracing::info!(
                        integration_id = %job.integration_id,
                        project_id = %job.project_id,
                        delivery_id = ?job.delivery_id,
                        "gitlab webhook job skipped: the integration was disconnected or replaced"
                    );
                    return Ok(());
                }
            }
        }
        _ => None,
    };
    let generation = forgejo
        .as_ref()
        .map(|row| row.id)
        .or(gitlab.as_ref().map(|row| row.id));

    if let Some(ForgeEvent::PullRequest {
        repo,
        action,
        number,
        title,
        body,
        author_handle,
        state: pr_state,
        draft,
        merged_at,
        head_sha,
        head_branch,
        head_repo,
        html_url,
        updated_at,
    }) = &job.forge_event
    {
        if already_deferred(&state, &job, repo).await? {
            tracing::info!(
                integration_id = %job.integration_id,
                project_id = %job.project_id,
                delivery_id = ?job.delivery_id,
                host_retry = job.host_retry,
                "forge pull request job skipped: its retry is already scheduled"
            );
            return Ok(());
        }
        // GitHub の連携も、解除と別のリポジトリへの切り替えで行の id（世代）が変わる
        // shortcut: owner・name の照合は、切り替えで id を変えなかった旧版（TASK-875 より前）の行に向けた補助。旧版で積まれた GitHub の PR のジョブが無くなったら外す
        let generation = match generation {
            Some(id) => id,
            None => match integration::find_github_by_id(&state.db, job.integration_id).await? {
                Some(row)
                    if row.project_id == job.project_id
                        && row.repo_owner == repo.repo_owner
                        && row.repo_name == repo.repo_name =>
                {
                    row.id
                }
                _ => {
                    tracing::info!(
                        integration_id = %job.integration_id,
                        project_id = %job.project_id,
                        delivery_id = ?job.delivery_id,
                        "github webhook job skipped: the integration was disconnected or replaced"
                    );
                    return Ok(());
                }
            },
        };
        let last = host_retry_delay(job.host_retry, None).is_none();
        let event = PullRequestSnapshot {
            title: title.clone(),
            body: body.clone(),
            author_handle: author_handle.clone(),
            state: pr_state.clone(),
            draft: *draft,
            merged_at: *merged_at,
            head_sha: head_sha.clone(),
            head_branch: head_branch.clone(),
            head_repo: head_repo.clone(),
            html_url: html_url.clone(),
            updated_at: *updated_at,
        };
        // コミット一覧の失敗から積み直した続きは、世代を照合した後、共通処理を飛ばしてコミットの同期へ進む
        let applied = if job.resume_commit_sync {
            Ok(false)
        } else {
            service::forge::pull_requests::apply_pull_request(
            &state.db,
            job.project_id,
            repo,
            *number,
            event.clone(),
            matches!(action, PrAction::ReadyForReview | PrAction::Opened),
            Some(generation),
            || async {
                if let Some(row) = &forgejo {
                    let client = forgejo_client(&state, row)?;
                    return service::forgejo::commits::fetch_pull_request(&client, repo, *number)
                        .await;
                }
                if let Some(row) = &gitlab {
                    return fetch_merge_request(&state, row, repo, *number, head_repo.clone())
                        .await;
                }
                let github = state
                    .settings
                    .require_github_app()
                    .map_err(|e| anyhow::anyhow!("github app settings are required: {e}"))?;
                service::github::client::fetch_pull_request(
                    &state.db,
                    &state.http_client,
                    github,
                    job.project_id,
                    repo,
                    *number,
                )
                .await
            },
            |login| {
                let (state, job) = (&state, &job);
                let (forgejo, gitlab) = (forgejo.as_ref(), gitlab.as_ref());
                async move {
                    match author_can_write(state, job, forgejo, gitlab, repo, *number, &login).await {
                        Err(e) if last && e.is::<HostUnavailable>() => {
                            tracing::warn!(
                                error = %e,
                                project_id = %job.project_id,
                                repo_owner = %repo.repo_owner,
                                repo_name = %repo.repo_name,
                                number = *number,
                                login,
                                host_retry = job.host_retry,
                                "author permission is still unavailable after all retries; the pull request does not move tasks"
                            );
                            Ok(false)
                        }
                        answer => answer,
                    }
                }
            },
        )
        .await
        };
        let applied = match applied {
            Ok(applied) => applied,
            Err(e) => return defer_host_failure(&state, &job, repo, *number, e, false).await,
        };
        // 古いイベントで共通処理を飛ばしたときも、コミット集合は現在の一覧へ同期する
        if matches!(action, PrAction::Opened | PrAction::Synchronize) {
            let synced = match &gitlab {
                Some(row) => sync_merge_request_commits(&job, &state, row, repo, *number).await,
                None => {
                    sync_pull_request_commits(
                        &job,
                        &state,
                        generation,
                        forgejo.as_ref(),
                        repo,
                        *number,
                    )
                    .await
                }
            };
            // 読めた分と「一部のみ」の印は確定している。続きは PR 行を書き直さずに一覧を読み直す
            if let Err(e) = synced {
                return defer_host_failure(&state, &job, repo, *number, e, true).await;
            }
        }
        // 共通処理とは独立に、古いイベントでも未処理なら一度だけ行う（§5「マージ時副作用の独立処理」）
        let merge_effects = if matches!(action, PrAction::Closed { merged: true }) {
            service::forge::merge_effects::apply_merge_effects(
                &state.db,
                job.project_id,
                repo,
                *number,
                &event,
                Some(generation),
            )
            .await?
        } else {
            None
        };
        // 書き戻しの印は完了と同じトランザクションで立ててあるので、積めなくてもスイープが拾う
        crate::github_issue_sync::enqueue_pushes_best_effort(
            &state.github_issue_sync_storage,
            &state.settings,
            merge_effects.clone().unwrap_or_default(),
        )
        .await;
        tracing::info!(
            integration_id = %job.integration_id,
            project_id = %job.project_id,
            delivery_id = ?job.delivery_id,
            number,
            action = ?action,
            applied,
            merge_effects = merge_effects.is_some(),
            "forge pull request event processed"
        );
        return Ok(());
    }

    if let Some(ForgeEvent::Push {
        repo,
        ref_name,
        commits,
        before,
        after,
        commits_truncated,
        ..
    }) = &job.forge_event
    {
        // 続きのジョブはペイロードのコミットを積み直さない（最初のジョブで処理済み）。
        // ホストの上限で切り詰められていたら、取り直しの 1 ページ目へ進む。
        let page = match job.backfill_page {
            Some(page) => Some(page),
            None => {
                if !apply_push(&state, generation, job.project_id, repo, commits).await? {
                    return Ok(());
                }
                commits_truncated.then_some(1)
            }
        };

        // GitLab の比較はページに分かれないので、1 回で取り直す
        if let (Some(_), Some(row)) = (page, &gitlab) {
            let client = gitlab_client(&state, row)?;
            let branch = ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name);
            let fetched = service::gitlab::commits::fetch_push_commits(
                &client,
                row.repo_id,
                branch,
                before.as_deref(),
                after,
            )
            .await?;
            match fetched {
                PushCommits::Fetched { commits, missing } => {
                    if !apply_push(&state, generation, job.project_id, repo, &commits).await? {
                        return Ok(());
                    }
                    if missing > 0 {
                        tracing::warn!(
                            integration_id = %job.integration_id,
                            project_id = %job.project_id,
                            delivery_id = ?job.delivery_id,
                            missing,
                            "gitlab push backfill reached the limit; some commits were not linked"
                        );
                    }
                }
                PushCommits::Unavailable(reason) => tracing::warn!(
                    integration_id = %job.integration_id,
                    project_id = %job.project_id,
                    delivery_id = ?job.delivery_id,
                    reason,
                    "gitlab push backfill skipped; only the delivered commits are linked"
                ),
            }
            return Ok(());
        }

        if let (Some(page), Some(row)) = (page, &forgejo) {
            let client = forgejo_client(&state, row)?;
            let fetched = service::forgejo::commits::fetch_push_commits_page(
                &client,
                repo,
                before.as_deref(),
                after,
                page,
            )
            .await?;
            // force push で `before` が消えていると取り直せない。再試行しても直らないので、
            // ペイロードのコミットだけで終える
            let Some(fetched) = fetched else {
                tracing::warn!(
                    integration_id = %job.integration_id,
                    project_id = %job.project_id,
                    delivery_id = ?job.delivery_id,
                    "forgejo push backfill skipped: the compare base is gone"
                );
                return Ok(());
            };
            if !apply_push(&state, generation, job.project_id, repo, &fetched.commits).await? {
                return Ok(());
            }
            if fetched.host_limit_reached {
                tracing::warn!(
                    integration_id = %job.integration_id,
                    project_id = %job.project_id,
                    delivery_id = ?job.delivery_id,
                    fetched = fetched.commits.len(),
                    missing = fetched.missing,
                    "forgejo push backfill reached the host limit; some commits were not linked"
                );
            }
            if let Some(next_page) = fetched.next_page {
                enqueue_backfill(&state, &job, repo, after, next_page).await?;
            }
            tracing::info!(
                integration_id = %job.integration_id,
                project_id = %job.project_id,
                delivery_id = ?job.delivery_id,
                page,
                commits = fetched.commits.len(),
                next_page = ?fetched.next_page,
                "forge push backfill page processed"
            );
            return Ok(());
        }

        if let Some(page) = page {
            let github = state
                .settings
                .require_github_app()
                .map_err(|e| anyhow::anyhow!("github app settings are required: {e}"))?;
            // 取り直せなければ成功にせず再試行させる（成功にすると、この配信は受信済みの
            // ままなので、欠けたコミットは二度とタスクに結ばれない）。
            let fetched = service::github::commits::fetch_push_commits_page(
                &state.db,
                &state.http_client,
                github,
                job.project_id,
                service::github::commits::PushRange {
                    repo,
                    before: before.as_deref(),
                    after,
                    page,
                },
            )
            .await?;
            service::forge::commits::apply_push(&state.db, job.project_id, repo, &fetched.commits)
                .await?;

            if let Some(next_page) = fetched.next_page {
                enqueue_backfill(&state, &job, repo, after, next_page).await?;
            }
            tracing::info!(
                integration_id = %job.integration_id,
                project_id = %job.project_id,
                delivery_id = ?job.delivery_id,
                page,
                commits = fetched.commits.len(),
                next_page = ?fetched.next_page,
                "forge push backfill page processed"
            );
            return Ok(());
        }

        tracing::info!(
            integration_id = %job.integration_id,
            project_id = %job.project_id,
            delivery_id = ?job.delivery_id,
            commits = commits.len(),
            "forge push event processed"
        );
        return Ok(());
    }

    if let Some(ForgeEvent::BranchCreated {
        repo,
        branch,
        html_url,
    }) = &job.forge_event
    {
        let txn = state.db.begin().await?;
        if integration::hold_generation(&txn, generation).await? {
            service::forge::branches::apply_branch_created(
                &txn,
                job.project_id,
                repo,
                branch,
                html_url,
            )
            .await?;
        }
        txn.commit().await?;
        return Ok(());
    }
    if let Some(ForgeEvent::BranchDeleted { repo, branch }) = &job.forge_event {
        let txn = state.db.begin().await?;
        if integration::hold_generation(&txn, generation).await? {
            service::forge::branches::apply_branch_deleted(&txn, job.project_id, repo, branch)
                .await?;
        }
        txn.commit().await?;
        return Ok(());
    }

    // 正規化した Issue を作るのは Forgejo と GitLab の受信口だけ（世代の行は上で確かめてある）
    // 配信の本文は使わず、Bot で取り直す（`refresh_issue`）
    if let Some(ForgeEvent::Issue { number, .. }) = &job.forge_event {
        if let Some(row) = &gitlab {
            let Some(settings) = state.settings.gitlab.as_ref() else {
                tracing::warn!(project_id = %job.project_id, "gitlab is not configured; skipping issue event");
                return Ok(());
            };
            service::gitlab::sync::refresh_issue(&state.db, settings, row, *number).await?;
            tracing::info!(
                integration_id = %job.integration_id,
                project_id = %job.project_id,
                delivery_id = ?job.delivery_id,
                number,
                "gitlab issue event processed"
            );
            return Ok(());
        }
        let Some(row) = forgejo else {
            return Ok(());
        };
        let Some(settings) = state.settings.forgejo.as_ref() else {
            tracing::warn!(project_id = %job.project_id, "forgejo is not configured; skipping issues event");
            return Ok(());
        };
        service::forgejo::sync::refresh_issue(&state.db, settings, &row, *number).await?;
        tracing::info!(
            integration_id = %job.integration_id,
            project_id = %job.project_id,
            delivery_id = ?job.delivery_id,
            number,
            "forgejo issues event processed"
        );
        return Ok(());
    }

    if job.event == "issues" {
        let applied =
            service::github::sync::apply_issue_event(&state.db, job.project_id, &job.payload)
                .await?;
        tracing::info!(
            integration_id = %job.integration_id,
            project_id = %job.project_id,
            delivery_id = ?job.delivery_id,
            applied,
            "github issues event processed"
        );
        return Ok(());
    }

    tracing::info!(
        integration_id = %job.integration_id,
        project_id = %job.project_id,
        event = %job.event,
        delivery_id = ?job.delivery_id,
        "github webhook received (wave 0 ack)"
    );
    Ok(())
}

/// PR のコミット一覧（ホストの API）を全ページ読み、中間表を一致させる。
async fn sync_pull_request_commits(
    job: &GithubWebhookJob,
    state: &JobState,
    generation: Uuid,
    forgejo: Option<&ForgejoIntegration>,
    repo: &ForgeRepo,
    number: i32,
) -> Result<(), anyhow::Error> {
    if let Some(row) = forgejo {
        let client = forgejo_client(state, row)?;
        return service::forge::pull_request_commits::sync_pull_request_commits(
            &state.db,
            job.project_id,
            repo,
            number,
            Some(generation),
            |page| {
                service::forgejo::commits::fetch_pull_request_commits_page(
                    &client, repo, number, page,
                )
            },
        )
        .await;
    }
    let github = state
        .settings
        .require_github_app()
        .map_err(|e| anyhow::anyhow!("github app settings are required: {e}"))?;
    service::forge::pull_request_commits::sync_pull_request_commits(
        &state.db,
        job.project_id,
        repo,
        number,
        Some(generation),
        |page| {
            service::github::commits::fetch_pull_request_commits_page(
                &state.db,
                &state.http_client,
                github,
                job.project_id,
                repo,
                number,
                page,
            )
        },
    )
    .await
}

fn event_repo(event: &ForgeEvent) -> &ForgeRepo {
    match event {
        ForgeEvent::Push { repo, .. }
        | ForgeEvent::PullRequest { repo, .. }
        | ForgeEvent::BranchCreated { repo, .. }
        | ForgeEvent::BranchDeleted { repo, .. }
        | ForgeEvent::Issue { repo, .. } => repo,
    }
}

fn forgejo_client(
    state: &JobState,
    row: &ForgejoIntegration,
) -> Result<service::forgejo::client::ForgejoClient, anyhow::Error> {
    let settings = state
        .settings
        .require_forgejo()
        .map_err(|e| anyhow::anyhow!("forgejo settings are required: {e}"))?;
    service::forgejo::client::bot_client(settings, &row.host_url)
}

fn gitlab_client(
    state: &JobState,
    row: &GitlabIntegration,
) -> Result<service::gitlab::client::GitlabClient, anyhow::Error> {
    let settings = state
        .settings
        .require_gitlab()
        .map_err(|e| anyhow::anyhow!("gitlab settings are required: {e}"))?;
    service::gitlab::client::bot_client(settings, &row.host_url)
}

/// PR の作者がリポジトリへ write 以上かをホストに聞く。
async fn author_can_write(
    state: &JobState,
    job: &GithubWebhookJob,
    forgejo: Option<&ForgejoIntegration>,
    gitlab: Option<&GitlabIntegration>,
    repo: &ForgeRepo,
    number: i32,
    login: &str,
) -> Result<bool, anyhow::Error> {
    if let Some(row) = forgejo {
        let client = forgejo_client(state, row)?;
        return Ok(service::forgejo::repositories::author_can_write(&client, repo, login).await?);
    }
    if let Some(row) = gitlab {
        let settings = state
            .settings
            .require_gitlab()
            .map_err(|e| anyhow::anyhow!("gitlab settings are required: {e}"))?;
        return service::gitlab::projects::merge_request_author_can_write(
            settings,
            &row.host_url,
            row.repo_id,
            i64::from(number),
        )
        .await;
    }
    let github = state
        .settings
        .require_github_app()
        .map_err(|e| anyhow::anyhow!("github app settings are required: {e}"))?;
    service::github::client::author_can_write(
        &state.db,
        &state.http_client,
        github,
        job.project_id,
        repo,
        login,
    )
    .await
}

/// MR のコミット一覧を全ページ読み、中間表を一致させる。
async fn sync_merge_request_commits(
    job: &GithubWebhookJob,
    state: &JobState,
    row: &GitlabIntegration,
    repo: &ForgeRepo,
    number: i32,
) -> Result<(), anyhow::Error> {
    let client = gitlab_client(state, row)?;
    let client = &client;
    service::forge::pull_request_commits::sync_pull_request_commits(
        &state.db,
        job.project_id,
        repo,
        number,
        Some(row.id),
        |page| async move {
            service::gitlab::commits::fetch_merge_request_commits_page(
                client,
                row.repo_id,
                number,
                page,
            )
            .await
            .map_err(service::gitlab::commits::host_failure)
        },
    )
    .await
}

/// 更新時刻が同じ MR の配信は前後を決められないので、bot で今の MR を取り直す。
async fn fetch_merge_request(
    state: &JobState,
    row: &GitlabIntegration,
    repo: &ForgeRepo,
    number: i32,
    fork: Option<service::forge::pull_requests::HeadRepo>,
) -> Result<PullRequestSnapshot, anyhow::Error> {
    let client = gitlab_client(state, row)?;
    let merge_request = client
        .merge_request(
            &service::gitlab::client::ProjectRef::Id(row.repo_id),
            i64::from(number),
        )
        .await
        .map_err(service::gitlab::commits::host_failure)?;
    service::gitlab::webhook_events::snapshot(merge_request, repo, row.repo_id, fork)
        .ok_or_else(|| anyhow::anyhow!("gitlab merge request {number} has an unreadable shape"))
}

/// コミットをタスクへ結ぶ。世代を持つ（Forgejo と GitLab の）ジョブは、連携行を共有ロックした
/// トランザクションの中で書き、行がもう無ければ何も書かずに `false` を返す。
async fn apply_push(
    state: &JobState,
    generation: Option<Uuid>,
    project_id: Uuid,
    repo: &ForgeRepo,
    commits: &[service::forge::events::ForgeCommit],
) -> Result<bool, anyhow::Error> {
    if generation.is_none() {
        service::forge::commits::apply_push(&state.db, project_id, repo, commits).await?;
        return Ok(true);
    }
    let txn = state.db.begin().await?;
    if !integration::hold_generation(&txn, generation).await? {
        return Ok(false);
    }
    service::forge::commits::apply_push(&txn, project_id, repo, commits).await?;
    txn.commit().await?;
    Ok(true)
}

/// 1 ジョブ 1 ページに区切り、続きは新しいジョブへ引き継ぐ。1 回で全部読もうとすると、
/// 極端に大きな push では何度再試行しても同じ場所で失敗して進まない。
///
/// 投入は鍵の記録と 1 トランザクションで確定する。このジョブの再実行で同じページを
/// 積み直すと、続きのジョブがページごとに増えていく。
async fn enqueue_backfill(
    state: &JobState,
    job: &GithubWebhookJob,
    repo: &ForgeRepo,
    after: &str,
    next_page: u32,
) -> Result<(), anyhow::Error> {
    let scheduled = enqueue_delivery(
        &state.pg_pool,
        &repo.host,
        &repo.host_url,
        &backfill_schedule_key(job, after, next_page),
        vec![backfill_continuation(job, next_page)],
    )
    .await?;
    if !scheduled {
        tracing::info!(
            project_id = %job.project_id,
            next_page,
            "forge push backfill continuation already scheduled"
        );
    }
    Ok(())
}

pub fn worker_concurrency(settings: &Settings) -> usize {
    settings.github_webhook_worker_concurrency
}

#[cfg(test)]
mod tests {
    use service::forge::events::{ForgeCommit, ForgeRepo};

    use super::*;

    fn sorted_keys(value: &serde_json::Value) -> Vec<&str> {
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("JSON object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        keys
    }

    /// ジョブのペイロードは apalis.jobs に平文で永続化される。
    /// トークンや作者のメールアドレス等を含めてはならない。フィールド追加でこのテストが
    /// 落ちた場合は、機微情報でないことを確認したうえで期待キー集合を更新すること。
    #[test]
    fn payload_contains_no_sensitive_fields() {
        let job = GithubWebhookJob {
            integration_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            event: "push".into(),
            delivery_id: Some("delivery".into()),
            payload: serde_json::Value::Null,
            backfill_page: None,
            host_retry: 0,
            resume_commit_sync: false,
            forge_event: Some(ForgeEvent::Push {
                repo: ForgeRepo {
                    host: "github".into(),
                    host_url: "https://github.com".into(),
                    repo_owner: "acme".into(),
                    repo_name: "backend".into(),
                },
                ref_name: "refs/heads/main".into(),
                forced: false,
                before: Some("b17cd90".into()),
                after: "a3f92c1".into(),
                commits_truncated: false,
                commits: vec![ForgeCommit {
                    sha: "a3f92c1".into(),
                    message: "fix: TASK-1".into(),
                    author_handle: "yupix".into(),
                    author_name: "Yupix".into(),
                    committed_at: chrono::Utc::now(),
                    html_url: "https://github.com/acme/backend/commit/a3f92c1".into(),
                }],
            }),
        };
        let value = serde_json::to_value(&job).expect("serialize job");
        assert_eq!(
            sorted_keys(&value),
            vec![
                "backfill_page",
                "delivery_id",
                "event",
                "forge_event",
                "host_retry",
                "integration_id",
                "payload",
                "project_id",
                "resume_commit_sync"
            ]
        );
        let event = &value["forge_event"];
        assert_eq!(
            sorted_keys(event),
            vec![
                "after",
                "before",
                "commits",
                "commits_truncated",
                "forced",
                "kind",
                "ref_name",
                "repo"
            ]
        );
        assert_eq!(
            sorted_keys(&event["repo"]),
            vec!["host", "host_url", "repo_name", "repo_owner"]
        );
        assert_eq!(
            sorted_keys(&event["commits"][0]),
            vec![
                "author_handle",
                "author_name",
                "committed_at",
                "html_url",
                "message",
                "sha"
            ]
        );
    }

    /// PR のジョブも同じ。本文は公開情報なので運んでよいが、それ以外のホストの語彙は持たない
    #[test]
    fn pull_request_payload_contains_no_sensitive_fields() {
        let job = GithubWebhookJob {
            integration_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            event: "pull_request".into(),
            delivery_id: Some("delivery".into()),
            payload: serde_json::Value::Null,
            backfill_page: None,
            host_retry: 0,
            resume_commit_sync: false,
            forge_event: Some(ForgeEvent::PullRequest {
                repo: ForgeRepo {
                    host: "github".into(),
                    host_url: "https://github.com".into(),
                    repo_owner: "acme".into(),
                    repo_name: "backend".into(),
                },
                action: service::forge::events::PrAction::Closed { merged: true },
                number: 87,
                title: "feat: TASK-1".into(),
                body: "Closes TASK-1".into(),
                author_handle: "yupix".into(),
                state: "closed".into(),
                draft: Some(false),
                merged_at: Some(chrono::Utc::now()),
                head_sha: "a3f92c1".into(),
                head_branch: "feat/TASK-1".into(),
                head_repo: None,
                html_url: "https://github.com/acme/backend/pull/87".into(),
                updated_at: chrono::Utc::now(),
            }),
        };
        let value = serde_json::to_value(&job).expect("serialize job");
        let mut legacy = value.clone();
        legacy["forge_event"]
            .as_object_mut()
            .unwrap()
            .remove("draft");
        let legacy: GithubWebhookJob = serde_json::from_value(legacy).unwrap();
        assert!(matches!(
            legacy.forge_event,
            Some(ForgeEvent::PullRequest { draft: None, .. })
        ));

        assert_eq!(
            sorted_keys(&value["forge_event"]),
            vec![
                "action",
                "author_handle",
                "body",
                "draft",
                "head_branch",
                "head_repo",
                "head_sha",
                "html_url",
                "kind",
                "merged_at",
                "number",
                "repo",
                "state",
                "title",
                "updated_at"
            ]
        );
        assert_eq!(
            value["forge_event"]["action"],
            serde_json::json!({ "closed": { "merged": true } })
        );
    }

    /// ブランチのジョブはブランチ名と URL だけを運ぶ
    #[test]
    fn branch_payload_contains_no_sensitive_fields() {
        let job = GithubWebhookJob {
            integration_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            event: "create".into(),
            delivery_id: Some("delivery".into()),
            payload: serde_json::Value::Null,
            backfill_page: None,
            host_retry: 0,
            resume_commit_sync: false,
            forge_event: Some(ForgeEvent::BranchCreated {
                repo: ForgeRepo {
                    host: "github".into(),
                    host_url: "https://github.com".into(),
                    repo_owner: "acme".into(),
                    repo_name: "backend".into(),
                },
                branch: "feat/TASK-1".into(),
                html_url: "https://github.com/acme/backend/tree/feat/TASK-1".into(),
            }),
        };
        let value = serde_json::to_value(&job).expect("serialize job");
        assert_eq!(
            sorted_keys(&value["forge_event"]),
            vec!["branch", "html_url", "kind", "repo"]
        );
        assert_eq!(value["forge_event"]["kind"], "branch_created");
    }

    /// Issue の配信は番号だけを運ぶ（本文は途中の状態になりうるのでジョブが取り直す）
    #[test]
    fn issue_job_payload_carries_only_the_number() {
        let job = GithubWebhookJob {
            integration_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            event: "issues".into(),
            delivery_id: Some("delivery".into()),
            payload: serde_json::Value::Null,
            backfill_page: None,
            host_retry: 0,
            resume_commit_sync: false,
            forge_event: Some(ForgeEvent::Issue {
                repo: ForgeRepo {
                    host: "forgejo".into(),
                    host_url: "https://code.example.org".into(),
                    repo_owner: "acme".into(),
                    repo_name: "backend".into(),
                },
                number: 7,
            }),
        };
        let value = serde_json::to_value(&job).expect("serialize job");
        assert_eq!(
            sorted_keys(&value["forge_event"]),
            vec!["kind", "number", "repo"]
        );
        assert_eq!(value["forge_event"]["kind"], "issue");
    }

    /// 切り詰められた push のジョブ（続きが生まれる形）
    fn truncated_push_job() -> GithubWebhookJob {
        GithubWebhookJob {
            integration_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            event: "push".into(),
            delivery_id: Some("delivery".into()),
            payload: serde_json::Value::Null,
            backfill_page: None,
            host_retry: 0,
            resume_commit_sync: false,
            forge_event: Some(ForgeEvent::Push {
                repo: ForgeRepo {
                    host: "github".into(),
                    host_url: "https://github.com".into(),
                    repo_owner: "acme".into(),
                    repo_name: "backend".into(),
                },
                ref_name: "refs/heads/main".into(),
                forced: false,
                before: Some("b17cd90".into()),
                after: "a3f92c1".into(),
                commits_truncated: true,
                commits: vec![ForgeCommit {
                    sha: "a3f92c1".into(),
                    message: "fix: TASK-1".into(),
                    author_handle: "yupix".into(),
                    author_name: "Yupix".into(),
                    committed_at: chrono::Utc::now(),
                    html_url: "https://github.com/acme/backend/commit/a3f92c1".into(),
                }],
            }),
        }
    }

    #[test]
    fn host_retry_waits_double_and_follow_a_longer_hint_up_to_an_hour() {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        for (retry, wait) in [1, 2, 4, 8, 16, 32].into_iter().enumerate() {
            assert_eq!(host_retry_delay(retry as u8, None), Some(minutes(wait)));
        }
        let secs = Duration::from_secs;
        assert_eq!(host_retry_delay(6, None), None);
        assert_eq!(host_retry_delay(6, Some(secs(60))), None);
        assert_eq!(host_retry_delay(0, Some(secs(59))), Some(secs(60)));
        assert_eq!(host_retry_delay(0, Some(secs(61))), Some(secs(61)));
        assert_eq!(host_retry_delay(5, Some(secs(3600))), Some(secs(3600)));
        assert_eq!(host_retry_delay(5, Some(secs(3601))), Some(secs(3600)));
        assert_eq!(host_retry_delay(0, Some(secs(7200))), Some(secs(3600)));
    }

    /// 続きのジョブは自分が読まないコミットを運ばない。運ぶと、切り詰めが起きた push
    /// （2048 件）のペイロードをページ数ぶん Postgres へ書くことになる。
    #[test]
    fn backfill_continuation_drops_the_commits_it_will_not_read() {
        let job = truncated_push_job();
        let next = backfill_continuation(&job, 3);

        assert_eq!(next.backfill_page, Some(3));
        let Some(ForgeEvent::Push {
            repo,
            before,
            after,
            commits_truncated,
            commits,
            ..
        }) = &next.forge_event
        else {
            panic!("続きのジョブは push の正規化イベントを持つ");
        };
        assert!(commits.is_empty());
        // 取り直しに使う欄は引き継ぐ
        assert_eq!(before.as_deref(), Some("b17cd90"));
        assert_eq!(after, "a3f92c1");
        assert!(commits_truncated);
        assert_eq!(repo.repo_name, "backend");
        assert_eq!(next.delivery_id, job.delivery_id);
        assert_eq!(next.project_id, job.project_id);

        // 元のジョブ（処理中のもの）は触らない
        let Some(ForgeEvent::Push { commits, .. }) = &job.forge_event else {
            panic!("元のジョブは push の正規化イベントを持つ");
        };
        assert_eq!(commits.len(), 1);
    }

    #[test]
    fn gitlab_deliveries_are_recognised_by_the_event_prefix() {
        let mut job = GithubWebhookJob {
            integration_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            event: "gitlab:Push Hook".into(),
            delivery_id: Some("id".into()),
            payload: serde_json::Value::Null,
            forge_event: None,
            backfill_page: None,
            host_retry: 0,
            resume_commit_sync: false,
        };
        assert!(is_gitlab_delivery(&job));
        for github_event in [
            "push",
            "pull_request",
            "issues",
            "create",
            "delete",
            "unknown",
        ] {
            job.event = github_event.into();
            assert!(!is_gitlab_delivery(&job), "{github_event}");
        }
    }

    /// デプロイ前に積まれていたジョブ（forge_event が無い）も読める
    #[test]
    fn job_queued_before_forge_event_is_supported() {
        let job: GithubWebhookJob = serde_json::from_value(serde_json::json!({
            "integration_id": Uuid::new_v4(),
            "project_id": Uuid::new_v4(),
            "event": "issues",
            "delivery_id": null,
            "payload": { "action": "opened" },
        }))
        .expect("deserialize legacy job");
        assert!(job.forge_event.is_none());
        assert_eq!(job.host_retry, 0);
        assert!(!job.resume_commit_sync);
        assert_eq!(job.payload["action"], "opened");
    }
}
