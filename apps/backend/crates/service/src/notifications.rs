use sea_orm::entity::prelude::Json;
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    prelude::Uuid,
};
use std::collections::{HashMap, HashSet};

use crate::error::AppError;
use entity::review_findings::{FindingSeverity, FindingState};
use entity::{
    forge_pull_request_links, forge_pull_requests, notification_settings, notifications,
    oauth_connections, projects, review_findings, reviews, task_assignees, task_watchers, tasks,
    tenants, users,
};

// 定数本体は common へ移動（DTO からも参照するため）。既存の参照パス互換用に再公開。
pub use common::notifications::{
    DEFAULT_DISCORD_MENTION, DEFAULT_IN_APP_EVENTS, KNOWN_EVENT_TYPES, TYPE_ASSIGNED,
    TYPE_COMMENT_ADDED, TYPE_MENTIONED, TYPE_PR_MERGED, TYPE_REVIEW_FINDING_CHANGED,
    TYPE_REVIEW_ROUND_ANY, TYPE_REVIEW_ROUND_CREATED, TYPE_STATUS_CHANGED,
};

pub async fn ensure_watcher<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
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
async fn email_enabled<C: ConnectionTrait>(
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
async fn settings_for<C: ConnectionTrait>(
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
fn in_app_allows(settings: Option<&notification_settings::Model>, event_type: &str) -> bool {
    match settings {
        Some(s) => s.in_app_events.iter().any(|e| e == event_type),
        None => DEFAULT_IN_APP_EVENTS.contains(&event_type),
    }
}

/// [`email_enabled`] と同じ決まり（行が無ければ無効。`review_round_any` はラウンドの起票だけ）
fn email_allows(settings: Option<&notification_settings::Model>, event_type: &str) -> bool {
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
const BATCH_ROWS: usize = 1000;

/// これから作る通知 1 件。種別と payload は呼び出しで共通
struct NewNotification {
    user_id: Uuid,
    project_id: Uuid,
    task_id: Option<Uuid>,
    email: bool,
}

/// 通知をまとめて INSERT する。空なら何もしない。呼び出し元の接続（トランザクション）の上で行う
async fn insert_notifications<C: ConnectionTrait>(
    db: &C,
    notification_type: &str,
    payload: &Json,
    rows: Vec<NewNotification>,
) -> Result<(), AppError> {
    let now = chrono::Utc::now();
    let models: Vec<notifications::ActiveModel> = rows
        .into_iter()
        .map(|row| notifications::ActiveModel {
            id: Set(Uuid::new_v4()),
            user_id: Set(row.user_id),
            task_id: Set(row.task_id),
            project_id: Set(Some(row.project_id)),
            notification_type: Set(notification_type.to_string()),
            payload: Set(payload.clone()),
            read_at: Set(None),
            created_at: Set(now.into()),
            email_queued_at: Set(row.email.then(|| now.into())),
            emailed_at: Set(None),
            email_attempts: Set(0),
        })
        .collect();
    for chunk in models.chunks(BATCH_ROWS) {
        notifications::Entity::insert_many(chunk.to_vec())
            .exec_without_returning(db)
            .await?;
    }
    Ok(())
}

/// 宛先ごとに payload の違う通知 1 件（[`create_notifications_if_enabled`] に渡す）
pub struct BatchNotification {
    pub user_id: Uuid,
    pub task_id: Option<Uuid>,
    pub payload: Json,
}

/// 一つのプロジェクトの、宛先ごとに payload の違う通知を、in-app が有効な宛先にだけまとめて作る
/// （TASK-629。期限の近いタスクの走査が使う）。作った件数を返す。
///
/// 決まりは 1 件ずつの [`in_app_enabled`]・[`create_notification`] と同じ: 設定の行が無ければ
/// `DEFAULT_IN_APP_EVENTS`、`email_events` に入っていればメールの outbox（`email_queued_at`）を立てる。
/// 設定は 1 本（[`BATCH_ROWS`] ごと）で読み、INSERT もまとめる。
pub async fn create_notifications_if_enabled<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    notification_type: &str,
    items: Vec<BatchNotification>,
) -> Result<u64, AppError> {
    let mut user_ids: Vec<Uuid> = items.iter().map(|item| item.user_id).collect();
    user_ids.sort();
    user_ids.dedup();
    let settings = settings_for(db, project_id, &user_ids).await?;
    let now = chrono::Utc::now();
    let models: Vec<notifications::ActiveModel> = items
        .into_iter()
        .filter_map(|item| {
            let row = settings.get(&item.user_id);
            in_app_allows(row, notification_type).then(|| notifications::ActiveModel {
                id: Set(Uuid::new_v4()),
                user_id: Set(item.user_id),
                task_id: Set(item.task_id),
                project_id: Set(Some(project_id)),
                notification_type: Set(notification_type.to_string()),
                payload: Set(item.payload),
                read_at: Set(None),
                created_at: Set(now.into()),
                email_queued_at: Set(email_allows(row, notification_type).then(|| now.into())),
                emailed_at: Set(None),
                email_attempts: Set(0),
            })
        })
        .collect();
    let created = models.len() as u64;
    for chunk in models.chunks(BATCH_ROWS) {
        notifications::Entity::insert_many(chunk.to_vec())
            .exec_without_returning(db)
            .await?;
    }
    Ok(created)
}

/// 宛先（重複なし・順序どおり）のうち in-app が有効な人へ通知を作り、作った宛先を返す。
/// `always_in_app` に入っている人は in-app の設定を見ない（`review_round_any` の購読者）
async fn notify_users_if_enabled<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Option<Uuid>,
    user_ids: &[Uuid],
    always_in_app: &HashSet<Uuid>,
    notification_type: &str,
    payload: &Json,
) -> Result<Vec<Uuid>, AppError> {
    let settings = settings_for(db, project_id, user_ids).await?;
    let mut notified = Vec::new();
    let mut rows = Vec::new();
    for user_id in user_ids {
        let row = settings.get(user_id);
        if !always_in_app.contains(user_id) && !in_app_allows(row, notification_type) {
            continue;
        }
        notified.push(*user_id);
        rows.push(NewNotification {
            user_id: *user_id,
            project_id,
            task_id,
            email: email_allows(row, notification_type),
        });
    }
    insert_notifications(db, notification_type, payload, rows).await?;
    Ok(notified)
}

/// `project_id` は通知の可視性の判定に使う（読み取り API が「入れないプロジェクトの
/// 通知」を落とす）。タスクに紐づかないレビュー通知も判定できるよう、`task_id` とは別に持つ。
///
/// `email_events` に入っている種別なら `email_queued_at` を立てる。通知の行そのものが
/// メールの outbox で、`job::notification_email` の掃き出しループが拾って送る。
pub async fn create_notification<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    project_id: Option<Uuid>,
    task_id: Option<Uuid>,
    notification_type: &str,
    payload: Json,
) -> Result<(), AppError> {
    let now = chrono::Utc::now();
    let email_queued_at = match project_id {
        Some(project_id) if email_enabled(db, user_id, project_id, notification_type).await? => {
            Some(now.into())
        }
        _ => None,
    };
    notifications::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        task_id: Set(task_id),
        project_id: Set(project_id),
        notification_type: Set(notification_type.to_string()),
        payload: Set(payload),
        read_at: Set(None),
        created_at: Set(now.into()),
        email_queued_at: Set(email_queued_at),
        emailed_at: Set(None),
        email_attempts: Set(0),
    }
    .insert(db)
    .await?;
    Ok(())
}

