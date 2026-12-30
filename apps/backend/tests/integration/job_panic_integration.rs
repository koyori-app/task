//! panic するジョブが `max_attempts` で止まり、同じワーカーのほかのジョブを巻き添えにしないことを、
//! 実 Postgres のワーカーで確かめる（TASK-945）。
//!
//! panic を受け止める層が無いと、panic はワーカーの世代ごと落とし、掴んでいた行は孤児回収で
//! `Pending` に戻って回数を見ずに走り直す。本番と同じ `job::worker::with_job_layers` と
//! `job::supervise::supervise` の組み方で動かす。

use std::panic::PanicHookInfo;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use apalis::layers::WorkerBuilderExt;
use apalis::prelude::{Backend, BoxDynError, Data, TaskSink, WorkerBuilder};
use apalis_postgres::PostgresStorage;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use sentry::protocol::Event;
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;

use job::supervise::supervise;

use crate::common::TestApp;
use crate::forge_commit_links_integration::job_state;

type ProbeStorage = PostgresStorage<u32>;

const QUEUE_LABEL: &str = "job-panic-probe";
/// panic の文言に混ぜる宛先。`last_result` にも Sentry の報告にも載ってはならない
const SECRET: &str = "secret@example.com";
const DEADLINE: Duration = Duration::from_secs(30);
/// 失敗した試行の後の待ち。キューを見に行く刻み（100ms）より十分に長く取り、待ちが外れれば間隔で分かる
const RETRY_DELAY: Duration = Duration::from_millis(500);
/// 上限を越えて走るなら、この間に次の試行が走る（[`RETRY_DELAY`] と取り直しの刻みより長い）
const SETTLE: Duration = Duration::from_secs(3);
const WATCHDOG: Duration = Duration::from_secs(240);
/// 引数がこの値のジョブは panic する
const PANIC_ARG: u32 = 0;

#[derive(Default)]
struct Runs {
    panicking: AtomicUsize,
    /// panic する試行が始まった時刻
    panicked_at: Mutex<Vec<Instant>>,
    normal: AtomicUsize,
    /// あれば、正常なジョブは許可を 1 つ受け取るまで終わらない（無ければ 2 秒で終わる）
    gate: Option<Arc<Semaphore>>,
}

impl Runs {
    fn gated() -> (Arc<Self>, Arc<Semaphore>) {
        let gate = Arc::new(Semaphore::new(0));
        let runs = Self {
            gate: Some(gate.clone()),
            ..Self::default()
        };
        (Arc::new(runs), gate)
    }
}

async fn probe(n: u32, runs: Data<Arc<Runs>>) -> Result<(), BoxDynError> {
    if n == PANIC_ARG {
        runs.panicking.fetch_add(1, Ordering::SeqCst);
        runs.panicked_at
            .lock()
            .expect("panicked_at")
            .push(Instant::now());
        panic!("{SECRET} exploded");
    }
    runs.normal.fetch_add(1, Ordering::SeqCst);
    match &runs.gate {
        Some(gate) => gate.acquire().await.expect("gate").forget(),
        None => tokio::time::sleep(Duration::from_secs(2)).await,
    }
    Ok(())
}

/// 本番と同じ設定（`job::storage_config`）で組む
fn probe_storage(app: &TestApp, queue: &str) -> ProbeStorage {
    PostgresStorage::new(&app.pg_pool).with_config(job::storage_config(queue))
}

/// 本番と同じ層と監督の下でワーカーを起こす
fn spawn_worker(
    app: &TestApp,
    queue: &str,
    storage: ProbeStorage,
    runs: Arc<Runs>,
) -> (watch::Sender<bool>, JoinHandle<()>) {
    spawn_worker_with(app, queue, storage, runs, Some(4))
}

