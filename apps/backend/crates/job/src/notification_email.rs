//! 通知メールの掃き出しループ。
//!
//! 通知の行そのものが送信待ちの行列（outbox）で、`email_queued_at` が立っていて
//! `emailed_at` が NULL の行を拾って送る。立てるのは
//! `service::events::notify`（`notification_settings.email_events`）。
//!
//! ponytail: apalis ではなくループにしたのは、通知を作る service から apalis へは積めない
//! （依存の向きが service → job）ため。待ちが 1 周（30 秒 × 50 件）で捌けなくなったら
//! apalis のキューに載せ替える。

use std::time::Duration;

use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Statement, sea_query::Expr,
};
use tokio::sync::watch;
use tracing::{info, warn};

use entity::{notifications, projects, tasks, tenants, users};
use uuid::Uuid;

use crate::JobState;

/// これを超えたら諦める。SMTP の恒久的な失敗（宛先不正など）で永久に再送しない
pub const MAX_ATTEMPTS: i16 = 5;
/// 掃き出しの間隔
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(30);
/// 1 周で拾う件数
const BATCH_SIZE: u64 = 50;

/// 送信待ちの条件。保持期間の掃除（`notification_retention`）はこれに当たる行を残す。
pub fn pending_condition() -> Condition {
    Condition::all()
        .add(notifications::Column::EmailQueuedAt.is_not_null())
        .add(notifications::Column::EmailedAt.is_null())
        .add(notifications::Column::EmailAttempts.lt(MAX_ATTEMPTS))
}

fn retry_delay(attempt: i16) -> chrono::Duration {
    chrono::Duration::seconds(match attempt {
        1 => 30,
        2 => 5 * 60,
        3 => 30 * 60,
        _ => 2 * 60 * 60,
    })
}

/// 送信権（リース）の長さ。`email_queued_at` をこの先へ進めて、他の掃き出しから隠す
const LEASE_SQL: &str = "now() + interval '2 minutes'";
/// SMTP の送信の期限。リースの残り（延長直後で 2 分）より十分に短くする
const SMTP_TIMEOUT: Duration = Duration::from_secs(30);

/// `email_queued_at` を次に拾える時刻 兼 リースの世代として使う（TASK-649）。
/// 取得・延長・確定・諦め・再試行はすべて `id` と取得した世代と pending の条件で更新し、
/// 0 行なら所有権を失ったものとして扱う。期限は DB の時計で見る。
type Generation = sea_orm::prelude::DateTimeWithTimeZone;

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

const PENDING_SQL: &str =
    "email_queued_at IS NOT NULL AND emailed_at IS NULL AND email_attempts < $MAX";

fn pending_sql() -> String {
    PENDING_SQL.replace("$MAX", &MAX_ATTEMPTS.to_string())
}

/// 期限の来た行を 1 件、`SKIP LOCKED` で掴んでリースを書き、取った行（新しい世代）を返す。
/// 自動コミットの 1 文なので、行ロックは SMTP の間に持ち越さない。
async fn claim(db: &DatabaseConnection, id: Uuid) -> Result<Option<notifications::Model>, DbErr> {
    let pending = pending_sql();
    notifications::Entity::find()
        .from_raw_sql(stmt(
            &format!(
                "UPDATE notifications SET email_queued_at = {LEASE_SQL}
                 WHERE id = (SELECT id FROM notifications
                             WHERE id = $1 AND {pending} AND email_queued_at <= now()
                             FOR UPDATE SKIP LOCKED)
                 RETURNING *"
            ),
            vec![id.into()],
        ))
        .one(db)
        .await
}

/// 世代が一致する間だけ `set` を当てる。当たれば `true`（所有権がある）。
async fn update_owned(
    db: &DatabaseConnection,
    id: Uuid,
    generation: Generation,
    set: &str,
    values: Vec<sea_orm::Value>,
) -> Result<bool, DbErr> {
    let pending = pending_sql();
    let mut binds = vec![id.into(), generation.into()];
    binds.extend(values);
    let result = db
        .execute_raw(stmt(
            &format!(
                "UPDATE notifications SET {set}
                 WHERE id = $1 AND email_queued_at = $2 AND {pending}"
            ),
            binds,
        ))
        .await?;
    Ok(result.rows_affected() == 1)
}