async fn notify_user_if_enabled<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    notification_type: &str,
    payload: Json,
) -> Result<(), AppError> {
    notify_users_if_enabled(
        db,
        project_id,
        Some(task_id),
        &[user_id],
        &HashSet::new(),
        notification_type,
        &payload,
    )
    .await?;
    Ok(())
}

pub async fn notify_assigned<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    assignee_id: Uuid,
    assigned_by: Uuid,
    role: &str,
) -> Result<(), AppError> {
    ensure_watcher(db, task_id, assignee_id).await?;
    // 自分で自分を担当にしたときは通知しない（ウォッチャー登録だけ行う）
    if assignee_id == assigned_by {
        return Ok(());
    }
    let assigner_name = users::Entity::find_by_id(assigned_by)
        .one(db)
        .await?
        .map(|u| u.username)
        .unwrap_or_else(|| "unknown".into());
    notify_user_if_enabled(
        db,
        assignee_id,
        project_id,
        task_id,
        TYPE_ASSIGNED,
        serde_json::json!({
            "assigned_by": assigner_name,
            "role": role,
        }),
    )
    .await
}

/// そのプロジェクトの通知を受け取ってよい利用者。
///
/// プロジェクトに入れないユーザーには通知しない。メンバー未指定のプロジェクトは
/// テナントメンバー全員が宛先になる（#568）。テナントオーナーは `project_members` に
/// 入っていなくても受け取る。
pub async fn notifiable_user_ids<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    let mut ids: HashSet<Uuid> = crate::access::project_accessible_user_ids(db, project_id).await?;

    let tenant_id = projects::Entity::find_by_id(project_id)
        .one(db)
        .await?
        .map(|p| p.tenant_id);
    // 他人の個人プロジェクトでもオーナーを落とさない
    if let Some(tenant_id) = tenant_id
        && let Some(owner_id) = crate::access::tenant_owner_id(db, tenant_id).await?
    {
        ids.insert(owner_id);
    }
    Ok(ids)
}

