//! 終わったジョブの行の掃除（`job::apalis_job_retention`）の条件と境界。

use std::collections::BTreeSet;

use job::apalis_job_retention::{purge_batch, purge_once};
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use uuid::Uuid;

use crate::common::TestApp;

const HOUR_US: i64 = 60 * 60 * 1_000_000;
/// 仕様の保持期間を、実装の定数に頼らずマイクロ秒で持つ
const DONE_US: i64 = 7 * 24 * HOUR_US;
const FAILED_US: i64 = 30 * 24 * HOUR_US;
/// どの保持期間よりも古い
const OLD_US: i64 = 365 * 24 * HOUR_US;

/// 時刻を入れる列。後ろの列は掃除の判定で前の列が NULL のときだけ使われる
#[derive(Clone, Copy)]
enum EndedAt {
    Done,
    Lock,
    Run,
}

#[tokio::test]
async fn purges_only_ended_jobs_past_their_retention() {
    use EndedAt::{Done, Lock, Run};

    let app = TestApp::new().await;
    // CURRENT_TIMESTAMP がトランザクションの中で一定なので、境界ちょうどを作れる。コミットしない
    let tx = app.state.db.begin().await.expect("begin tx");
    // 同じ DB を共有する先行の試験の行を、件数の比較から外す
    purge_once(&tx).await.expect("baseline purge");

    // (名前, status, attempts（max_attempts は 5）, 時刻の列, 経過マイクロ秒, 消えるか)
    let cases = [
        ("done-over", "Done", 1, Done, DONE_US + 1, true),
        ("done-exact", "Done", 1, Done, DONE_US, false),
        ("done-recent", "Done", 1, Done, HOUR_US, false),
        ("done-lock-over", "Done", 1, Lock, DONE_US + 1, true),
        ("done-lock-exact", "Done", 1, Lock, DONE_US, false),
        ("done-run-over", "Done", 1, Run, DONE_US + 1, true),
        ("killed-over", "Killed", 1, Done, FAILED_US + 1, true),
        ("killed-exact", "Killed", 1, Done, FAILED_US, false),
        ("killed-run-over", "Killed", 1, Run, FAILED_US + 1, true),
        ("failed-over", "Failed", 5, Done, FAILED_US + 1, true),
        ("failed-exact", "Failed", 5, Done, FAILED_US, false),
        // 完了の期間は過ぎたが、失敗の期間は過ぎていない
        ("failed-8-days", "Failed", 5, Done, DONE_US + 1, false),
        // 回数が残るので apalis が拾い直す
        ("failed-retryable", "Failed", 4, Done, OLD_US, false),
        ("pending", "Pending", 0, Run, OLD_US, false),
        ("queued", "Queued", 0, Lock, OLD_US, false),
        ("running", "Running", 1, Lock, OLD_US, false),
    ];

    let tag = Uuid::new_v4();
    for (name, status, attempts, ended_at, age_us, _) in cases {
        // 判定に使わない後ろの列は、古い値を入れて誤って読まれたら落ちるようにする
        let old = format!("CURRENT_TIMESTAMP - {OLD_US} * INTERVAL '1 microsecond'");
        let age = format!("CURRENT_TIMESTAMP - {age_us} * INTERVAL '1 microsecond'");
        let (done_at, lock_at, run_at) = match ended_at {
            Done => (age.as_str(), old.as_str(), old.as_str()),
            Lock => ("NULL", age.as_str(), old.as_str()),
            Run => ("NULL", "NULL", age.as_str()),
        };
        tx.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!(
                "INSERT INTO apalis.jobs \
                 (job, id, job_type, status, attempts, max_attempts, done_at, lock_at, run_at) \
                 VALUES ('{{}}'::bytea, $1, 'retention-test', $2, $3, 5, {done_at}, {lock_at}, {run_at})"
            ),
            [
                format!("{name}-{tag}").into(),
                status.into(),
                attempts.into(),
            ],
        ))
        .await
        .unwrap_or_else(|e| panic!("insert {name}: {e}"));
    }

    let purged = purge_once(&tx).await.expect("purge");
    let expected_purged = cases.iter().filter(|c| c.5).count() as u64;
    assert_eq!(purged, expected_purged);

    let left: BTreeSet<String> = tx
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM apalis.jobs WHERE id LIKE $1",
            [format!("%-{tag}").into()],
        ))
        .await
        .expect("remaining jobs")
        .iter()
        .map(|row| row.try_get("", "id").expect("id"))
        .collect();
    let expected_left: BTreeSet<String> = cases
        .iter()
        .filter(|c| !c.5)
        .map(|c| format!("{}-{tag}", c.0))
        .collect();
    assert_eq!(left, expected_left);

    assert_eq!(purge_once(&tx).await.expect("second purge"), 0);
    tx.rollback().await.expect("rollback");
}

/// 1 回の DELETE は 1,000 件で止まり、`purge_once` は残りが無くなるまで続ける
#[tokio::test]
async fn purges_backlog_beyond_the_batch_limit() {
    let app = TestApp::new().await;
    // コミットしない
    let tx = app.state.db.begin().await.expect("begin tx");
    purge_once(&tx).await.expect("baseline purge");

    tx.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO apalis.jobs (job, id, job_type, status, done_at) \
         SELECT '{}'::bytea, $1 || '-' || n, 'retention-test', 'Done', \
                CURRENT_TIMESTAMP - INTERVAL '365 days' \
         FROM generate_series(1, 2001) AS n",
        [Uuid::new_v4().to_string().into()],
    ))
    .await
    .expect("insert backlog");

    assert_eq!(purge_batch(&tx).await.expect("one batch"), 1_000);
    // 残りは上限 + 1 件
    assert_eq!(purge_once(&tx).await.expect("purge the rest"), 1_001);
    tx.rollback().await.expect("rollback");
}
