//! タスクのコメントと履歴のユースケース。

use crate::db_handle::DbConn;
use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
    sea_query::LockType,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::access::is_tenant_admin;
use crate::error::AppError;
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use crate::task_activities::extract_mentions;
use common::cursor::{decode_cursor, encode_cursor};
use entity::{task_activities, task_comments, tasks, users};
use payload::task_activities::RawActivity;
use payload::task_comments::*;

/// 履歴一覧のカーソル。並び順（`created_at DESC, id DESC`）のキーをそのまま持つ。
#[derive(Serialize, Deserialize)]
struct ActivityCursor {
    created_at: DateTime<Utc>,
    id: Uuid,
}

fn comment_body(model: &task_comments::Model) -> Option<String> {
    if model.deleted_at.is_some() {
        None
    } else {
        Some(model.body.clone())
    }
}

/// コメント一覧のカーソル。可視の親コメントの並び（`created_at DESC, id DESC`）のキーを持つ。
#[derive(Serialize, Deserialize)]
struct CommentCursor {
    created_at: DateTime<Utc>,
    id: Uuid,
}

/// 1 ページの親コメントの件数。
const COMMENTS_PAGE_SIZE: usize = 100;

/// コメント一覧をスレッド構造で返す。公開時は `members_only` の親と返信を除き、
/// 隠れた親の返信も出さない。親は `(created_at, id)` の降順で 100 件ずつ返し、
/// 続きがあるときだけ次のカーソルを返す。
pub async fn list_comments<C: DbConn>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    read: &crate::access::ProjectRead,
    cursor: Option<&str>,
) -> Result<(CommentListResponse, Option<String>), AppError> {
    let db = db.conn();
    let public = read.is_public();
    let mut base = task_comments::Entity::find()
        .filter(task_comments::Column::TaskId.eq(task_id))
        .filter(task_comments::Column::ParentCommentId.is_null());
    if public {
        base = base.filter(task_comments::Column::MembersOnly.eq(false));
    }
    if let Some(raw) = cursor {
        let c: CommentCursor = decode_cursor(raw)?;
        let at: DateTimeWithTimeZone = c.created_at.into();
        base = base.filter(
            Condition::any()
                .add(task_comments::Column::CreatedAt.lt(at))
                .add(
                    Condition::all()
                        .add(task_comments::Column::CreatedAt.eq(at))
                        .add(task_comments::Column::Id.lt(c.id)),
                ),
        );
    }
    let mut top_level = base
        .order_by_desc(task_comments::Column::CreatedAt)
        .order_by_desc(task_comments::Column::Id)
        .limit(COMMENTS_PAGE_SIZE as u64 + 1)
        .all(db)
        .await?;
    let has_more = top_level.len() > COMMENTS_PAGE_SIZE;
    top_level.truncate(COMMENTS_PAGE_SIZE);
    let next_cursor = if has_more {
        top_level.last().map(|row| {
            encode_cursor(&CommentCursor {
                created_at: row.created_at.with_timezone(&Utc),
                id: row.id,
            })
        })
    } else {
        None
    };

    let parent_ids: Vec<Uuid> = top_level.iter().map(|c| c.id).collect();
    let replies = if parent_ids.is_empty() {
        Vec::new()
    } else {
        let mut q = task_comments::Entity::find()
            .filter(task_comments::Column::TaskId.eq(task_id))
            .filter(task_comments::Column::ParentCommentId.is_in(parent_ids));
        if public {
            q = q.filter(task_comments::Column::MembersOnly.eq(false));
        }
        q.order_by_asc(task_comments::Column::CreatedAt)
            .order_by_asc(task_comments::Column::Id)
            .all(db)
            .await?
    };

    let mut all: Vec<task_comments::Model> = Vec::with_capacity(top_level.len() + replies.len());
    all.extend(top_level);
    all.extend(replies);

    let user_ids: Vec<Uuid> = all.iter().map(|c| c.user_id).collect();
    let users_map: HashMap<Uuid, (String, Option<String>, entity::users::AccountKind)> =
        if user_ids.is_empty() {
            HashMap::new()
        } else {
            users::Entity::find()
                .filter(users::Column::Id.is_in(user_ids))
                .all(db)
                .await?
                .into_iter()
                .map(|u| (u.id, (u.username, u.avatar_url, u.account_kind)))
                .collect()
        };

    // 本文のメンション印（`<@利用者ID>`）の名前・アイコン・退会や対象外かを、一度の問い合わせで引く。
    // 削除済みのコメントの本文は返さぬので、そこに出る印も引かない
    let mentions = crate::mentions::resolve_in_bodies(
        db,
        project_id,
        all.iter()
            .filter(|c| c.deleted_at.is_none())
            .map(|c| c.body.as_str()),
    )
    .await?;

    // リアクションもタスク単位で一度に引く（コメントごとに引くと N+1 になる）
    let mut reactions =
        crate::reactions::summaries_for_comments(db, task_id, read.user_id()).await?;
    let mut reactions_of = |comment: &task_comments::Model| {
        reactions
            .remove(&comment.id)
            .filter(|_| comment.deleted_at.is_none())
            .unwrap_or_default()
    };

    let mut top_level: Vec<task_comments::Model> = Vec::new();
    let mut replies_by_parent: HashMap<Uuid, Vec<task_comments::Model>> = HashMap::new();
    for comment in all {
        if let Some(parent_id) = comment.parent_comment_id {
            replies_by_parent
                .entry(parent_id)
                .or_default()
                .push(comment);
        } else {
            top_level.push(comment);
        }
    }

    // 表示制限を変えられるのは投稿者本人かプロジェクト Admin 以上（set_visibility と同じ）
    let viewer_id = read.user_id();
    let is_project_admin = match viewer_id {
        Some(user_id) => crate::project_members::project_admin_ground(
            db,
            read.tenant_id().into(),
            project_id,
            user_id,
        )
        .await?
        .is_some(),
        None => false,
    };
    let can_manage = |author_id: Uuid| viewer_id == Some(author_id) || is_project_admin;

    let comments = top_level
        .into_iter()
        .map(|parent| {
            let mut thread_replies = replies_by_parent.remove(&parent.id).unwrap_or_default();
            thread_replies.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
            let replies = thread_replies
                .into_iter()
                .map(|reply| CommentReply {
                    id: reply.id,
                    user: CommentUser::from_lookup(&users_map, reply.user_id),
                    body: comment_body(&reply),
                    created_at: reply.created_at.with_timezone(&Utc),
                    updated_at: reply.updated_at.with_timezone(&Utc),
                    is_deleted: reply.deleted_at.is_some(),
                    reactions: reactions_of(&reply),
                    members_only: reply.members_only,
                    can_manage_visibility: can_manage(reply.user_id),
                })
                .collect();
            CommentThread {
                id: parent.id,
                user: CommentUser::from_lookup(&users_map, parent.user_id),
                body: comment_body(&parent),
                replies,
                created_at: parent.created_at.with_timezone(&Utc),
                updated_at: parent.updated_at.with_timezone(&Utc),
                is_deleted: parent.deleted_at.is_some(),
                reactions: reactions_of(&parent),
                members_only: parent.members_only,
                can_manage_visibility: can_manage(parent.user_id),
            }
        })
        .collect();

    Ok((CommentListResponse { comments, mentions }, next_cursor))
}