/// 送る直前にリースを延ばす。期限切れや他者の世代では延ばさない。新しい世代を返す。
async fn renew(
    db: &DatabaseConnection,
    id: Uuid,
    generation: Generation,
) -> Result<Option<Generation>, DbErr> {
    let pending = pending_sql();
    let row = db
        .query_one_raw(stmt(
            &format!(
                "UPDATE notifications SET email_queued_at = {LEASE_SQL}
                 WHERE id = $1 AND email_queued_at = $2 AND email_queued_at > now() AND {pending}
                 RETURNING email_queued_at"
            ),
            vec![id.into(), generation.into()],
        ))
        .await?;
    row.map(|row| row.try_get("", "email_queued_at"))
        .transpose()
}

/// 送信待ちを拾って送る。世代の一致で送信済みを確定できた件数を返す。
///
/// 対象の id をロック無しで最大 [`BATCH_SIZE`] 件取り、1 行ごとに `FOR UPDATE SKIP LOCKED`
/// でリース（`email_queued_at` を 2 分先へ）を書いて確定する。SMTP はトランザクションの外で送り、
/// 結果は世代の一致する間だけ書く。リース中に止まった行は、期限の後に別の掃き出しが拾い直す
/// （SMTP の受理の後に確定できなかった行は再送されうる。未達より重複を選ぶ）。
pub async fn send_pending_once(state: &JobState) -> Result<usize, anyhow::Error> {
    let ids: Vec<Uuid> = notifications::Entity::find()
        .filter(pending_condition())
        .filter(Expr::cust("email_queued_at <= now()"))
        .select_only()
        .column(notifications::Column::Id)
        .order_by_asc(notifications::Column::CreatedAt)
        .limit(BATCH_SIZE)
        .into_tuple()
        .all(&state.db)
        .await?;

    let mut sent = 0usize;
    for id in ids {
        let Some(notification) = claim(&state.db, id).await? else {
            continue;
        };
        if send_one(state, &notification).await? {
            sent += 1;
        }
    }
    Ok(sent)
}

/// 送信対象から外す（`email_queued_at` を戻す）。ログインできない利用者、メール未認証の利用者、プロジェクトに
/// 入れなくなった利用者、宛先を組み立てられない通知は送れないので待ち行列から落とす。
async fn abandon(
    db: &DatabaseConnection,
    notification: &notifications::Model,
    generation: Generation,
    reason: &str,
) -> Result<(), anyhow::Error> {
    warn!(
        notification_id = %notification.id,
        reason,
        "skip notification email"
    );
    update_owned(
        db,
        notification.id,
        generation,
        "email_queued_at = NULL",
        vec![],
    )
    .await?;
    Ok(())
}