/// 1 人が [`notifiable_user_ids`] に入るか（TASK-649）。全員の集合を作らず、
/// 取得済みのプロジェクト・テナントと EXISTS 1 往復で決める。
///
/// テナントオーナーは常に可。個人プロジェクトで明示メンバーが誰もいなければ本人（`personal_owner_id`）だけ。
/// それ以外はテナントに在籍し、[`crate::access::tenant_member_can_enter`] を満たす人。
pub async fn is_notifiable_user<C: ConnectionTrait>(
    db: &C,
    project: &projects::Model,
    tenant: &tenants::Model,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let row = db
        .query_one_raw(sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "SELECT EXISTS (SELECT 1 FROM tenant_members WHERE tenant_id = $1 AND user_id = $2) AS member,
                    EXISTS (SELECT 1 FROM tenant_members
                             WHERE tenant_id = $1 AND user_id = $2 AND role = 'Owner') AS owner,
                    EXISTS (SELECT 1 FROM project_members WHERE project_id = $3 AND user_id = $2) AS listed,
                    EXISTS (SELECT 1 FROM project_members WHERE project_id = $3) AS any_listed",
            [tenant.id.into(), user_id.into(), project.id.into()],
        ))
        .await?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("notifiable check returned no row")))?;
    let member: bool = row.try_get("", "member")?;
    let listed: bool = row.try_get("", "listed")?;
    let any_listed: bool = row.try_get("", "any_listed")?;
    if row.try_get("", "owner")? {
        return Ok(true);
    }
    if project.is_personal() && !any_listed {
        return Ok(project.personal_owner_id == Some(user_id));
    }
    Ok(member && crate::access::tenant_member_can_enter(project, user_id, listed))
}

pub async fn notify_watchers<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    notification_type: &str,
    payload: Json,
    exclude: &[Uuid],
) -> Result<(), AppError> {
    let exclude_set: HashSet<Uuid> = exclude.iter().copied().collect();
    let notifiable = notifiable_user_ids(db, project_id).await?;

    let recipients: Vec<Uuid> = task_watchers::Entity::find()
        .filter(task_watchers::Column::TaskId.eq(task_id))
        .all(db)
        .await?
        .into_iter()
        .map(|watcher| watcher.user_id)
        .filter(|user_id| !exclude_set.contains(user_id) && notifiable.contains(user_id))
        .collect();
    notify_users_if_enabled(
        db,
        project_id,
        Some(task_id),
        &recipients,
        &HashSet::new(),
        notification_type,
        &payload,
    )
    .await?;
    Ok(())
}

/// メンション通知を送信し、実際に通知が届いたユーザーのIDリストを返す。
/// 返値は notify_comment_added の除外リストに使うこと。
pub async fn notify_mentioned<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    mentioned_user_ids: &[Uuid],
    comment_id: Uuid,
    author_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    let payload: Json = serde_json::json!({
        "comment_id": comment_id,
        "author": author_name(db, author_id).await?,
    });
    send_mentions(
        db,
        project_id,
        task_id,
        mentioned_user_ids,
        author_id,
        payload,
    )
    .await
}

