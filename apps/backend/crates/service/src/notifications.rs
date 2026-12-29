use crate::db_handle::DbConn;
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, prelude::Uuid,
};
use std::collections::{HashMap, HashSet};

use crate::error::AppError;
use entity::{
    notification_settings, oauth_connections, projects, reviews, task_watchers, tenants, users,
};

// 定数本体は common へ移動（DTO からも参照するため）。既存の参照パス互換用に再公開。
pub use common::notifications::{
    DEFAULT_DISCORD_MENTION, DEFAULT_IN_APP_EVENTS, KNOWN_EVENT_TYPES, TYPE_ASSIGNED,
    TYPE_COMMENT_ADDED, TYPE_MENTIONED, TYPE_PR_MERGED, TYPE_REVIEW_FINDING_CHANGED,
    TYPE_REVIEW_ROUND_ANY, TYPE_REVIEW_ROUND_CREATED, TYPE_STATUS_CHANGED,
};

pub async fn ensure_watcher<C: DbConn>(
    db: &C,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    task_watchers::Entity::insert(task_watchers::ActiveModel {
        task_id: Set(task_id),
        user_id: Set(user_id),
        created_at: Set(chrono::Utc::now().into()),
    })
    .on_conflict(
        OnConflict::columns([task_watchers::Column::TaskId, task_watchers::Column::UserId])
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

pub async fn in_app_enabled<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    project_id: Uuid,
    event_type: &str,
) -> Result<bool, AppError> {
    let settings = notification_settings::Entity::find()
        .filter(notification_settings::Column::UserId.eq(user_id))
        .filter(notification_settings::Column::ProjectId.eq(project_id))
        .one(db)
        .await?;

    let events: Vec<String> = match settings {
        Some(s) => s.in_app_events,
        None => DEFAULT_IN_APP_EVENTS
            .iter()
            .map(|e| (*e).to_string())
            .collect(),
    };
    Ok(events.iter().any(|e| e == event_type))
}

/// メール通知が有効か。設定行が無ければ無効（`email_events` の既定は空）。
pub(crate) async fn email_enabled<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    project_id: Uuid,
    event_type: &str,
) -> Result<bool, AppError> {
    Ok(notification_settings::Entity::find()
        .filter(notification_settings::Column::UserId.eq(user_id))
        .filter(notification_settings::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .is_some_and(|s| {
            s.email_events.iter().any(|e| {
                e == event_type
                    || (event_type == TYPE_REVIEW_ROUND_CREATED && e == TYPE_REVIEW_ROUND_ANY)
            })
        }))
}

/// 宛先の通知設定を 1 本で読む（TASK-648）。行の無い宛先は含まない（既定の扱いは
/// [`in_app_allows`] / [`email_allows`] が持つ。明示の空配列と行の欠落は区別する）。
pub(crate) async fn settings_for<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    user_ids: &[Uuid],
) -> Result<HashMap<Uuid, notification_settings::Model>, AppError> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::new();
    for chunk in user_ids.chunks(BATCH_ROWS) {
        out.extend(
            notification_settings::Entity::find()
                .filter(notification_settings::Column::ProjectId.eq(project_id))
                .filter(notification_settings::Column::UserId.is_in(chunk.iter().copied()))
                .all(db)
                .await?
                .into_iter()
                .map(|row| (row.user_id, row)),
        );
    }
    Ok(out)
}

/// [`in_app_enabled`] と同じ決まり（行が無ければ `DEFAULT_IN_APP_EVENTS`）
pub(crate) fn in_app_allows(
    settings: Option<&notification_settings::Model>,
    event_type: &str,
) -> bool {
    match settings {
        Some(s) => s.in_app_events.iter().any(|e| e == event_type),
        None => DEFAULT_IN_APP_EVENTS.contains(&event_type),
    }
}

/// [`email_enabled`] と同じ決まり（行が無ければ無効。`review_round_any` はラウンドの起票だけ）
pub(crate) fn email_allows(
    settings: Option<&notification_settings::Model>,
    event_type: &str,
) -> bool {
    settings.is_some_and(|s| {
        s.email_events.iter().any(|e| {
            e == event_type
                || (event_type == TYPE_REVIEW_ROUND_CREATED && e == TYPE_REVIEW_ROUND_ANY)
        })
    })
}

/// Discord のレビュー Webhook でメンションしてよいか（行が無ければ `DEFAULT_DISCORD_MENTION`）
fn discord_mention_allows(settings: Option<&notification_settings::Model>) -> bool {
    settings.map_or(DEFAULT_DISCORD_MENTION, |s| s.discord_mention)
}

/// 1 文に載せる行数。notifications は 1 行 11 個の bind なので、上限（65535）に余裕がある
pub(crate) const BATCH_ROWS: usize = 1000;

/// そのプロジェクトの通知を受け取ってよい利用者。
///
/// プロジェクトに入れないユーザーには通知しない。テナントのオーナーと、共有プロジェクトの
/// テナント `Admin` は `project_members` に入っていなくても受け取る。
pub async fn notifiable_user_ids<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    crate::access::project_accessible_user_ids(db, project_id).await
}

