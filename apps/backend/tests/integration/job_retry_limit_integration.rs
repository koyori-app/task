//! 失敗し続けるジョブの試行が、間隔を空けて `max_attempts` 回で止まることを、実 Postgres のワーカーで確かめる。
//!
//! 失敗した行は `job::RetryDelayLayer` が `run_at` を先へずらし、その時刻を過ぎた poll で取り直される。
//! 上限は、apalis が行を取り直す条件（`attempts < max_attempts`）が守る。メールのジョブの遅れた試行が
//! 新しいリンクを無効にしないことも、ここで見る。
//!
//! `with_captured_events` の Hub はスレッドに紐づくので、current_thread のランタイムでワーカーも同じ
//! スレッドで動かす（`sentry_job_failure_integration` と同じ）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use apalis::prelude::{BoxDynError, Data, TaskBuilder, TaskId, TaskSink, WorkerBuilder};
use apalis_postgres::{Config, PostgresStorage};
use job::{
    JobState, PasswordResetEmailJob, RetryDelayLayer, VerificationEmailJob, password_reset_email,
    verification_email,
};
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use sentry::protocol::Event;
use service::{email_verification, password_reset};
use tokio::sync::Notify;
use uuid::Uuid;

use crate::common::TestApp;
use crate::forge_commit_links_integration::job_state;

/// 試行の開始時刻（古い順）
type Runs = Arc<Mutex<Vec<Instant>>>;

const QUEUE_LABEL: &str = "retry-limit-probe";
const POLL: Duration = Duration::from_millis(100);
/// 間隔そのものを見ない試験の待ち
const SHORT: [Duration; 1] = [Duration::from_millis(100)];
/// 失敗した行は、待ちとワーカーの poll の間隔を挟んで取り直される
const DEADLINE: Duration = Duration::from_secs(120);
/// 上限を越えて走るなら、この間に次の試行が走る（試験で使う待ちの最大より長い）
const SETTLE: Duration = Duration::from_secs(3);
/// 試験ごとの見張り。正常の最長（初回の schema 同期込みで 1 分余り）の三倍ほど
const WATCHDOG: Duration = Duration::from_secs(240);

/// 最初の `failures` 回は失敗する。
async fn fails_at_first(
    _email: String,
    runs: Data<Runs>,
    failures: Data<usize>,
) -> Result<(), BoxDynError> {
    let nth = {
        let mut runs = runs.lock().expect("runs lock");
        runs.push(Instant::now());
        runs.len()
    };
    if nth <= *failures {
        Err(format!("550 mailbox unavailable (run {nth})").into())
    } else {
        Ok(())
    }
}

async fn status_of(db: &DatabaseConnection, queue: &str) -> (String, i32, i32) {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT status, attempts, max_attempts FROM apalis.jobs WHERE job_type = $1",
            [queue.into()],
        ))
        .await
        .expect("select job")
        .expect("job row");
    (
        row.try_get("", "status").expect("status"),
        row.try_get("", "attempts").expect("attempts"),
        row.try_get("", "max_attempts").expect("max_attempts"),
    )
}