/// リースを取った 1 件を送る。送れて、その確定を書けたら `true`。
///
/// DB の失敗は `?` で呼び出し元へ伝播する（掃き出し全体を止める。リースは期限で戻る）。
/// SMTP の失敗だけは試行回数を進めて `false` を返し、他の行の送信を続ける。
async fn send_one(
    state: &JobState,
    notification: &notifications::Model,
) -> Result<bool, anyhow::Error> {
    let db = &state.db;
    let Some(generation) = notification.email_queued_at else {
        return Ok(false);
    };
    let Some(user) = users::Entity::find_by_id(notification.user_id)
        .one(db)
        .await?
    else {
        abandon(db, notification, generation, "user not found").await?;
        return Ok(false);
    };
    // ログインできない利用者（停止中・削除済みの墓標・BOT）へは送らない。積んだ後に停止された
    // 場合も、ここ（送る直前）で今の行を見て止める。判定はログインを止めるのと同じ関数
    if !user.can_log_in() {
        abandon(db, notification, generation, "user cannot log in").await?;
        return Ok(false);
    }
    // 未認証のアドレスへは送らない（本人のものか確かめられていない）
    if !user.email_verified {
        abandon(db, notification, generation, "email not verified").await?;
        return Ok(false);
    }
    let Some(project_id) = notification.project_id else {
        abandon(db, notification, generation, "notification has no project").await?;
        return Ok(false);
    };
    let Some(project) = projects::Entity::find_by_id(project_id).one(db).await? else {
        abandon(db, notification, generation, "project not found").await?;
        return Ok(false);
    };
    let Some(tenant) = tenants::Entity::find_by_id(project.tenant_id)
        .one(db)
        .await?
    else {
        abandon(db, notification, generation, "tenant not found").await?;
        return Ok(false);
    };
    // 通知を作った後にテナントやプロジェクトから外れていたら送らない。
    // 一覧 API で見えなくなった通知の内容をメールで届けないため、作成時と同じ判定を今の DB で行う
    if !service::notifications::is_notifiable_user(db, &project, &tenant, user.id).await? {
        abandon(
            db,
            notification,
            generation,
            "user can no longer access the project",
        )
        .await?;
        return Ok(false);
    }
    let task = match notification.task_id {
        Some(task_id) => tasks::Entity::find_by_id(task_id).one(db).await?,
        None => None,
    };

    let mail = service::notification_email::render(
        notification,
        task.as_ref(),
        &project,
        &tenant,
        &state.settings.email_verification_app_url,
    );
    // 準備の間にリースが切れていたら（別の掃き出しが拾い直しうる）送らない
    let Some(generation) = renew(db, notification.id, generation).await? else {
        warn!(notification_id = %notification.id, "notification email lease lost before sending");
        return Ok(false);
    };
    let result = match tokio::time::timeout(
        SMTP_TIMEOUT,
        state
            .smtp_client
            .send_email(&user.email, &mail.subject, &mail.text, Some(&mail.html)),
    )
    .await
    {
        Ok(result) => result.map_err(|e| anyhow::anyhow!("send notification email: {e}")),
        Err(_) => Err(anyhow::anyhow!("send notification email: timed out")),
    };

    match result {
        Ok(()) => {
            let confirmed = update_owned(
                db,
                notification.id,
                generation,
                "emailed_at = now()",
                vec![],
            )
            .await?;
            if !confirmed {
                warn!(notification_id = %notification.id, "notification email sent after the lease was lost");
            }
            Ok(confirmed)
        }
        Err(error) => {
            let attempts = notification.email_attempts + 1;
            // 打ち止めたら待ち行列から落とす（NULL = 送らない。送信待ちの部分インデックスにも残さない）
            let next: Option<Generation> = (attempts < MAX_ATTEMPTS)
                .then(|| (chrono::Utc::now() + retry_delay(attempts)).into());
            update_owned(
                db,
                notification.id,
                generation,
                "email_attempts = $3, email_queued_at = $4",
                vec![attempts.into(), next.into()],
            )
            .await?;
            if attempts >= MAX_ATTEMPTS {
                warn!(notification_id = %notification.id, attempts, %error, "notification email gave up");
            } else {
                warn!(notification_id = %notification.id, attempts, %error, "notification email failed");
            }
            Ok(false)
        }
    }
}

/// 掃き出しを [`SWEEP_INTERVAL`] ごとに回す。shutdown で抜ける。
pub async fn run_sweeper(state: JobState, mut shutdown: watch::Receiver<bool>) {
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => match crate::supervise::catch_tick("notification_email", send_pending_once(&state)).await {
                Some(Ok(0)) | None => {}
                Some(Ok(n)) => info!(count = n, "notification emails sent"),
                Some(Err(e)) => warn!(error = %e, "notification email sweep failed"),
            },
            _ = shutdown.changed() => break,
        }
    }
}