pub async fn create_comment(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task: &tasks::Model,
    user_id: Uuid,
    payload: CreateCommentRequest,
) -> Result<TaskCommentResponse, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    if let Some(parent_id) = payload.parent_comment_id {
        // 親の削除（`FOR UPDATE`）とだけ直列にする。`KEY SHARE` は編集・リアクションの
        // `NO KEY UPDATE` やほかの返信とは競合しない。削除が先なら確定後の行で 400 にする
        let parent = task_comments::Entity::find_by_id(parent_id)
            .filter(task_comments::Column::TaskId.eq(task.id))
            .lock(LockType::KeyShare)
            .one(&txn)
            .await?
            .ok_or(AppError::NotFound)?;
        if parent.parent_comment_id.is_some() {
            return Err(AppError::BadRequest);
        }
        if parent.deleted_at.is_some() {
            return Err(AppError::BadRequest);
        }
    }

    let mentions_in_body = extract_mentions(&txn, &payload.body, project_id).await?;

    // created_at と updated_at は同一の now を入れる。frontend は
    // updated_at != created_at を「編集済み」と解釈するため、now() を
    // 2 回呼ぶとマイクロ秒差で未編集コメントに「(編集済み)」が付く
    let now: sea_orm::prelude::DateTimeWithTimeZone = chrono::Utc::now().into();
    let comment = task_comments::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task.id),
        user_id: Set(user_id),
        body: Set(payload.body),
        parent_comment_id: Set(payload.parent_comment_id),
        created_at: Set(now),
        updated_at: Set(now),
        deleted_at: Set(None),
        members_only: Set(payload.members_only),
    }
    .insert(&txn)
    .await?;

    // メンション印（`<@利用者ID>`）を今の名前に解決する。応答と Webhook の本文の両方が使う
    let mentions =
        crate::mentions::resolve_in_bodies(&txn, project_id, [comment.body.as_str()]).await?;
    let plain_body = payload::mentions::to_plain(&comment.body, &mentions);
    let ctx = TaskEventContext {
        project_id,
        task_id: task.id,
        actor_id: Some(user_id),
        notify: true,
    };
    dispatch(
        &txn,
        &ctx,
        TaskEvent::CommentAdded {
            task,
            comment: &comment,
            mentioned: &mentions_in_body,
            plain_body: &plain_body,
        },
    )
    .await?;
    txn.commit().await?;

    let mut response: TaskCommentResponse = comment.into();
    response.mentions = mentions;
    Ok(response)
}