fn spawn_worker_with(
    app: &TestApp,
    queue: &str,
    storage: ProbeStorage,
    runs: Arc<Runs>,
    concurrency: Option<usize>,
) -> (watch::Sender<bool>, JoinHandle<()>) {
    let (tx, rx) = watch::channel(false);
    let state = job_state(app);
    let pool = app.pg_pool.clone();
    let handle = tokio::spawn(supervise(
        format!("{queue}-worker"),
        move |ctx| {
            let builder = WorkerBuilder::new(ctx)
                .backend(job::worker_backend(&storage, Duration::from_millis(100)))
                .data(runs.clone());
            // 間隔の表そのものは本番と別に試験する（`job_retry_limit_integration`）
            let (retry_delay, state) = (
                job::RetryDelayLayer::with_delays(pool.clone(), &[RETRY_DELAY]),
                state.clone(),
            );
            // `.concurrency` は builder の型を変えるので、枝ごとに組む。
            // `None` は招待メールのワーカーと同じ、同時実行数に上限の無い形
            match concurrency {
                Some(concurrency) => {
                    let worker = job::worker::with_job_layers(
                        builder.concurrency(concurrency),
                        QUEUE_LABEL,
                        retry_delay,
                        state,
                    )
                    .build(probe);
                    Box::pin(async move { worker.run().await })
                }
                None => {
                    let worker =
                        job::worker::with_job_layers(builder, QUEUE_LABEL, retry_delay, state)
                            .build(probe);
                    Box::pin(async move { worker.run().await })
                }
            }
        },
        rx,
    ));
    (tx, handle)
}

/// ジョブを 1 件積み、その行の id を返す
async fn push<Args, Kind>(
    db: &DatabaseConnection,
    storage: &mut PostgresStorage<Args>,
    queue: &str,
    arg: Args,
) -> String
where
    PostgresStorage<Args>: TaskSink<Args, Kind>,
    <PostgresStorage<Args> as Backend>::Error: std::fmt::Debug,
{
    let before = job_ids(db, queue).await;
    storage
        .push_task(job::new_task(arg))
        .await
        .expect("push job");
    job_ids(db, queue)
        .await
        .into_iter()
        .find(|id| !before.contains(id))
        .expect("pushed row")
}

async fn job_ids(db: &DatabaseConnection, queue: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT id FROM apalis.jobs WHERE job_type = $1",
        [queue.into()],
    ))
    .await
    .expect("select jobs")
    .iter()
    .map(|r| r.try_get("", "id").expect("id"))
    .collect()
}

/// 行の (status, attempts, last_result, done_at があるか)
async fn job_row(db: &DatabaseConnection, id: &str) -> (String, i32, String, bool) {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT status, attempts, last_result::text AS last_result, done_at IS NOT NULL AS done \
             FROM apalis.jobs WHERE id = $1",
            [id.into()],
        ))
        .await
        .expect("select job")
        .expect("job row");
    (
        row.try_get("", "status").expect("status"),
        row.try_get("", "attempts").expect("attempts"),
        row.try_get::<Option<String>>("", "last_result")
            .expect("last_result")
            .unwrap_or_default(),
        row.try_get("", "done").expect("done"),
    )
}

