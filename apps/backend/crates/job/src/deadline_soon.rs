//! 期限の近いタスクを担当者とウォッチャーへ知らせるバッチ（`deadline_soon`。
//! `docs/dev/features/tasks/5.notifications.md`）。
//!
//! 仮締め（`soft_deadline`）と Deadline（`hard_deadline`）を別々に見て、24 時間以内に
//! 入ったものを `payload.kind = "soft" | "hard"` の通知にする。同じ宛先・タスク・kind・期限の
//! 通知が既にあれば送らない（期限を変えると `payload.deadline` が変わるので送り直す）。
//! 「確認してから作る」は排他でなく、起動直後の初回のように複数インスタンスが同時に走ると
//! 二重に入る。そこで Redis のロック（[`LOCK_KEY`]）を取れた 1 つだけが走査する。
//! DB の一意制約・部分インデックスは使わない。

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use sea_orm::prelude::Uuid;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};
use tokio::sync::watch;
use tracing::{info, warn};

use common::cache::redis::RedisConnection;
use common::error::AppError;
use common::notifications::TYPE_DEADLINE_SOON;
use entity::{notifications, project_statuses, projects, task_assignees, task_watchers, tasks};
use service::events::notify::{BatchNotification, DeadlineSoonNotification, notify_deadline_soon};
use service::notifications::notifiable_user_ids;

use crate::JobState;

/// 走らせる間隔。最初の 1 回は起動直後に走る（`tokio::time::interval` の初回 tick は即時）
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// 期限がこの長さ以内に入ったら知らせる
const WINDOW: chrono::Duration = chrono::Duration::hours(24);

/// 対象のタスクを一度に読む件数（判定時刻を固定したまま、id の順に分けて読む）
const PAGE_SIZE: u64 = 500;

/// 走査を 1 インスタンスに絞るロック
pub const LOCK_KEY: &str = "deadline_soon:sweep_lock";

/// ロックの TTL。走査の途中で落ちても、次の回（[`SWEEP_INTERVAL`] 後）までには明ける
const LOCK_TTL_SECS: u64 = 10 * 60;

/// 取得時の値が現在値と一致するときだけ消す（TTL 切れの後に別インスタンスが取ったロックを消さない）
static RELEASE_LOCK_SCRIPT: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r#"
        if redis.call('GET', KEYS[1]) == ARGV[1] then
            return redis.call('DEL', KEYS[1])
        end
        return 0
        "#,
    )
});

/// ロックを取って期限の近いタスクを 1 回走査し、作った通知の件数を返す。
/// 他のインスタンスが走査中なら何もせず 0 を返す。
pub async fn send_once(state: &JobState) -> Result<u64, AppError> {
    let Some(token) = try_lock(&state.redis_client).await? else {
        return Ok(0);
    };
    let sent = send_at(&state.db, Utc::now()).await;
    let released = unlock(&state.redis_client, &token).await;
    // 走査の失敗を先に返す。解放の失敗は TTL で明けるが、握り潰さずに返す
    let sent = sent?;
    released?;
    Ok(sent)
}

/// `SET LOCK_KEY <uuid> NX EX LOCK_TTL_SECS`。取れたら uuid を返す。
async fn try_lock(redis: &RedisConnection) -> Result<Option<String>, anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let token = Uuid::new_v4().to_string();
    let acquired: Option<String> = redis::cmd("SET")
        .arg(LOCK_KEY)
        .arg(&token)
        .arg("NX")
        .arg("EX")
        .arg(LOCK_TTL_SECS)
        .query_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis SET NX deadline_soon lock: {e}"))?;
    Ok(acquired.map(|_| token))
}

async fn unlock(redis: &RedisConnection, token: &str) -> Result<(), anyhow::Error> {
    let mut conn = redis
        .conn
        .acquire()
        .await
        .map_err(|e| anyhow::anyhow!("redis acquire: {e}"))?;
    let _: i32 = RELEASE_LOCK_SCRIPT
        .key(LOCK_KEY)
        .arg(token)
        .invoke_async(&mut conn)
        .await
        .map_err(|e| anyhow::anyhow!("redis release deadline_soon lock script: {e}"))?;
    Ok(())
}

/// shutdown まで [`SWEEP_INTERVAL`] ごとに [`send_once`] を回す。
pub async fn run_sweeper(state: JobState, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => match crate::supervise::catch_tick("deadline_soon", send_once(&state)).await {
                Some(Ok(0)) | None => {}
                Some(Ok(n)) => info!(count = n, "deadline_soon notifications sent"),
                Some(Err(e)) => warn!(error = ?e, "deadline_soon sweep failed"),
            },
            _ = shutdown.changed() => break,
        }
    }
}

/// ロックを取らずに `now` 時点で 1 回走査する。作った件数を返す。
///
/// 対象のタスクは判定時刻 `now` を固定したまま、id の順に [`PAGE_SIZE`] 件ずつ読む（TASK-629）。
/// 頁の大きさを変えて撃つときは [`send_at_paged`]。
/// 頁ごとに、担当者・ウォッチャー・送信済みの通知をタスクの id でまとめて読み、通知できる利用者は
/// プロジェクトごとに一度だけ読む。通知設定と作成は [`notify_deadline_soon`] がまとめる。
pub async fn send_at<C: ConnectionTrait>(db: &C, now: DateTime<Utc>) -> Result<u64, AppError> {
    send_at_paged(db, now, PAGE_SIZE).await
}