/// コメントの行をロックして読む。無いか削除済みなら 404。
///
/// 編集・削除を同じ行で直列にし、後の側は先の側が書いた後の行で判定する。
/// 編集は返信の投稿（親の `KEY SHARE`）を待たせないよう `NO KEY UPDATE` で取る（`reactions` と同じ）。
/// 削除だけは `UPDATE` で取り、親を確かめている最中の返信と直列にする。
async fn lock_live_comment<C: ConnectionTrait>(
    txn: &C,
    task_id: Uuid,
    comment_id: Uuid,
    lock: LockType,
) -> Result<task_comments::Model, AppError> {
    task_comments::Entity::find_by_id(comment_id)
        .filter(task_comments::Column::TaskId.eq(task_id))
        .lock(lock)
        .one(txn)
        .await?
        .filter(|c| c.deleted_at.is_none())
        .ok_or(AppError::NotFound)
}

pub async fn update_comment(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    task_id: Uuid,
    comment_id: Uuid,
    user_id: Uuid,
    payload: UpdateCommentRequest,
) -> Result<TaskCommentResponse, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let comment = lock_live_comment(&txn, task_id, comment_id, LockType::NoKeyUpdate).await?;
    if comment.user_id != user_id {
        return Err(AppError::Forbidden);
    }

    let updated = if comment.body == payload.body {
        comment
    } else {
        // 編集前のメンションはロックして読んだ本文から拾う。重なった編集は先の本文と比べる
        let old_mentions = extract_mentions(&txn, &comment.body, project_id).await?;
        let new_mentions = extract_mentions(&txn, &payload.body, project_id).await?;

        // 編集前から存在するメンションを除き、新規に追加されたメンションのみ通知
        let old_set: std::collections::HashSet<Uuid> = old_mentions.into_iter().collect();
        let added_mentions: Vec<Uuid> = new_mentions
            .into_iter()
            .filter(|id| !old_set.contains(id))
            .collect();

        let comment_id = comment.id;
        let mut active: task_comments::ActiveModel = comment.into();
        active.body = Set(payload.body);
        active.updated_at = Set(chrono::Utc::now().into());
        let updated = active.update(&txn).await?;
        dispatch(
            &txn,
            &TaskEventContext {
                project_id,
                task_id,
                actor_id: Some(user_id),
                notify: true,
            },
            TaskEvent::CommentEdited {
                comment_id,
                added_mentions: &added_mentions,
            },
        )
        .await?;
        updated
    };
    txn.commit().await?;
    let mut response: TaskCommentResponse = updated.into();
    response.mentions =
        crate::mentions::resolve_in_bodies(db, project_id, [response.body.as_str()]).await?;
    Ok(response)
}