/// タスクの説明文のメンション通知。コメントのメンションと同じ種別（`mentioned`）で、
/// 設定（アプリ内・メール）も共通。コメントを指す `comment_id` の代わりに `source` を持つ
/// （メールの文言がここで分かれる）。遷移先はタスクの頁。
pub async fn notify_description_mentioned<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    mentioned_user_ids: &[Uuid],
    author_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    let payload: Json = serde_json::json!({
        "source": PAYLOAD_SOURCE_TASK_DESCRIPTION,
        "author": author_name(db, author_id).await?,
    });
    send_mentions(
        db,
        project_id,
        task_id,
        mentioned_user_ids,
        author_id,
        payload,
    )
    .await
}

/// メンション通知の `payload.source` が説明文のものであることを示す値。
pub const PAYLOAD_SOURCE_TASK_DESCRIPTION: &str = "task_description";

async fn author_name<C: ConnectionTrait>(db: &C, author_id: Uuid) -> Result<String, AppError> {
    Ok(users::Entity::find_by_id(author_id)
        .one(db)
        .await?
        .map(|u| u.username)
        .unwrap_or_else(|| "unknown".into()))
}

async fn send_mentions<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    mentioned_user_ids: &[Uuid],
    author_id: Uuid,
    payload: Json,
) -> Result<Vec<Uuid>, AppError> {
    let mut seen = HashSet::new();
    let recipients: Vec<Uuid> = mentioned_user_ids
        .iter()
        .copied()
        .filter(|user_id| *user_id != author_id && seen.insert(*user_id))
        .collect();
    if recipients.is_empty() {
        return Ok(Vec::new());
    }
    // メンション = 関心あり → notify_assigned と同様にウォッチャーへ自動追加（通知の設定に関わらず）
    let now = chrono::Utc::now();
    for chunk in recipients.chunks(BATCH_ROWS) {
        task_watchers::Entity::insert_many(chunk.iter().map(|user_id| {
            task_watchers::ActiveModel {
                task_id: Set(task_id),
                user_id: Set(*user_id),
                created_at: Set(now.into()),
            }
        }))
        .on_conflict(
            OnConflict::columns([task_watchers::Column::TaskId, task_watchers::Column::UserId])
                .do_nothing()
                .to_owned(),
        )
        .exec_without_returning(db)
        .await?;
    }
    notify_users_if_enabled(
        db,
        project_id,
        Some(task_id),
        &recipients,
        &HashSet::new(),
        TYPE_MENTIONED,
        &payload,
    )
    .await
}

pub async fn notify_comment_added<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    comment_id: Uuid,
    author_id: Uuid,
    mentioned_user_ids: &[Uuid],
) -> Result<(), AppError> {
    let author_name = users::Entity::find_by_id(author_id)
        .one(db)
        .await?
        .map(|u| u.username)
        .unwrap_or_else(|| "unknown".into());
    let payload: Json = serde_json::json!({
        "comment_id": comment_id,
        "author": author_name,
    });
    let mut exclude = vec![author_id];
    exclude.extend_from_slice(mentioned_user_ids);
    notify_watchers(
        db,
        project_id,
        task_id,
        TYPE_COMMENT_ADDED,
        payload,
        &exclude,
    )
    .await
}

pub async fn notify_status_changed<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    // PR のマージによる自動完了など、操作者のいない変更は None
    actor_id: Option<Uuid>,
    from: &str,
    to: &str,
) -> Result<(), AppError> {
    let actor_name = match actor_id {
        Some(actor_id) => username(db, actor_id).await?,
        None => "システム".into(),
    };
    notify_watchers(
        db,
        project_id,
        task_id,
        TYPE_STATUS_CHANGED,
        serde_json::json!({
            "from": from,
            "to": to,
            "changed_by": actor_name,
        }),
        actor_id.as_slice(),
    )
    .await
}