/// 使い切って Failed のまま残るか、成功（Done）するまで待つ。
async fn wait_until_settled(db: &DatabaseConnection, queue: &str) -> (String, i32) {
    tokio::time::timeout(DEADLINE, async {
        loop {
            let (status, attempts, max) = status_of(db, queue).await;
            if status == "Done" || (status == "Failed" && attempts >= max) {
                return (status, attempts);
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .expect("job did not settle")
}

/// `body` を current_thread のランタイムで動かし、結果と、送られた Sentry のイベントを返す。
fn captured<T>(what: &'static str, body: impl Future<Output = T>) -> (T, Vec<Event<'static>>) {
    let _watchdog = crate::common::watchdog(what, WATCHDOG);
    let mut outcome = None;
    let events = sentry::test::with_captured_events(|| {
        outcome = Some(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(body),
        );
    });
    (outcome.expect("outcome"), events)
}

/// 本番のワーカーと同じ層の並びで、`$process` のワーカーを動かす。
macro_rules! spawn_worker {
    ($app:expr, $queue:expr, $storage:expr, $delays:expr, $process:expr $(, $data:expr)*) => {
        tokio::spawn(
            job::worker::with_job_layers(
                WorkerBuilder::new(format!("{}-worker", $queue))
                    .backend(job::worker_backend(&$storage, POLL))
                    $(.data($data))*,
                QUEUE_LABEL,
                RetryDelayLayer::with_delays($app.pg_pool.clone(), $delays),
                job_state(&$app),
            )
            .build($process)
            .run(),
        )
    };
}

fn new_storage<Args>(app: &TestApp) -> (String, PostgresStorage<Args>) {
    let queue = format!("retry_limit_{}", Uuid::new_v4().simple());
    let storage = PostgresStorage::new(&app.pg_pool).with_config(Config::default().queue(&queue));
    (queue, storage)
}

struct Outcome {
    runs: Vec<Instant>,
    status: String,
    attempts: i32,
    events: Vec<Event<'static>>,
}

/// 最初の `max_attempts` 回の失敗のあとなら成功するジョブを動かす。
/// 上限で止まれば成功する試行は走らず、行は Failed で残る。
fn run_failing_job(delays: &[Duration], max_attempts: usize) -> Outcome {
    let runs: Runs = Arc::default();
    let ((status, attempts), events) =
        captured("失敗し続けるジョブの試行が止まること", async {
            let app = TestApp::new().await;
            let (queue, mut storage) = new_storage::<String>(&app);
            storage
                .push_task(
                    TaskBuilder::new("victim@example.com".to_owned())
                        .max_attempts(max_attempts)
                        .build(),
                )
                .await
                .expect("push");
            let handle = spawn_worker!(
                app,
                queue,
                storage,
                delays,
                fails_at_first,
                runs.clone(),
                max_attempts
            );
            let settled = wait_until_settled(&app.state.db, &queue).await;
            tokio::time::sleep(SETTLE).await;
            let (status, attempts, _) = status_of(&app.state.db, &queue).await;
            assert_eq!(settled, (status, attempts));
            handle.abort();
            settled
        });
    let runs = runs.lock().expect("runs lock").clone();
    Outcome {
        runs,
        status,
        attempts,
        events,
    }
}

fn assert_stopped_at(outcome: &Outcome, max_attempts: usize) {
    assert_eq!(outcome.runs.len(), max_attempts, "試行の回数");
    assert_eq!(
        outcome.status, "Failed",
        "上限で止まれば、成功する試行は走らない"
    );
    assert_eq!(usize::try_from(outcome.attempts).ok(), Some(max_attempts));
    assert_eq!(outcome.events.len(), 1, "{:?}", outcome.events);
}

/// 失敗した試行の後は、試行の番号ごとに決めた時間以上空けてから次を始める（TASK-880）。
#[test]
fn retries_wait_between_attempts() {
    let delays = [300, 600, 900, 1200].map(Duration::from_millis);
    let outcome = run_failing_job(&delays, job::DEFAULT_MAX_ATTEMPTS);
    assert_stopped_at(&outcome, job::DEFAULT_MAX_ATTEMPTS);
    let gaps: Vec<Duration> = outcome.runs.windows(2).map(|w| w[1] - w[0]).collect();
    for (gap, delay) in gaps.iter().zip(delays) {
        assert!(*gap >= delay, "{gaps:?}");
    }
}

#[test]
fn retries_stop_at_max_attempts() {
    let outcome = run_failing_job(&SHORT, job::DEFAULT_MAX_ATTEMPTS);
    assert_stopped_at(&outcome, job::DEFAULT_MAX_ATTEMPTS);
}

/// 上限はタスクごとの値に従う（定数ではない）
#[test]
fn retries_follow_the_task_max_attempts() {
    let outcome = run_failing_job(&SHORT, 3);
    assert_stopped_at(&outcome, 3);
}

/// 途中で落ちたワーカーの行も、回収の後に上限を越えて走らせない。残りがあれば続きを走らせる（TASK-880）。
#[test]
fn recovered_jobs_do_not_run_past_max_attempts() {
    for (attempts, expected_runs) in [(4, 0), (3, 1)] {
        let runs: Runs = Arc::default();
        let (settled, events) = captured("回収した行の試行が止まること", async {
            let app = TestApp::new().await;
            let (queue, mut storage) = new_storage::<String>(&app);
            storage
                .push_task(job::new_task("victim@example.com".to_owned()))
                .await
                .expect("push");
            // `attempts` 回失敗した後の試行の途中で落ちた形。ワーカーの登録が孤児として回収する
            let dead = format!("{queue}-dead");
            for sql in [
                "INSERT INTO apalis.workers (id, worker_type, storage_name, layers, last_seen)
                 VALUES ($2, $1, 'PgStorage', '', now() - interval '1 day')",
                "UPDATE apalis.jobs SET status = 'Running', lock_by = $2, lock_at = now()
                 WHERE job_type = $1",
            ] {
                app.state
                    .db
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        sql,
                        [queue.clone().into(), dead.clone().into()],
                    ))
                    .await
                    .expect("leave the row to a dead worker");
            }
            app.state
                .db
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "UPDATE apalis.jobs SET attempts = $2 WHERE job_type = $1",
                    [queue.clone().into(), attempts.into()],
                ))
                .await
                .expect("set attempts");
            let handle = spawn_worker!(
                app,
                queue,
                storage,
                &SHORT,
                fails_at_first,
                runs.clone(),
                usize::MAX
            );
            wait_until_settled(&app.state.db, &queue).await;
            tokio::time::sleep(SETTLE).await;
            handle.abort();
            status_of(&app.state.db, &queue).await
        });
        assert_eq!(settled, ("Failed".to_owned(), 5, 5));
        assert_eq!(
            runs.lock().expect("runs lock").len(),
            expected_runs,
            "{attempts} 回失敗した後の中断"
        );
        assert_eq!(events.len(), 1, "{events:?}");
    }
}