pub async fn delete_comment(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: Uuid,
    project_id: Uuid,
    task_id: Uuid,
    comment_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let comment = lock_live_comment(&txn, task_id, comment_id, LockType::Update).await?;
    let admin = is_tenant_admin(&txn, tenant_id, user_id).await?;
    if comment.user_id != user_id && !admin {
        return Err(AppError::Forbidden);
    }
    let comment_id = comment.id;
    let mut active: task_comments::ActiveModel = comment.into();
    active.deleted_at = Set(Some(chrono::Utc::now().into()));
    active.updated_at = Set(chrono::Utc::now().into());
    active.update(&txn).await?;
    dispatch(
        &txn,
        &TaskEventContext {
            project_id,
            task_id,
            actor_id: Some(user_id),
            notify: true,
        },
        TaskEvent::CommentDeleted { comment_id },
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

/// 公開読み取りの履歴に残す Forge の履歴の条件（`task_activities` に掛ける）。
///
/// KEY-N はテナントの中で解決するので、Forge の履歴は他のプロジェクトのリポジトリのものも
/// 指しうる。このプロジェクトのリポジトリの PR・コミットを指すものだけを残す
/// （見分け方は forge::task_forge::get と同じ）。コミットは同じ SHA の行がリポジトリごとに
/// あるので、(repository_id, sha) の一意索引で行を一点で引き、その行が dedupe_key の
/// コミットと同じかで見る
pub fn public_forge_activity_condition(
    own_repository_id: Option<Uuid>,
    project_id: Uuid,
) -> sea_orm::sea_query::SimpleExpr {
    sea_orm::sea_query::Expr::cust_with_values(
        "(NOT starts_with(event_type, 'forge_') OR (event_type = 'forge_commit_linked' AND EXISTS (SELECT 1 FROM forge_commits c WHERE c.repository_id = $1 AND c.sha = payload->>'sha' AND c.id::text = split_part(dedupe_key, ':', 2))) OR (event_type <> 'forge_commit_linked' AND EXISTS (SELECT 1 FROM forge_pull_requests p WHERE p.project_id = $2 AND p.number::text = payload->>'number' AND p.html_url = payload->>'html_url')))",
        [sea_orm::Value::from(own_repository_id), project_id.into()],
    )
}

pub async fn list_activities<C: DbConn>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    q: &ListActivitiesQuery,
    read: &crate::access::ProjectRead,
) -> Result<ActivityListResponse, AppError> {
    let db = db.conn();
    // 履歴は操作のたびに増えるので、全件返さず範囲を切る
    let limit = q.limit.clamp(1, MAX_ACTIVITIES_LIMIT);
    let mut base =
        task_activities::Entity::find().filter(task_activities::Column::TaskId.eq(task_id));
    if read.is_public() {
        // 隠れたコメント・タスクを指す履歴は、件数とページ境界を数える前に除く
        base = base
            // 隠していた対象があったことを未認証の人に伝えない
            .filter(task_activities::Column::EventType.ne("visibility_changed"))
            .filter(sea_orm::sea_query::Expr::cust_with_values(
                "(NOT (payload ? 'comment_id') OR EXISTS (SELECT 1 FROM task_comments c WHERE c.id::text = payload->>'comment_id' AND c.task_id = $1 AND c.members_only = false AND (c.parent_comment_id IS NULL OR EXISTS (SELECT 1 FROM task_comments p WHERE p.id = c.parent_comment_id AND p.task_id = $1 AND p.members_only = false))))",
                [task_id],
            ))
            .filter(sea_orm::sea_query::Expr::cust_with_values(
                "(NOT (payload ? 'target_seq_id') OR EXISTS (SELECT 1 FROM tasks t WHERE t.project_id = $1 AND t.seq_id::text = payload->>'target_seq_id' AND t.deleted_at IS NULL AND t.members_only = false))",
                [project_id],
            ))
            .filter(public_forge_activity_condition(
                crate::forge::task_forge::own_repository_id(db, project_id).await?,
                project_id,
            ));
    }
    let total = base.clone().count(db).await?;

    // 続きは offset ではなくカーソルで継ぐ。履歴は先頭（新しい側）に積まれるので、
    // offset だと 1 ページ目を読んだ後に 1 件積まれるだけで 2 ページ目が 1 件ぶん後ろへずれ、
    // 境界の行が二重に出る
    let mut query = base;
    if let Some(raw) = &q.cursor {
        let c: ActivityCursor = decode_cursor(raw)?;
        let at: DateTimeWithTimeZone = c.created_at.into();
        query = query.filter(
            Condition::any()
                .add(task_activities::Column::CreatedAt.lt(at))
                .add(
                    Condition::all()
                        .add(task_activities::Column::CreatedAt.eq(at))
                        .add(task_activities::Column::Id.lt(c.id)),
                ),
        );
    }

    // 「まだ残っているか」は総数との比較ではなく 1 件多く引いて確かめる。
    // 総数は取得中に動くので、比較では終わらない「もっと見る」が残る
    let mut rows = query
        .order_by_desc(task_activities::Column::CreatedAt)
        // 同時刻の行の順序は Postgres 上で未定義。タイブレーカーが無いと、同じデータでも
        // ページ境界に同時刻の履歴があるだけで 1 ページ目と 2 ページ目に重複・欠落が出る。
        // カーソルの不等式もこの並びと同じ形にする
        .order_by_desc(task_activities::Column::Id)
        .limit(limit + 1)
        .all(db)
        .await?;

    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = if has_more {
        rows.last().map(|row| {
            encode_cursor(&ActivityCursor {
                created_at: row.created_at.with_timezone(&Utc),
                id: row.id,
            })
        })
    } else {
        None
    };

    let user_ids: Vec<Uuid> = rows.iter().filter_map(|a| a.user_id).collect();
    let users_map: HashMap<Uuid, (String, entity::users::AccountKind)> = if user_ids.is_empty() {
        HashMap::new()
    } else {
        users::Entity::find()
            .filter(users::Column::Id.is_in(user_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|u| (u.id, (u.username, u.account_kind)))
            .collect()
    };

    let activities = rows
        .into_iter()
        .map(|row| {
            let user = row.user_id.map(|uid| ActivityUser {
                id: uid,
                account_kind: users_map
                    .get(&uid)
                    .map(|u| u.1)
                    .unwrap_or(entity::users::AccountKind::Human)
                    .into(),
                name: users_map
                    .get(&uid)
                    .map(|u| u.0.clone())
                    .unwrap_or_else(|| "unknown".into()),
            });
            ActivityItem {
                id: row.id,
                event: RawActivity {
                    event_type: row.event_type,
                    payload: row.payload,
                },
                user,
                created_at: row.created_at.with_timezone(&Utc),
            }
        })
        .collect();

    Ok(ActivityListResponse {
        activities,
        total,
        next_cursor,
    })
}
