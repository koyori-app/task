//! GitHub Issue ↔ タスクの同期ジョブ。
//!
//! 初回の一括インポートと、タスク側の変更の書き戻しを同じキューで扱う。
//! GitHub 側の変更の取り込みは webhook 経由なので [`crate::github_webhook`] にある。

use std::sync::Arc;
use std::time::Duration;

use apalis::prelude::{BoxDynError, Data, TaskSink};
use apalis_postgres::{PgPool, PostgresStorage};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::settings::Settings;
use service::forge::integration::{self, Integration};

use crate::JobState;

pub const QUEUE_NAME: &str = "github_issue_sync";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GithubIssueSyncJob {
    /// リポジトリの Issue を全件取り込む。
    Import {
        project_id: Uuid,
        /// Redis ロックの所有権トークン。旧形式のキューとの互換性のため任意。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lock_token: Option<String>,
    },
    /// タスク側の変更を、リンク済み Issue へ書き戻す。
    Push { task_id: Uuid },
}

pub type GithubIssueSyncStorage = crate::JobStorage<GithubIssueSyncJob>;

pub fn build_storage(pool: &PgPool, _settings: &Settings) -> PostgresStorage<GithubIssueSyncJob> {
    PostgresStorage::new(pool).with_config(crate::storage_config(QUEUE_NAME))
}

/// ワーカーが使う backend。INSERT の通知（LISTEN）と、取りこぼしを拾う定期の poll を併用する。
/// ワーカーの世代ごとに作り直す（通知の接続は世代ごとに張る）。
pub fn worker_backend(
    storage: &PostgresStorage<GithubIssueSyncJob>,
) -> crate::WorkerBackend<GithubIssueSyncJob> {
    crate::worker_backend(storage, Duration::from_secs(2))
}

pub async fn setup(
    pool: &PgPool,
    settings: &Settings,
) -> Result<Arc<GithubIssueSyncStorage>, anyhow::Error> {
    PostgresStorage::setup(pool).await?;
    Ok(Arc::new(crate::JobStorage(build_storage(pool, settings))))
}

pub async fn enqueue(
    storage: &GithubIssueSyncStorage,
    job: GithubIssueSyncJob,
) -> Result<(), anyhow::Error> {
    let mut storage = storage.0.clone();
    storage
        .push_task(crate::new_task(job))
        .await
        .map_err(|e| anyhow::anyhow!("push github issue sync job: {e}"))?;
    Ok(())
}

/// 書き戻しのジョブを積む（ベストエフォート）。変更を確定した後に呼ぶ。
///
/// 書き戻しの要求は、変更と同じトランザクションで `pending_push` として残っている
/// （`service::events::task` の `TaskEvent::Updated`）。ここで積めなくてもエラーにせず、
/// 定期のスイープに任せる。
pub async fn enqueue_push_best_effort(
    storage: &GithubIssueSyncStorage,
    settings: &Settings,
    task_id: Uuid,
) {
    if !settings.any_forge_issue_sync_enabled() {
        return;
    }
    if let Err(e) = enqueue(storage, GithubIssueSyncJob::Push { task_id }).await {
        tracing::warn!(error = %e, %task_id, "enqueue github issue push failed; sweep will retry");
    }
}

/// [`enqueue_push_best_effort`] の複数件版。1 回の INSERT（apalis の UNNEST）でまとめて積むので、
/// 件数が多くても DB の往復は 1 回で済む。
pub async fn enqueue_pushes_best_effort(
    storage: &GithubIssueSyncStorage,
    settings: &Settings,
    task_ids: Vec<Uuid>,
) {
    if !settings.any_forge_issue_sync_enabled() {
        return;
    }
    let count = task_ids.len();
    if let Err(e) = enqueue_pushes(storage, task_ids).await {
        tracing::warn!(error = %e, count, "enqueue github issue pushes failed; sweep will retry");
    }
}