/// 表示名。消えた利用者を参照している通知でも本題（何が起きたか）は出す。
async fn username<C: ConnectionTrait>(db: &C, user_id: Uuid) -> Result<String, AppError> {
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

/// ラウンド起票の payload。in-app 通知と Webhook（`review.round_created`）で共有する。
pub async fn review_round_payload<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    findings: &[review_findings::Model],
) -> Result<Json, AppError> {
    let reviewer = username(db, review.reviewer_id).await?;
    let target = crate::reviews::round_target(db, review).await?;
    // 引き継ぎの写しのときだけ、引き継いだ人と元のラウンド（とその PR 番号）を足す
    let carried = match review.carried_by {
        Some(carried_by) => {
            let by = username(db, carried_by).await?;
            let from = match review.carried_from_review_id {
                Some(id) => reviews::Entity::find_by_id(id).one(db).await?,
                None => None,
            };
            let from = match from {
                Some(from) => {
                    let number = crate::reviews::round_target(db, &from)
                        .await?
                        .pull_request
                        .number;
                    Some((from, number))
                }
                None => None,
            };
            Some((by, from))
        }
        None => None,
    };
    Ok(round_created_payload(
        review,
        &target.label(),
        target.pull_request.number,
        findings,
        &reviewer,
        carried.as_ref().map(|(by, from)| {
            (
                by.as_str(),
                from.as_ref().map(|(from, number)| (from, *number)),
            )
        }),
    ))
}

fn round_created_payload(
    review: &reviews::Model,
    repo: &str,
    pr_number: i32,
    findings: &[review_findings::Model],
    reviewer: &str,
    carried: Option<(&str, Option<(&reviews::Model, i32)>)>,
) -> Json {
    let count = |severity: FindingSeverity| {
        findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    };
    let mut payload = serde_json::json!({
        "project_id": review.project_id,
        "review_id": review.id,
        "repo": repo,
        "pr_number": pr_number,
        "round": review.round,
        "head_sha": review.head_sha,
        "reviewer": reviewer,
        "counts": {
            "high": count(FindingSeverity::High),
            "medium": count(FindingSeverity::Medium),
            "low": count(FindingSeverity::Low),
            "nit": count(FindingSeverity::Nit),
        },
        // 総評は長文になりうる。一覧に出すぶんだけ切る（char 境界で切って壊さない）
        "summary_excerpt": review.summary.chars().take(200).collect::<String>(),
    });
    if let Some((carried_by, from)) = carried {
        payload["carried_by"] = serde_json::json!(carried_by);
        // 元のラウンドが消えていれば null（`carried_from_review_id` は SET NULL）
        payload["carried_from"] = from.map_or(Json::Null, |(from, pr_number)| {
            serde_json::json!({
                "review_id": from.id,
                "pr_number": pr_number,
                "round": from.round,
            })
        });
    }
    payload
}

/// レビュー通知と Discord メンションの宛先候補を揃えて引く。
///
/// 返り値は `(宛先一覧, review_round_any の購読者集合)`。操作した本人と、
/// そのプロジェクトに入れない利用者は落とす。
async fn review_recipients<C: ConnectionTrait>(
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

/// レビューの Discord Webhook でメンションする Discord 利用者 ID（snowflake）を返す。
pub(crate) async fn review_discord_mentions<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    actor_id: Option<Uuid>,
    include_round_subscribers: bool,
) -> Result<Vec<String>, AppError> {
    let (recipients, _) =
        review_recipients(db, review, actor_id, include_round_subscribers).await?;
    if recipients.is_empty() {
        return Ok(Vec::new());
    }
    let settings = settings_for(db, review.project_id, &recipients).await?;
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

/// ラウンドの起票を関係者と購読者へ知らせる。
///
/// 宛先は「その PR の関係者（[`crate::reviews::review_participants`]）」と
/// 「`review_round_any` を入れた購読者」の和。起票した本人と、そのプロジェクトに
/// 入れない利用者は落とす。
pub async fn notify_review_round_created<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    findings: &[review_findings::Model],
    actor_id: Uuid,
) -> Result<(), AppError> {
    let (recipients, subscribers) = review_recipients(db, review, Some(actor_id), true).await?;
    let payload = review_round_payload(db, review, findings).await?;
    notify_users_if_enabled(
        db,
        review.project_id,
        None,
        &recipients,
        &subscribers,
        TYPE_REVIEW_ROUND_CREATED,
        &payload,
    )
    .await?;
    Ok(())
}