/// 着いたことを知らせ、解放されてから失敗する。
async fn fails_when_released(
    _email: String,
    gate: Data<Arc<[Notify; 2]>>,
) -> Result<(), BoxDynError> {
    gate[0].notify_one();
    gate[1].notified().await;
    Err("the worker was stalled".into())
}

/// 孤児回収で別のワーカーへ移った行の `run_at` を、止まっていた元のワーカーの失敗が動かさない（TASK-880）。
#[tokio::test]
async fn a_late_failure_leaves_the_row_of_another_worker_alone() {
    let app = TestApp::new().await;
    let db = &app.state.db;
    let (queue, mut storage) = new_storage::<String>(&app);
    storage
        .push_task(job::new_task("victim@example.com".to_owned()))
        .await
        .expect("push");
    let gate: Arc<[Notify; 2]> = Arc::default();
    let delays = [Duration::from_secs(600)];
    let handle = spawn_worker!(
        app,
        queue,
        storage,
        &delays,
        fails_when_released,
        gate.clone()
    );
    tokio::time::timeout(DEADLINE, gate[0].notified())
        .await
        .expect("the worker picks up the job");

    // 孤児回収（`attempts` を 1 つ進めて手放す）の後に、別のワーカーが取り直した形にする
    let other = format!("{queue}-other");
    for sql in [
        "INSERT INTO apalis.workers (id, worker_type, storage_name, layers)
         VALUES ($2, $1, 'PgStorage', '')",
        "UPDATE apalis.jobs SET status = 'Queued', attempts = attempts + 1, lock_by = $2
         WHERE job_type = $1",
    ] {
        db.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            sql,
            [queue.clone().into(), other.clone().into()],
        ))
        .await
        .expect("hand the row over");
    }
    gate[1].notify_one();
    tokio::time::sleep(SETTLE).await;
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT status, lock_by, run_at <= now() AS due FROM apalis.jobs WHERE job_type = $1",
            [queue.clone().into()],
        ))
        .await
        .expect("select job")
        .expect("job row");
    handle.abort();
    assert_eq!(row.try_get::<String>("", "status").unwrap(), "Queued");
    assert_eq!(row.try_get::<String>("", "lock_by").unwrap(), other);
    assert!(
        row.try_get::<bool>("", "due").unwrap(),
        "元のワーカーの待ちで、新しい試行の行が先へずれた"
    );
}