/// 書き戻しのジョブを 1 回の INSERT（apalis の UNNEST）でまとめて積む。空なら DB に触らない
async fn enqueue_pushes(
    storage: &GithubIssueSyncStorage,
    task_ids: Vec<Uuid>,
) -> Result<(), anyhow::Error> {
    if task_ids.is_empty() {
        return Ok(());
    }
    let tasks = task_ids
        .into_iter()
        .map(|task_id| crate::new_task(GithubIssueSyncJob::Push { task_id }));
    let mut storage = storage.0.clone();
    storage
        .push_all(futures::stream::iter(tasks))
        .await
        .map_err(|e| anyhow::anyhow!("push github issue sync jobs: {e}"))
}

/// 取り込みはプロジェクトの今の連携先のホストへ振り分ける。設定の無いホストは読み飛ばす
async fn import_project(state: &JobState, project_id: Uuid) -> Result<usize, anyhow::Error> {
    let current = integration::find_for_project(&state.db, project_id).await?;
    if let Some(Integration::Gitlab(row)) = &current {
        let Some(gitlab) = state.settings.gitlab.as_ref() else {
            tracing::warn!(%project_id, "gitlab is not configured; skipping issue import");
            return Ok(0);
        };
        return service::gitlab::sync::import_project(&state.db, gitlab, row).await;
    }
    if let Some(Integration::Forgejo(row)) = current {
        let Some(forgejo) = state.settings.forgejo.as_ref() else {
            tracing::warn!(%project_id, "forgejo is not configured; skipping issue import");
            return Ok(0);
        };
        return service::forgejo::sync::import_project(&state.db, forgejo, &row).await;
    }
    let Some(github) = state.settings.github_app.as_ref() else {
        tracing::warn!(%project_id, "github app is not configured; skipping issue import");
        return Ok(0);
    };
    service::github::import_project(&state.db, &state.http_client, github, project_id).await
}

pub async fn process(job: GithubIssueSyncJob, state: Data<JobState>) -> Result<(), BoxDynError> {
    match job {
        GithubIssueSyncJob::Import {
            project_id,
            lock_token,
        } => {
            // 成否と panic によらず取り込み枠を返す（失敗のまま塞ぐと、ユーザー自身の
            // やり直しまで TTL のあいだ弾かれる）
            let imported = crate::worker::finally_unwind(import_project(&state, project_id), async {
                if let Some(lock_token) = lock_token
                    && let Err(e) = service::github::release_import_slot(
                        &state.redis_client,
                        project_id,
                        &lock_token,
                    )
                    .await
                {
                    tracing::warn!(error = %e, %project_id, "release github import lock failed");
                }
            })
            .await?;
            tracing::info!(%project_id, imported, "github issue import finished");
        }
        GithubIssueSyncJob::Push { task_id } => {
            service::github::push_task(&state.db, &state.http_client, &state.settings, task_id)
                .await?;
        }
    }
    Ok(())
}

pub fn worker_concurrency(settings: &Settings) -> usize {
    settings.github_webhook_worker_concurrency
}

/// pending_push の残留分を拾って書き戻しジョブを積み直すスイープ間隔。
pub const SWEEP_INTERVAL_SECS: u64 = 300;

/// タスク更新時のジョブ登録に失敗した書き戻し要求（pending_push が立ったまま
/// のリンク）を拾い直す。要求はタスク更新と同一トランザクションで永続化されて
/// いるため、ここで再登録すれば取りこぼしがない。
///
/// まだ走る書き戻しのジョブ（[`queued_push_tasks`]）があるタスクは積まない。`push_all` は
/// 毎回新しい行を足すので、書き戻しが進まないあいだ 5 分ごとに同じ要求の行が溜まるため。
/// 走っている最中のジョブが新しい要求を拾わずに終わっても、要求は残るので次のスイープが積む。
/// 積み直すタスクの終わった書き戻しの行は先に消す。ホストの障害で毎回失敗するあいだも、
/// 要求 1 件の行は「走る 1 行」か「直前の終わった 1 行」に収まる。
/// どのホストの同期も無効なら積まない（ジョブは何もせずに終わり、行だけが溜まる）。
/// 返すのは積んだ件数
pub async fn sweep_pending(
    db: &sea_orm::DatabaseConnection,
    storage: &GithubIssueSyncStorage,
    settings: &Settings,
) -> Result<usize, anyhow::Error> {
    if !settings.any_forge_issue_sync_enabled() {
        return Ok(0);
    }
    let queued = queued_push_tasks(db).await?;
    let task_ids: Vec<Uuid> = service::github::sync::find_pending_push_tasks(db)
        .await?
        .into_iter()
        .filter(|task_id| !queued.contains(task_id))
        .collect();
    let count = task_ids.len();
    if count > 0 {
        delete_ended_pushes(db, &task_ids).await?;
    }
    enqueue_pushes(storage, task_ids).await?;
    Ok(count)
}