/// ラウンドの起票を 1 人へ知らせる。
///
/// 要約ジョブが後から PR の作者を解決したとき（起票時点では作者が分からない）に使う。
/// 購読者は [`notify_review_round_created`] が拾うので、ここでは広げない。
pub async fn notify_review_round_created_to<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    findings: &[review_findings::Model],
    user_id: Uuid,
) -> Result<(), AppError> {
    if !notifiable_user_ids(db, review.project_id)
        .await?
        .contains(&user_id)
        || !in_app_enabled(db, user_id, review.project_id, TYPE_REVIEW_ROUND_CREATED).await?
    {
        return Ok(());
    }
    // 過去ラウンドから作者が解決できた場合や購読者の場合は、起票時に通知済み。
    if notifications::Entity::find()
        .filter(notifications::Column::UserId.eq(user_id))
        .filter(notifications::Column::NotificationType.eq(TYPE_REVIEW_ROUND_CREATED))
        .filter(Expr::cust_with_values(
            "payload ->> 'review_id' = $1",
            [review.id.to_string()],
        ))
        .one(db)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let payload = review_round_payload(db, review, findings).await?;
    create_notification(
        db,
        user_id,
        Some(review.project_id),
        None,
        TYPE_REVIEW_ROUND_CREATED,
        payload,
    )
    .await
}

/// 指摘の状態遷移を関係者へ知らせる。
///
/// 購読の印（`review_round_any`）はラウンドの起票にだけ効く。遷移まで配ると、
/// PR を見ていない人へ指摘 1 件ごとの通知が流れる。
pub async fn notify_review_finding_changed<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    finding: &review_findings::Model,
    from: FindingState,
    to: FindingState,
    actor_id: Uuid,
    note: Option<&str>,
) -> Result<(), AppError> {
    let (recipients, _) = review_recipients(db, review, Some(actor_id), false).await?;
    let payload = review_finding_payload(db, review, finding, from, to, actor_id, note).await?;
    notify_users_if_enabled(
        db,
        review.project_id,
        None,
        &recipients,
        &HashSet::new(),
        TYPE_REVIEW_FINDING_CHANGED,
        &payload,
    )
    .await?;
    Ok(())
}

/// 指摘の状態遷移の payload。in-app 通知と Webhook（`review.finding_changed`）で共有する。
pub async fn review_finding_payload<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    finding: &review_findings::Model,
    from: FindingState,
    to: FindingState,
    actor_id: Uuid,
    note: Option<&str>,
) -> Result<Json, AppError> {
    let target = crate::reviews::round_target(db, review).await?;
    let mut payload = serde_json::json!({
        "project_id": review.project_id,
        "review_id": review.id,
        "finding_id": finding.id,
        "repo": target.label(),
        "pr_number": target.pull_request.number,
        "round": review.round,
        "title": finding.title,
        "severity": finding.severity.as_str(),
        "from": from.as_str(),
        "to": to.as_str(),
        "actor": username(db, actor_id).await?,
        "note": note,
    });
    // 繰り延べ先タスクへ遷移できるよう、起票・再オープン直後の値を載せる
    // （`finding` は遷移後の行）
    if to == FindingState::Deferred
        && let Some(task_id) = finding.deferred_task_id
    {
        payload["deferred_task_id"] = serde_json::json!(task_id);
    }
    Ok(payload)
}