/// 最初の 2 回は宛先に届かず、3 回目から本物の処理をする。
async fn reset_mail_after_two_failures(
    job: PasswordResetEmailJob,
    task_id: TaskId,
    runs: Data<Arc<AtomicUsize>>,
    state: Data<JobState>,
) -> Result<(), BoxDynError> {
    if runs.fetch_add(1, Ordering::SeqCst) < 2 {
        return Err("421 service not available".into());
    }
    password_reset_email::process(job, task_id, state).await
}

/// 最初の数回だけ失敗する宛先に、後の試行でメールが届く（TASK-880）。
#[test]
fn a_later_attempt_delivers_the_mail() {
    let ((), events) = captured("後の試行でメールが届くこと", async {
        let app = TestApp::new().await;
        let (queue, mut storage) = new_storage(&app);
        let user_id = Uuid::new_v4();
        storage
            .push_task(job::new_task(PasswordResetEmailJob::new(
                user_id,
                "late@example.com".into(),
            )))
            .await
            .expect("push");
        let handle = spawn_worker!(
            app,
            queue,
            storage,
            &SHORT,
            reset_mail_after_two_failures,
            Arc::new(AtomicUsize::new(0)),
            job_state(&app)
        );
        let settled = wait_until_settled(&app.state.db, &queue).await;
        handle.abort();
        assert_eq!(settled, ("Done".to_owned(), 3));
        let mails = app.sent_mails();
        assert_eq!(mails.len(), 1);
        assert_eq!(mails[0].to, "late@example.com");
        let token = mailed_token(&mails[0].text);
        assert_eq!(
            password_reset::lookup_token_user_id(&app.state.redis_client, &token)
                .await
                .expect("lookup"),
            Some(user_id)
        );
    });
    assert!(events.is_empty(), "{events:?}");
}

/// メールの本文のリンクのトークン
fn mailed_token(text: &str) -> String {
    let (_, rest) = text.split_once("token=").expect("link in the mail");
    rest.split_whitespace().next().expect("token").to_owned()
}

/// 再送のジョブがトークンを保存した後に走った古いジョブは、送らずに終わり、届いているリンクを
/// 無効にしない（TASK-880）。
#[tokio::test]
async fn an_older_mail_job_does_not_revoke_the_resent_link() {
    let app = TestApp::new().await;
    let redis = &app.state.redis_client;
    let user_id = Uuid::new_v4();
    let resent = format!("resent-{user_id}");
    let now = || chrono::Utc::now().timestamp_millis() as u64;

    let (verify_queue, mut verify) = new_storage(&app);
    verify
        .push_task(job::new_task(VerificationEmailJob::new(
            user_id,
            "older@example.com".into(),
        )))
        .await
        .expect("push");
    let (reset_queue, mut reset) = new_storage(&app);
    reset
        .push_task(job::new_task(PasswordResetEmailJob::new(
            user_id,
            "older@example.com".into(),
        )))
        .await
        .expect("push");
    assert!(
        email_verification::store_token(redis, user_id, &resent, now(), "resend")
            .await
            .expect("store")
    );
    assert!(
        password_reset::store_token_at(redis, user_id, &resent, now(), "resend")
            .await
            .expect("store")
    );

    let workers = [
        spawn_worker!(
            app,
            verify_queue,
            verify,
            &SHORT,
            verification_email::process,
            job_state(&app)
        ),
        spawn_worker!(
            app,
            reset_queue,
            reset,
            &SHORT,
            password_reset_email::process,
            job_state(&app)
        ),
    ];
    for queue in [&verify_queue, &reset_queue] {
        assert_eq!(
            wait_until_settled(&app.state.db, queue).await,
            ("Done".to_owned(), 1)
        );
    }
    for worker in workers {
        worker.abort();
    }
    assert!(app.sent_mails().is_empty());
    assert_eq!(
        email_verification::consume_token(redis, &resent)
            .await
            .expect("consume"),
        Some(user_id)
    );
    assert_eq!(
        password_reset::lookup_token_user_id(redis, &resent)
            .await
            .expect("lookup"),
        Some(user_id)
    );
}