/// まだ走る（待機・取得済み・実行中・再試行待ちの）書き戻しのジョブの対象のタスク。
/// 条件は apalis の `get_jobs` が拾う行（`Pending` と、回数の残る `Failed`）に、
/// ワーカーが取った後の `Queued` / `Running` を足したもの。
/// jsonb への変換は、状態と `job_type` で絞った行にだけかける（MATERIALIZED で順を固定する）
async fn queued_push_tasks(
    db: &sea_orm::DatabaseConnection,
) -> Result<std::collections::HashSet<Uuid>, sea_orm::DbErr> {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "WITH live AS MATERIALIZED ( \
               SELECT convert_from(job, 'UTF8')::jsonb AS payload FROM apalis.jobs \
               WHERE job_type = $1 \
                 AND (status IN ('Pending', 'Queued', 'Running') \
                      OR (status = 'Failed' AND attempts < max_attempts))) \
             SELECT DISTINCT (payload ->> 'task_id')::uuid AS task_id FROM live \
             WHERE payload ->> 'kind' = 'push'",
            [QUEUE_NAME.into()],
        ))
        .await?;
    rows.iter().map(|row| row.try_get("", "task_id")).collect()
}

/// 指定のタスクの、終わった（完了・打ち切り・回数切れの失敗）書き戻しの行を消す。
/// 取り込みのジョブと他のキューには触れない
async fn delete_ended_pushes(
    db: &sea_orm::DatabaseConnection,
    task_ids: &[Uuid],
) -> Result<(), sea_orm::DbErr> {
    use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "WITH ended AS MATERIALIZED ( \
           SELECT id, convert_from(job, 'UTF8')::jsonb AS payload FROM apalis.jobs \
           WHERE job_type = $1 \
             AND (status IN ('Done', 'Killed') \
                  OR (status = 'Failed' AND attempts >= max_attempts))) \
         DELETE FROM apalis.jobs USING ended \
         WHERE apalis.jobs.id = ended.id \
           AND ended.payload ->> 'kind' = 'push' \
           AND (ended.payload ->> 'task_id')::uuid = ANY($2)",
        [QUEUE_NAME.into(), task_ids.to_vec().into()],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ジョブペイロードは Postgres の apalis.jobs に平文で永続化されるため、
    /// アクセストークン等の機微情報を含めてはならない（ID だけを載せる）。
    /// フィールド追加でこのテストが落ちた場合は、機微情報でないことを
    /// 確認したうえで期待キー集合を更新すること。
    #[test]
    fn payload_contains_no_sensitive_fields() {
        for (job, expected) in [
            (
                GithubIssueSyncJob::Import {
                    project_id: Uuid::new_v4(),
                    lock_token: Some(Uuid::new_v4().to_string()),
                },
                vec!["kind", "lock_token", "project_id"],
            ),
            (
                GithubIssueSyncJob::Push {
                    task_id: Uuid::new_v4(),
                },
                vec!["kind", "task_id"],
            ),
        ] {
            let value = serde_json::to_value(&job).expect("serialize job");
            let mut keys: Vec<&str> = value
                .as_object()
                .expect("payload is a JSON object")
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(keys, expected);
        }
    }

    #[test]
    fn legacy_import_payload_without_lock_token_is_supported() {
        let project_id = Uuid::new_v4();
        let job: GithubIssueSyncJob = serde_json::from_value(serde_json::json!({
            "kind": "import",
            "project_id": project_id,
        }))
        .expect("deserialize legacy import job");

        match job {
            GithubIssueSyncJob::Import {
                project_id: actual,
                lock_token,
            } => {
                assert_eq!(actual, project_id);
                assert!(lock_token.is_none());
            }
            GithubIssueSyncJob::Push { .. } => panic!("expected import job"),
        }
    }
}