/// PR のマージを関係者へ知らせる（`pr_merged`）。
///
/// 宛先はリンク先タスクの担当者・ウォッチャーと、その PR のレビューラウンドの作成者。
/// 1 人 1 通にまとめ、タスク経由の宛先はそのタスクに結ぶ。呼び出し側（PR イベントの共通処理）は
/// `state` が初めて `merged` になったトランザクションでだけ呼ぶので、再送・再試行で二重に送らない。
pub async fn notify_pull_request_merged<C: ConnectionTrait>(
    db: &C,
    pull_request_id: Uuid,
) -> Result<(), AppError> {
    let Some(pr) = forge_pull_requests::Entity::find_by_id(pull_request_id)
        .one(db)
        .await?
    else {
        return Ok(());
    };
    let repo = crate::forge::repository::get(db, pr.repository_id).await?;
    let payload = serde_json::json!({
        "number": pr.number,
        "title": pr.title,
        "html_url": pr.html_url,
        "repo_owner": repo.repo_owner,
        "repo_name": repo.repo_name,
    });

    // (宛先, 通知のプロジェクト, タスク)。先に並べたものが優先される
    let mut candidates: Vec<(Uuid, Uuid, Option<Uuid>)> = Vec::new();
    let task_ids: Vec<Uuid> = forge_pull_request_links::Entity::find()
        .filter(forge_pull_request_links::Column::PullRequestId.eq(pr.id))
        .all(db)
        .await?
        .into_iter()
        .map(|link| link.task_id)
        .collect();
    let linked_tasks = tasks::Entity::find()
        .filter(tasks::Column::Id.is_in(task_ids))
        .filter(tasks::Column::DeletedAt.is_null())
        .all(db)
        .await?;
    for task in linked_tasks {
        let assignees = task_assignees::Entity::find()
            .filter(task_assignees::Column::TaskId.eq(task.id))
            .all(db)
            .await?
            .into_iter()
            .map(|row| row.user_id);
        let watchers = task_watchers::Entity::find()
            .filter(task_watchers::Column::TaskId.eq(task.id))
            .all(db)
            .await?
            .into_iter()
            .map(|row| row.user_id);
        candidates.extend(
            assignees
                .chain(watchers)
                .map(|user_id| (user_id, task.project_id, Some(task.id))),
        );
    }
    let reviewers = reviews::Entity::find()
        .filter(reviews::Column::PullRequestId.eq(pr.id))
        .all(db)
        .await?;
    candidates.extend(
        reviewers
            .into_iter()
            .map(|round| (round.reviewer_id, pr.project_id, None)),
    );

    // プロジェクトごとに宛先になれる人と通知設定を 1 回ずつ読む
    let mut users_by_project: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (user_id, project_id, _) in &candidates {
        users_by_project
            .entry(*project_id)
            .or_default()
            .push(*user_id);
    }
    let mut notifiable_by_project = HashMap::new();
    let mut settings_by_project = HashMap::new();
    for (project_id, mut user_ids) in users_by_project {
        user_ids.sort_unstable();
        user_ids.dedup();
        notifiable_by_project.insert(project_id, notifiable_user_ids(db, project_id).await?);
        settings_by_project.insert(project_id, settings_for(db, project_id, &user_ids).await?);
    }
    let mut notified: HashSet<Uuid> = HashSet::new();
    let mut rows = Vec::new();
    for (user_id, project_id, task_id) in candidates {
        let settings = settings_by_project[&project_id].get(&user_id);
        if notified.contains(&user_id)
            || !notifiable_by_project[&project_id].contains(&user_id)
            || !in_app_allows(settings, TYPE_PR_MERGED)
        {
            continue;
        }
        rows.push(NewNotification {
            user_id,
            project_id,
            task_id,
            email: email_allows(settings, TYPE_PR_MERGED),
        });
        notified.insert(user_id);
    }
    insert_notifications(db, TYPE_PR_MERGED, &payload, rows).await
}

#[cfg(test)]
mod carry_payload_tests {
    use super::*;

    #[test]
    fn only_copies_include_carry_metadata() {
        let source = reviews::Model {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            round: 3,
            head_sha: "a".repeat(40),
            reviewer_id: Uuid::new_v4(),
            summary: String::new(),
            summary_comment_id: None,
            carried_from_review_id: None,
            carried_by: None,
            created_at: chrono::Utc::now().into(),
            pull_request_id: Uuid::new_v4(),
            author_notified_at: None,
        };
        let normal = round_created_payload(&source, "acme/app", 12, &[], "reviewer", None);
        assert_eq!(normal["repo"], "acme/app");
        assert_eq!(normal["pr_number"], 12);
        assert!(normal.get("carried_by").is_none());
        assert!(normal.get("carried_from").is_none());
        let copied = round_created_payload(
            &source,
            "acme/app",
            12,
            &[],
            "reviewer",
            Some(("dev", Some((&source, 790)))),
        );
        assert_eq!(copied["carried_by"], "dev");
        assert_eq!(copied["carried_from"]["review_id"], source.id.to_string());
        assert_eq!(copied["carried_from"]["pr_number"], 790);
        assert_eq!(copied["carried_from"]["round"], 3);
    }
}