/// 行が `status`・`attempts` になるまで待つ。期限が来たら、そのときの行を付けて落とす
async fn wait_for_row(db: &DatabaseConnection, id: &str, status: &str, attempts: i32) {
    let waited = tokio::time::timeout(DEADLINE, async {
        loop {
            let row = job_row(db, id).await;
            if row.0 == status && row.1 == attempts {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    if waited.is_err() {
        panic!(
            "row did not become {status}/{attempts}: {:?}",
            job_row(db, id).await
        );
    }
}

/// 正常なジョブが `count` 件、実行に入るまで待つ
async fn wait_for_runs(runs: &Runs, count: usize) {
    tokio::time::timeout(DEADLINE, async {
        while runs.normal.load(Ordering::SeqCst) < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{count} jobs did not start"));
}

/// キューの行の (status, attempts) を数える
async fn count_rows(db: &DatabaseConnection, ids: &[String], status: &str, attempts: i32) -> usize {
    let mut count = 0;
    for id in ids {
        let row = job_row(db, id).await;
        if row.0 == status && row.1 == attempts {
            count += 1;
        }
    }
    count
}

/// 門で止まったジョブが実行中のまま停止の合図を送り、合図が届いてから全部を解放して、終わるのを待つ
async fn stop_then_release(tx: watch::Sender<bool>, handle: JoinHandle<()>, gate: &Semaphore) {
    let _ = tx.send(true);
    // 合図がワーカーに届く前に解放すると、空いた枠で待っていた行を取ってしまう
    tokio::time::sleep(Duration::from_millis(500)).await;
    gate.add_permits(1000);
    stop_worker(tx, handle).await;
}

async fn stop_worker(tx: watch::Sender<bool>, handle: JoinHandle<()>) {
    let _ = tx.send(true);
    tokio::time::timeout(DEADLINE, handle)
        .await
        .expect("worker did not stop")
        .expect("supervisor join");
}

type PanicHook = dyn Fn(&PanicHookInfo<'_>) + Send + Sync;

/// 本番のフック（`report_panic`）を置き、drop で元へ戻す。
/// 元のフックも呼ぶ（試験の失敗の文言を読めるままにするため）
struct ProductionPanicHook(Arc<PanicHook>);

impl ProductionPanicHook {
    fn install() -> Self {
        let previous: Arc<PanicHook> = Arc::from(std::panic::take_hook());
        let chained = previous.clone();
        std::panic::set_hook(Box::new(move |info| {
            backend::observability::report_panic(info);
            chained(info);
        }));
        Self(previous)
    }
}

impl Drop for ProductionPanicHook {
    fn drop(&mut self) {
        // 巻き戻しの途中で `set_hook` を呼ぶと abort になる
        if !std::thread::panicking() {
            let previous = self.0.clone();
            std::panic::set_hook(Box::new(move |info| previous(info)));
        }
    }
}

/// panic するジョブと正常なジョブ（2 秒かかる）を 1 件ずつ、同じワーカーで動かす。
/// Sentry の Hub はスレッドに紐づくので、current_thread のランタイムでワーカーも同じスレッドで動かす
fn run_panicking_job() -> Vec<Event<'static>> {
    let _watchdog = crate::common::watchdog("panic するジョブの試行が止まること", WATCHDOG);
    sentry::test::with_captured_events(|| {
        let _hook = ProductionPanicHook::install();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(async {
                let app = TestApp::new().await;
                let db = &app.state.db;
                let queue = format!("job_panic_{}", Uuid::new_v4().simple());
                let mut storage = probe_storage(&app, &queue);
                let normal = push(db, &mut storage, &queue, 1).await;
                let panicking = push(db, &mut storage, &queue, PANIC_ARG).await;
                let runs = Arc::new(Runs::default());
                let (tx, handle) = spawn_worker(&app, &queue, storage, runs.clone());

                let max = i32::try_from(job::DEFAULT_MAX_ATTEMPTS).expect("max attempts");
                wait_for_row(db, &panicking, "Failed", max).await;
                wait_for_row(db, &normal, "Done", 1).await;
                // 上限を越えて走り直さないこと、正常なジョブが巻き添えで走り直さないこと
                tokio::time::sleep(SETTLE).await;
                assert_eq!(
                    runs.panicking.load(Ordering::SeqCst),
                    job::DEFAULT_MAX_ATTEMPTS,
                    "panic するジョブの試行の回数"
                );
                assert_eq!(runs.normal.load(Ordering::SeqCst), 1, "正常なジョブの回数");
                // panic した試行も、ほかの失敗と同じく間隔を空けて取り直される
                let started = runs.panicked_at.lock().expect("panicked_at").clone();
                let gaps: Vec<Duration> = started.windows(2).map(|w| w[1] - w[0]).collect();
                assert!(gaps.iter().all(|gap| *gap >= RETRY_DELAY), "{gaps:?}");

                let (status, attempts, last_result, done) = job_row(db, &panicking).await;
                assert_eq!((status.as_str(), attempts), ("Failed", max));
                assert!(done, "止まった行には done_at が入る");
                assert_eq!(last_result, r#"{"Err": "job panicked"}"#);
                assert!(!last_result.contains(SECRET));
                let (status, attempts, _, _) = job_row(db, &normal).await;
                assert_eq!((status.as_str(), attempts), ("Done", 1));

                stop_worker(tx, handle).await;
            });
    })
}

/// 修正前は、panic が世代ごと落として 2 行とも掴まれたまま残り、正常なジョブも完了しない。
/// 層が panic を受け止めても状態を書かなければ、行は Running のまま残る
#[test]
fn panicking_job_stops_at_max_attempts_and_spares_the_others() {
    run_panicking_job();
}

/// 最終的に失敗した panic は 1 件だけ報告され、panic の文言はどの報告にも載らない。
/// 試行ごとの panic は、フックが場所だけを報告する（上限の回数ちょうど）
#[test]
fn final_panic_is_reported_once() {
    let events = run_panicking_job();
    let reports: Vec<_> = events
        .iter()
        .filter(|e| {
            e.message.as_deref() == Some(&format!("apalis job failed after retries: {QUEUE_LABEL}"))
        })
        .collect();
    assert_eq!(reports.len(), 1, "{events:?}");
    // 報告するのは最後の試行。途中の試行で報告すれば、回数が上限に届かない
    assert_eq!(
        reports[0].extra.get("attempts"),
        Some(&serde_json::json!(job::DEFAULT_MAX_ATTEMPTS)),
        "{:?}",
        reports[0]
    );
    let panic_events: Vec<_> = events
        .iter()
        .filter(|e| {
            e.exception
                .iter()
                .any(|x| x.mechanism.as_ref().is_some_and(|m| m.ty == "panic"))
        })
        .collect();
    // panic したスレッドの名前が、例外にひも付いたスレッドとして載る
    for event in &panic_events {
        let thread = event.threads.first().expect("thread");
        assert!(thread.name.is_some(), "{event:?}");
        assert!(thread.id.is_some(), "{event:?}");
        assert_eq!(event.exception[0].thread_id, thread.id, "{event:?}");
    }
    let panics: Vec<_> = panic_events
        .iter()
        .flat_map(|e| e.exception.iter())
        .map(|x| x.value.clone().unwrap_or_default())
        .collect();
    assert_eq!(panics.len(), job::DEFAULT_MAX_ATTEMPTS, "{events:?}");
    for value in &panics {
        assert!(
            value.starts_with(backend::observability::PANIC_MESSAGE_WITHHELD),
            "{value}"
        );
        assert!(value.contains("job_panic_integration.rs"), "{value}");
    }
    assert!(!format!("{events:?}").contains(SECRET), "{events:?}");
}

/// ワーカーは、すぐに走らせる行だけを掴む。掴まれたまま待つ行は、プロセスが落ちるたびに
/// 孤児回収で回数が増え、1 度も走らないまま上限で打ち切られる。
/// 同時実行数（5）を越える 7 件を積み、5 件が走っている間、残り 2 件が Pending で回数 0 のままで
/// あることを見る（取得が 2 行なら、6 件目が掴まれて Pending は 1 件になる）
#[tokio::test]
async fn worker_claims_only_rows_it_runs() {
    let _watchdog = crate::common::watchdog("走らせる行だけを掴むこと", WATCHDOG);
    let app = TestApp::new().await;
    let db = &app.state.db;
    let queue = format!("job_claim_{}", Uuid::new_v4().simple());
    let mut storage = probe_storage(&app, &queue);
    let mut ids = Vec::new();
    for _ in 0..7 {
        ids.push(push(db, &mut storage, &queue, 1).await);
    }
    let runs = Arc::new(Runs::default());
    let (tx, handle) = spawn_worker_with(&app, &queue, storage, runs.clone(), Some(5));

    wait_for_runs(&runs, 5).await;
    assert_eq!(
        count_rows(db, &ids, "Pending", 0).await,
        2,
        "枠の外の行は掴まれない"
    );

    // 対照: 掴まなかった行も、枠が空けば走る
    for id in &ids {
        wait_for_row(db, id, "Done", 1).await;
    }
    stop_worker(tx, handle).await;
}

/// 実行中のジョブが 5 件以上あるときに停止しても、ワーカーは完了を書き込んで終わる。
/// apalis は既定で `batch_size * 4` 件のチャネルで完了を運び、停止中は実行中のジョブが終わるまで
/// チャネルを空にしないので、実行中の件数がチャネルより大きいと完了の送信で止まったままになる
#[tokio::test]
async fn worker_stops_with_more_running_jobs_than_claim_size() {
    const CONCURRENCY: usize = 8;
    let _watchdog = crate::common::watchdog("実行中のジョブが多いときの停止", WATCHDOG);
    let app = TestApp::new().await;
    let db = &app.state.db;
    let queue = format!("job_stop_{}", Uuid::new_v4().simple());
    let mut storage = probe_storage(&app, &queue);
    let mut ids = Vec::new();
    for _ in 0..CONCURRENCY {
        ids.push(push(db, &mut storage, &queue, 1).await);
    }
    let runs = Arc::new(Runs::default());
    let (tx, handle) = spawn_worker_with(&app, &queue, storage, runs.clone(), Some(CONCURRENCY));

    wait_for_runs(&runs, CONCURRENCY).await;
    // 全件が実行中（2 秒の待ち）の間に止める
    stop_worker(tx, handle).await;
    for id in &ids {
        assert_eq!(job_row(db, id).await.0, "Done");
    }
}

/// 枠が埋まっていて待っている行があっても、停止したワーカーは終わり、待っていた行には触らない。
/// 同時実行数 10 で 12 件が実行に入り、13 件目が待っている間に止める。取得が 3 行（チャネル 12 件）
/// だと、13 件目が掴まれ、12 件の完了とロックがチャネルに入り切らずにワーカーが終わらない
#[tokio::test]
async fn worker_stops_while_rows_wait_behind_full_slots() {
    const CONCURRENCY: usize = 10;
    let _watchdog = crate::common::watchdog("待っている行があるときの停止", WATCHDOG);
    let app = TestApp::new().await;
    let db = &app.state.db;
    let queue = format!("job_stop_waiting_{}", Uuid::new_v4().simple());
    let mut storage = probe_storage(&app, &queue);
    let mut ids = Vec::new();
    for _ in 0..CONCURRENCY {
        ids.push(push(db, &mut storage, &queue, 1).await);
    }
    let (runs, gate) = Runs::gated();
    let (tx, handle) = spawn_worker_with(
        &app,
        &queue,
        storage.clone(),
        runs.clone(),
        Some(CONCURRENCY),
    );
    wait_for_runs(&runs, CONCURRENCY).await;
    for _ in 0..3 {
        ids.push(push(db, &mut storage, &queue, 1).await);
    }
    // 1 件ずつ終わらせて、空いた枠に 2 件を入れる。13 件目だけが待つ。まとめて終わらせると、
    // 2 件の完了が次の取得より先に片付き、取得が 3 行でもチャネルに入り切ってしまう
    for started in [CONCURRENCY + 1, CONCURRENCY + 2] {
        gate.add_permits(1);
        wait_for_runs(&runs, started).await;
    }

    stop_then_release(tx, handle, &gate).await;
    assert_eq!(count_rows(db, &ids, "Done", 1).await, CONCURRENCY + 2);
    assert_eq!(
        count_rows(db, &ids, "Pending", 0).await,
        1,
        "待っていた行は掴まれず、回数も増えない"
    );
}

/// 実行に入っていない行の回数は、停止をまたいでも増えない。残りの試行が 1 回の行が 6 件あり、
/// 同時実行数 5 のワーカーが 5 件を走らせている間に止める。待っていた 1 件は、作り直した
/// ワーカーで最後の試行として走る。取得が 2 行だと、掴まれて待っていた行が停止で回数を使い切り、
/// 1 度も走らないまま `job attempts exhausted` で Failed になる
#[tokio::test]
async fn waiting_row_keeps_last_attempt_across_stop() {
    const CONCURRENCY: usize = 5;
    let _watchdog = crate::common::watchdog("待っていた行の回数が停止で増えないこと", WATCHDOG);
    let app = TestApp::new().await;
    let db = &app.state.db;
    let queue = format!("job_last_attempt_{}", Uuid::new_v4().simple());
    let mut storage = probe_storage(&app, &queue);
    let mut ids = Vec::new();
    for _ in 0..CONCURRENCY + 1 {
        ids.push(push(db, &mut storage, &queue, 1).await);
    }
    let max = i32::try_from(job::DEFAULT_MAX_ATTEMPTS).expect("max attempts");
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "UPDATE apalis.jobs SET attempts = $2 WHERE job_type = $1",
        [queue.clone().into(), (max - 1).into()],
    ))
    .await
    .expect("leave one attempt");
    let (runs, gate) = Runs::gated();
    let (tx, handle) = spawn_worker_with(
        &app,
        &queue,
        storage.clone(),
        runs.clone(),
        Some(CONCURRENCY),
    );
    wait_for_runs(&runs, CONCURRENCY).await;

    stop_then_release(tx, handle, &gate).await;
    assert_eq!(count_rows(db, &ids, "Done", max).await, CONCURRENCY);
    assert_eq!(
        count_rows(db, &ids, "Pending", max - 1).await,
        1,
        "待っていた行の回数は増えない"
    );

    // 作り直したワーカーが、待っていた行を最後の試行として走らせる
    let (tx, handle) = spawn_worker_with(&app, &queue, storage, runs.clone(), Some(CONCURRENCY));
    for id in &ids {
        wait_for_row(db, id, "Done", max).await;
    }
    assert_eq!(runs.normal.load(Ordering::SeqCst), CONCURRENCY + 1);
    stop_worker(tx, handle).await;
}

/// 同時実行数に上限の無いワーカー（招待メールと同じ形）は、実行中のジョブが apalis の既定の
/// チャネル（40 件）を越えていても、停止で終わる
#[tokio::test]
async fn unbounded_worker_stops_with_many_running_jobs() {
    const JOBS: usize = 45;
    let _watchdog = crate::common::watchdog("上限の無いワーカーの停止", WATCHDOG);
    let app = TestApp::new().await;
    let db = &app.state.db;
    let queue = format!("job_unbounded_{}", Uuid::new_v4().simple());
    let mut storage = probe_storage(&app, &queue);
    let mut ids = Vec::new();
    for _ in 0..JOBS {
        ids.push(push(db, &mut storage, &queue, 1).await);
    }
    let (runs, gate) = Runs::gated();
    let (tx, handle) = spawn_worker_with(&app, &queue, storage, runs.clone(), None);
    wait_for_runs(&runs, JOBS).await;

    stop_then_release(tx, handle, &gate).await;
    assert_eq!(count_rows(db, &ids, "Done", 1).await, JOBS);
}

/// プロセスの強制終了などで回数を使い切った Pending の行は、ハンドラーを呼ばずに Failed で終える。
/// 対照として、回数の残っているジョブは同じワーカーで最後まで走る（過剰に打ち切らない）
#[tokio::test]
async fn exhausted_pending_row_is_failed_without_running() {
    let _watchdog = crate::common::watchdog("使い切った行が打ち切られること", WATCHDOG);
    let app = TestApp::new().await;
    let db = &app.state.db;
    let queue = format!("job_exhausted_{}", Uuid::new_v4().simple());
    let mut storage = probe_storage(&app, &queue);
    let exhausted = push(db, &mut storage, &queue, PANIC_ARG).await;
    let max = i32::try_from(job::DEFAULT_MAX_ATTEMPTS).expect("max attempts");
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "UPDATE apalis.jobs SET attempts = $2 WHERE id = $1",
        [exhausted.clone().into(), max.into()],
    ))
    .await
    .expect("exhaust attempts");
    let fresh = push(db, &mut storage, &queue, 1).await;
    let runs = Arc::new(Runs::default());
    let (tx, handle) = spawn_worker(&app, &queue, storage, runs.clone());

    wait_for_row(db, &exhausted, "Failed", max).await;
    wait_for_row(db, &fresh, "Done", 1).await;
    tokio::time::sleep(SETTLE).await;

    let (status, attempts, last_result, done) = job_row(db, &exhausted).await;
    assert_eq!((status.as_str(), attempts), ("Failed", max));
    assert!(done, "打ち切った行には done_at が入る");
    assert_eq!(last_result, r#"{"Err": "job attempts exhausted"}"#);
    assert_eq!(
        runs.panicking.load(Ordering::SeqCst),
        0,
        "ハンドラーは呼ばれない"
    );
    assert_eq!(runs.normal.load(Ordering::SeqCst), 1);

    stop_worker(tx, handle).await;
}

/// 次の文のイベントが出たら panic する tracing の層。本番のジョブの中で、ロックや枠を持った後に
/// 必ず通るログを目印にして panic させる（本番のコードに試験用の口を足さない）
struct PanicOnEvent(&'static str);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PanicOnEvent {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut hit = false;
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                hit |= field.name() == "message" && format!("{value:?}") == self.0;
            },
        );
        if hit {
            panic!("{SECRET} exploded at {}", self.0);
        }
    }
}

/// `body` を current_thread のランタイムで動かす。その間 `message` のログが出たら panic する
/// （購読はスレッドに紐づくので、ワーカーも同じスレッドで動かす）
fn run_panicking_at(what: &'static str, message: &'static str, body: impl Future<Output = ()>) {
    use tracing_subscriber::layer::SubscriberExt;
    let _watchdog = crate::common::watchdog(what, WATCHDOG);
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(PanicOnEvent(message)),
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(body);
}

/// 本番と同じ層で `$process` のワーカーを動かす
macro_rules! spawn_job_worker {
    ($app:expr, $queue:expr, $storage:expr, $state:expr, $process:expr) => {
        tokio::spawn(
            job::worker::with_job_layers(
                WorkerBuilder::new(format!("{}-worker", $queue))
                    .backend(job::worker_backend(&$storage, Duration::from_millis(100))),
                QUEUE_LABEL,
                job::RetryDelayLayer::with_delays($app.pg_pool.clone(), &[RETRY_DELAY]),
                $state,
            )
            .build($process)
            .run(),
        )
    };
}

/// 要約のジョブが更新のロックを取った後に panic しても、ロックを放し、試行の上限で Failed になる。
/// 放さないと次の試行が自分のロックを他人のものと見て、積み直して Done で抜け、上限が効かない
#[test]
fn review_summary_panic_releases_the_lock() {
    run_panicking_at(
        "要約のジョブの panic でロックが放されること",
        // 連携の無いプロジェクトで、ロックを取った後の `update_summary` が出すログ
        "no forge integration; skipping review summary",
        async {
            let app = TestApp::new().await;
            let db = &app.state.db;
            let queue = format!("job_panic_summary_{}", Uuid::new_v4().simple());
            let mut storage = PostgresStorage::<job::ReviewSummaryJob>::new(&app.pg_pool)
                .with_config(job::storage_config(&queue));
            let project_id = Uuid::new_v4();
            let pr_number = 1;
            let id = push(
                db,
                &mut storage,
                &queue,
                job::ReviewSummaryJob {
                    project_id,
                    pr_number,
                    repo_owner: String::new(),
                    repo_name: String::new(),
                    host: String::new(),
                    host_url: String::new(),
                },
            )
            .await;
            let handle = spawn_job_worker!(
                app,
                queue,
                storage,
                job_state(&app),
                job::review_summary::process
            );

            let max = i32::try_from(job::DEFAULT_MAX_ATTEMPTS).expect("max attempts");
            wait_for_row(db, &id, "Failed", max).await;
            tokio::time::sleep(SETTLE).await;
            let (status, attempts, last_result, _) = job_row(db, &id).await;
            assert_eq!((status.as_str(), attempts), ("Failed", max));
            assert_eq!(last_result, r#"{"Err": "job panicked"}"#);
            // 連携の無いプロジェクトの鍵のリポジトリは `/`
            let (_, lock_ttl) = service::github::review_summary_queue::remaining_ttl_secs(
                &app.state.redis_client,
                project_id,
                "/",
                pr_number,
            )
            .await
            .expect("lock ttl");
            assert_eq!(lock_ttl, -2, "ロックの鍵は残らない");
            let requeued = db
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "SELECT COUNT(*) AS count FROM apalis.jobs \
                     WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2",
                    [
                        job::review_summary::QUEUE_NAME.into(),
                        format!("%{project_id}%").into(),
                    ],
                ))
                .await
                .expect("count requeued")
                .expect("count row")
                .try_get::<i64>("", "count")
                .expect("count");
            assert_eq!(requeued, 0, "ロックの衝突で積み直した行は無い");
            handle.abort();
        },
    );
}