/// 1 回目の試行は、トークンを保存した後に送信で失敗する。2 回目から本物の処理をする。
async fn verification_mail_after_a_failed_send(
    job: VerificationEmailJob,
    task_id: TaskId,
    runs: Data<Arc<AtomicUsize>>,
    state: Data<JobState>,
) -> Result<(), BoxDynError> {
    if runs.fetch_add(1, Ordering::SeqCst) == 0 {
        let issued_at = task_id.as_ulid().expect("ulid").timestamp_ms();
        let token = format!("unsent-{}", job.user_id);
        assert!(
            email_verification::store_token(
                &state.redis_client,
                job.user_id,
                &token,
                issued_at,
                &task_id.to_string(),
            )
            .await?
        );
        return Err("421 service not available".into());
    }
    verification_email::process(job, task_id, state).await
}

/// 同じジョブの再試行は、自分が保存したトークンを置き換えて送る（TASK-880）。
#[tokio::test]
async fn a_retry_of_the_same_mail_job_replaces_its_own_token() {
    let app = TestApp::new().await;
    let redis = &app.state.redis_client;
    let user_id = Uuid::new_v4();
    let (queue, mut storage) = new_storage(&app);
    storage
        .push_task(job::new_task(VerificationEmailJob::new(
            user_id,
            "retried@example.com".into(),
        )))
        .await
        .expect("push");
    let handle = spawn_worker!(
        app,
        queue,
        storage,
        &SHORT,
        verification_mail_after_a_failed_send,
        Arc::new(AtomicUsize::new(0)),
        job_state(&app)
    );
    let settled = wait_until_settled(&app.state.db, &queue).await;
    handle.abort();
    assert_eq!(settled, ("Done".to_owned(), 2));
    let mails = app.sent_mails();
    assert_eq!(mails.len(), 1);
    let unsent = format!("unsent-{user_id}");
    for (token, expected) in [
        (unsent, None),
        (mailed_token(&mails[0].text), Some(user_id)),
    ] {
        assert_eq!(
            email_verification::consume_token(redis, &token)
                .await
                .expect("consume"),
            expected,
            "{token}"
        );
    }
}

/// 本番のワーカーの組み立て（`server.rs`）が、7 本とも共通の層（`job::worker::with_job_layers`）と、
/// 失敗した行の `run_at` をずらす層で組まれていること。層を手で組むと、panic を受け止める層や
/// 失敗の報告を付け忘れる。`.retry(..)` はワーカーの中で待たずに試行を使い切る。
/// ワーカーは起動時に組むのでこの試験からは動かせず、組み立ての文面で縛る。
#[test]
fn production_workers_use_the_shared_layers() {
    let server = include_str!("../../src/server.rs");
    let count = |needle: &str| server.matches(needle).count();
    assert_eq!(count("job::worker::with_job_layers("), 7, "ワーカーの数");
    assert_eq!(
        count("WorkerBuilder::new("),
        7,
        "共通の層を通らないワーカー"
    );
    assert_eq!(count("job::RetryDelayLayer::new("), 7, "間隔を空ける層");
    for by_hand in [
        ".retry(",
        "JobFailureReportLayer",
        ".enable_tracing()",
        "RetryPolicy::retries",
    ] {
        assert_eq!(count(by_hand), 0, "層を手で組んでいる: {by_hand}");
    }
}