/// [`send_at`] と同じ走査を、対象のタスクを `page_size` 件ずつ読んで行う（頁の境界の試験のため）。
pub async fn send_at_paged<C: ConnectionTrait>(
    db: &C,
    now: DateTime<Utc>,
    page_size: u64,
) -> Result<u64, AppError> {
    let until = now + WINDOW;
    let in_window = |col: tasks::Column| Condition::all().add(col.gt(now)).add(col.lte(until));
    let mut notifiable: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
    let mut after: Option<Uuid> = None;
    let mut sent = 0;
    loop {
        let mut query = tasks::Entity::find()
            .inner_join(project_statuses::Entity)
            .filter(
                project_statuses::Column::Category
                    .ne(entity::project_statuses::StatusCategory::Done),
            )
            .filter(tasks::Column::DeletedAt.is_null())
            .filter(tasks::Column::IsArchived.eq(false))
            .filter(
                Condition::any()
                    .add(in_window(tasks::Column::SoftDeadline))
                    .add(in_window(tasks::Column::HardDeadline)),
            );
        if let Some(after) = after {
            query = query.filter(tasks::Column::Id.gt(after));
        }
        let page = query
            .order_by_asc(tasks::Column::Id)
            .limit(page_size)
            .find_also_related(projects::Entity)
            .all(db)
            .await?;
        let Some((last, _)) = page.last() else { break };
        after = Some(last.id);
        let full = page.len() as u64 == page_size;
        sent += send_page(db, now, until, page, &mut notifiable).await?;
        if !full {
            break;
        }
    }
    Ok(sent)
}

/// 1 頁ぶんのタスクの通知を作る。
async fn send_page<C: ConnectionTrait>(
    db: &C,
    now: DateTime<Utc>,
    until: DateTime<Utc>,
    page: Vec<(tasks::Model, Option<projects::Model>)>,
    notifiable: &mut HashMap<Uuid, HashSet<Uuid>>,
) -> Result<u64, AppError> {
    let task_ids: Vec<Uuid> = page.iter().map(|(task, _)| task.id).collect();
    let mut followers: HashMap<Uuid, HashSet<Uuid>> = HashMap::new();
    for row in task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.is_in(task_ids.iter().copied()))
        .all(db)
        .await?
    {
        followers
            .entry(row.task_id)
            .or_default()
            .insert(row.user_id);
    }
    for row in task_watchers::Entity::find()
        .filter(task_watchers::Column::TaskId.is_in(task_ids.iter().copied()))
        .all(db)
        .await?
    {
        followers
            .entry(row.task_id)
            .or_default()
            .insert(row.user_id);
    }
    let already = already_sent(db, &task_ids).await?;

    let mut by_project: HashMap<Uuid, Vec<BatchNotification>> = HashMap::new();
    for (task, project) in page {
        let Some(project) = project else { continue };
        let allowed = match notifiable.entry(project.id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(notifiable_user_ids(db, project.id).await?),
        };
        let recipients: Vec<Uuid> = followers
            .get(&task.id)
            .into_iter()
            .flatten()
            .copied()
            .filter(|user_id| allowed.contains(user_id))
            .collect();

        for (kind, deadline) in [("soft", task.soft_deadline), ("hard", task.hard_deadline)] {
            let Some(deadline) = deadline.map(|d| d.with_timezone(&Utc)) else {
                continue;
            };
            if deadline <= now || deadline > until {
                continue;
            }
            let deadline = deadline.to_rfc3339_opts(SecondsFormat::AutoSi, true);
            for &user_id in &recipients {
                if already.contains(&(user_id, task.id, kind.to_string(), deadline.clone())) {
                    continue;
                }
                by_project
                    .entry(project.id)
                    .or_default()
                    .push(BatchNotification {
                        user_id,
                        task_id: Some(task.id),
                        payload: DeadlineSoonNotification {
                            task_id: task.id,
                            seq_key: format!("{}-{}", project.key, task.seq_id),
                            title: task.title.clone(),
                            kind: kind.to_string(),
                            deadline: deadline.clone(),
                        },
                    });
            }
        }
    }

    let mut sent = 0;
    for (project_id, items) in by_project {
        sent += notify_deadline_soon(db, project_id, items).await?;
    }
    Ok(sent)
}

/// 送信済みの通知の鍵（宛先, タスク, kind, 期限）
type SentKey = (Uuid, Uuid, String, String);

/// 通知の行から読む（宛先, タスク, payload の kind, payload の期限）
type SentRow = (Uuid, Option<Uuid>, Option<String>, Option<String>);

/// 渡したタスクの既にある `deadline_soon` 通知の（宛先, タスク, kind, 期限）。
/// 同じ宛先・タスク・kind・期限の通知があれば送らない（期限を変えると送り直す）。
async fn already_sent<C: ConnectionTrait>(
    db: &C,
    task_ids: &[Uuid],
) -> Result<HashSet<SentKey>, AppError> {
    let rows: Vec<SentRow> = notifications::Entity::find()
        .select_only()
        .column(notifications::Column::UserId)
        .column(notifications::Column::TaskId)
        .column_as(Expr::cust("payload ->> 'kind'"), "kind")
        .column_as(Expr::cust("payload ->> 'deadline'"), "deadline")
        .filter(notifications::Column::NotificationType.eq(TYPE_DEADLINE_SOON))
        .filter(notifications::Column::TaskId.is_in(task_ids.iter().copied()))
        .into_tuple()
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(user_id, task_id, kind, deadline)| {
            Some((user_id, task_id?, kind?, deadline?))
        })
        .collect())
}