/// Issue の取り込みのジョブが panic しても、取り込みの枠を返す。
/// 返さないと、ユーザー自身のやり直しまで枠の TTL のあいだ弾かれる
#[test]
fn issue_import_panic_releases_the_slot() {
    run_panicking_at(
        "取り込みのジョブの panic で枠が返ること",
        // GitHub App の無い設定で、枠を持った後の `import_project` が出すログ
        "github app is not configured; skipping issue import",
        async {
            let app = TestApp::new().await;
            let db = &app.state.db;
            let redis = &app.state.redis_client;
            let queue = format!("job_panic_import_{}", Uuid::new_v4().simple());
            let mut storage = PostgresStorage::<job::GithubIssueSyncJob>::new(&app.pg_pool)
                .with_config(job::storage_config(&queue));
            let project_id = Uuid::new_v4();
            let lock_token = service::github::try_acquire_import_slot(redis, project_id)
                .await
                .expect("acquire slot")
                .expect("free slot");
            let id = push(
                db,
                &mut storage,
                &queue,
                job::GithubIssueSyncJob::Import {
                    project_id,
                    lock_token: Some(lock_token),
                },
            )
            .await;
            let mut state = job_state(&app);
            state.settings.github_app = None;
            let handle =
                spawn_job_worker!(app, queue, storage, state, job::github_issue_sync::process);

            let max = i32::try_from(job::DEFAULT_MAX_ATTEMPTS).expect("max attempts");
            wait_for_row(db, &id, "Failed", max).await;
            let (_, _, last_result, _) = job_row(db, &id).await;
            assert_eq!(last_result, r#"{"Err": "job panicked"}"#);
            assert_eq!(
                service::github::get_import_slot_token(redis, project_id)
                    .await
                    .expect("slot token"),
                None,
                "取り込みの枠の鍵は残らない"
            );
            handle.abort();
        },
    );
}