/// 1 人が [`notifiable_user_ids`] に入るか（TASK-649）。全員の集合を作らず、
/// 取得済みのプロジェクト・テナントと EXISTS 1 往復で決める。
///
/// テナントに在籍し、[`crate::access::tenant_member_can_enter`] を満たす人。個人プロジェクトで
/// 明示メンバーが誰もいなければ、本人（`personal_owner_id`）は在籍を問わず可。
pub async fn is_notifiable_user<C: ConnectionTrait>(
    db: &C,
    project: &projects::Model,
    tenant: &tenants::Model,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let row = db
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT (SELECT role FROM tenant_members WHERE tenant_id = $1 AND user_id = $2) AS role,
                    EXISTS (SELECT 1 FROM project_members WHERE project_id = $3 AND user_id = $2) AS listed,
                    EXISTS (SELECT 1 FROM project_members WHERE project_id = $3) AS any_listed",
            [tenant.id.into(), user_id.into(), project.id.into()],
        ))
        .await?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("notifiable check returned no row")))?;
    let role: Option<entity::tenant_members::TenantRole> = row.try_get("", "role")?;
    let listed: bool = row.try_get("", "listed")?;
    let any_listed: bool = row.try_get("", "any_listed")?;
    if !any_listed && project.personal_owner_id == Some(user_id) {
        return Ok(true);
    }
    Ok(role.is_some_and(|role| {
        crate::access::tenant_member_can_enter(project, &role, user_id, listed)
    }))
}

/// `user_ids` のうち、ログインできる利用者（[`users::Model::can_log_in`]）だけを返す。
///
/// 通知メールの宛先から、停止中・削除済みの墓標・BOT を外すのに使う。1 本の SELECT で足りる。
pub async fn users_who_can_log_in<C: ConnectionTrait>(
    db: &C,
    user_ids: &[Uuid],
) -> Result<std::collections::HashSet<Uuid>, AppError> {
    if user_ids.is_empty() {
        return Ok(Default::default());
    }
    Ok(users::Entity::find()
        .filter(users::Column::Id.is_in(user_ids.to_vec()))
        .all(db)
        .await?
        .into_iter()
        .filter(users::Model::can_log_in)
        .map(|user| user.id)
        .collect())
}

/// メンション通知の `payload.source` が説明文のものであることを示す値。
pub const PAYLOAD_SOURCE_TASK_DESCRIPTION: &str = "task_description";

/// 表示名。消えた利用者を参照している通知でも本題（何が起きたか）は出す。
pub(crate) async fn username<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
) -> Result<String, AppError> {
    Ok(users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .map(|u| u.username)
        .unwrap_or_else(|| "unknown".into()))
}

/// `review_round_any` を明示的に入れている購読者。
///
/// 設定で ON にした人なので、`in_app_enabled` は重ねて見ない
/// （`review_round_any` 自体は通知種別ではなく受信者の印）。
async fn round_subscribers<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    Ok(notification_settings::Entity::find()
        .filter(notification_settings::Column::ProjectId.eq(project_id))
        .all(db)
        .await?
        .into_iter()
        .filter(|row| row.in_app_events.iter().any(|e| e == TYPE_REVIEW_ROUND_ANY))
        .map(|row| row.user_id)
        .collect())
}

/// レビュー通知と Discord メンションの宛先候補を揃えて引く。
///
/// 返り値は `(宛先一覧, review_round_any の購読者集合)`。操作した本人と、
/// そのプロジェクトに入れない利用者は落とす。
pub(crate) async fn review_recipients<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    actor_id: Option<Uuid>,
    include_round_subscribers: bool,
) -> Result<(Vec<Uuid>, HashSet<Uuid>), AppError> {
    let participants = crate::reviews::review_participants(db, review).await?;
    let subscribers = if include_round_subscribers {
        round_subscribers(db, review.project_id).await?
    } else {
        HashSet::new()
    };
    let notifiable = notifiable_user_ids(db, review.project_id).await?;
    let recipients = participants
        .union(&subscribers)
        .copied()
        .filter(|user_id| Some(*user_id) != actor_id && notifiable.contains(user_id))
        .collect();
    Ok((recipients, subscribers))
}

/// 同じ PR のラウンドの作成者。再レビュー待ちの宛先で、修正を確認できない修正者と
/// PR の作者は入れない。操作した本人と、そのプロジェクトに入れない利用者は落とす。
pub(crate) async fn review_round_authors<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    actor_id: Option<Uuid>,
) -> Result<Vec<Uuid>, AppError> {
    let authors: HashSet<Uuid> = reviews::Entity::find()
        .filter(reviews::Column::ProjectId.eq(review.project_id))
        .filter(reviews::Column::PullRequestId.eq(review.pull_request_id))
        .all(db)
        .await?
        .into_iter()
        .map(|round| round.reviewer_id)
        .collect();
    let notifiable = notifiable_user_ids(db, review.project_id).await?;
    Ok(authors
        .into_iter()
        .filter(|user_id| Some(*user_id) != actor_id && notifiable.contains(user_id))
        .collect())
}

/// `recipients` のうち、Discord Webhook でメンションする人の Discord 利用者 ID（snowflake）を返す。
pub(crate) async fn discord_mentions<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    recipients: Vec<Uuid>,
) -> Result<Vec<String>, AppError> {
    if recipients.is_empty() {
        return Ok(Vec::new());
    }
    let settings = settings_for(db, project_id, &recipients).await?;
    let enabled: Vec<Uuid> = recipients
        .into_iter()
        .filter(|user_id| discord_mention_allows(settings.get(user_id)))
        .collect();
    if enabled.is_empty() {
        return Ok(Vec::new());
    }
    let mut discord_ids: Vec<String> = oauth_connections::Entity::find()
        .filter(oauth_connections::Column::Provider.eq(crate::oauth::DISCORD_PROVIDER))
        .filter(oauth_connections::Column::UserId.is_in(enabled))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.provider_user_id)
        .filter(|id| crate::webhooks::is_discord_snowflake(id))
        .collect();
    discord_ids.sort();
    discord_ids.dedup();
    Ok(discord_ids)
}
