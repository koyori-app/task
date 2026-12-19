//! タスクのコメントと履歴のユースケース。

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::access::is_tenant_admin;
use crate::error::AppError;
use crate::notifications::{notify_comment_added, notify_mentioned};
use crate::task_activities::{extract_mentions, record_activity};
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

pub async fn list_comments<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    viewer_id: Uuid,
) -> Result<CommentListResponse, AppError> {
    let all = task_comments::Entity::find()
        .filter(task_comments::Column::TaskId.eq(task_id))
        .order_by_asc(task_comments::Column::CreatedAt)
        .all(db)
        .await?;

    let user_ids: Vec<Uuid> = all.iter().map(|c| c.user_id).collect();
    // 名前とアイコンをまとめて引く（コメント一覧が両方を出す）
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
    let mut reactions = crate::reactions::summaries_for_comments(db, task_id, viewer_id).await?;
    // 削除済みコメントのリアクションは見せない（本文と同じ扱い）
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

    // トップレベル: 新しい順、リプライ: 古い順（スレッド内時系列）
    top_level.sort_by_key(|c| std::cmp::Reverse(c.created_at));

    let comments = top_level
        .into_iter()
        .map(|parent| {
            let mut thread_replies = replies_by_parent.remove(&parent.id).unwrap_or_default();
            thread_replies.sort_by_key(|a| a.created_at);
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
            }
        })
        .collect();

    Ok(CommentListResponse { comments, mentions })
}

pub async fn create_comment(
    db: &DatabaseConnection,
    project_id: Uuid,
    task: &tasks::Model,
    user_id: Uuid,
    payload: CreateCommentRequest,
) -> Result<TaskCommentResponse, AppError> {
    if let Some(parent_id) = payload.parent_comment_id {
        let parent = task_comments::Entity::find_by_id(parent_id)
            .filter(task_comments::Column::TaskId.eq(task.id))
            .one(db)
            .await?
            .ok_or(AppError::NotFound)?;
        if parent.parent_comment_id.is_some() {
            return Err(AppError::BadRequest);
        }
        if parent.deleted_at.is_some() {
            return Err(AppError::BadRequest);
        }
    }

    let mentions = extract_mentions(db, &payload.body, project_id).await?;

    let txn = db.begin().await?;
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
    }
    .insert(&txn)
    .await?;

    record_activity(
        &txn,
        task.id,
        Some(user_id),
        "comment_added",
        serde_json::json!({ "comment_id": comment.id }),
    )
    .await?;
    let actually_mentioned =
        notify_mentioned(&txn, project_id, task.id, &mentions, comment.id, user_id).await?;
    notify_comment_added(
        &txn,
        project_id,
        task.id,
        comment.id,
        user_id,
        &actually_mentioned,
    )
    .await?;
    let author = users::Entity::find_by_id(user_id)
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("comment author {} has no user row", user_id))?;
    // メンション印（`<@利用者ID>`）を `@今の名` に戻してから外（webhook）へ出す。印は id を含むので生では出さぬ
    let mentions =
        crate::mentions::resolve_in_bodies(&txn, project_id, [comment.body.as_str()]).await?;
    crate::webhooks::emit(
        &txn,
        project_id,
        user_id,
        crate::webhooks::EVENT_COMMENT_CREATED,
        serde_json::json!({
            "task": { "id": task.id, "seq_id": task.seq_id, "title": &task.title },
            "comment": {
                "id": comment.id,
                "author": author.username,
                "body": payload::mentions::to_plain(&comment.body, &mentions),
            },
        }),
    )
    .await?;
    txn.commit().await?;

    let mut response: TaskCommentResponse = comment.into();
    response.mentions = mentions;
    Ok(response)
}

pub async fn update_comment(
    db: &DatabaseConnection,
    project_id: Uuid,
    task_id: Uuid,
    comment_id: Uuid,
    user_id: Uuid,
    payload: UpdateCommentRequest,
) -> Result<TaskCommentResponse, AppError> {
    let comment = task_comments::Entity::find_by_id(comment_id)
        .filter(task_comments::Column::TaskId.eq(task_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    if comment.deleted_at.is_some() {
        return Err(AppError::NotFound);
    }
    if comment.user_id != user_id {
        return Err(AppError::Forbidden);
    }

    let old_body = comment.body.clone();
    let old_mentions = extract_mentions(db, &old_body, project_id).await?;
    let new_mentions = extract_mentions(db, &payload.body, project_id).await?;

    // 編集前から存在するメンションを除き、新規に追加されたメンションのみ通知
    let old_set: std::collections::HashSet<Uuid> = old_mentions.into_iter().collect();
    let added_mentions: Vec<Uuid> = new_mentions
        .into_iter()
        .filter(|id| !old_set.contains(id))
        .collect();

    let comment_id = comment.id;
    let txn = db.begin().await?;
    let mut active: task_comments::ActiveModel = comment.into();
    active.body = Set(payload.body);
    active.updated_at = Set(chrono::Utc::now().into());
    let updated = active.update(&txn).await?;
    record_activity(
        &txn,
        task_id,
        Some(user_id),
        "comment_edited",
        serde_json::json!({ "comment_id": comment_id }),
    )
    .await?;
    // 編集時は新規メンションのみ通知する。notify_comment_added は呼ばない
    // （ウォッチャー全員への再通知は過剰なため、編集コメントは意図的に対象外）
    let _ = notify_mentioned(
        &txn,
        project_id,
        task_id,
        &added_mentions,
        comment_id,
        user_id,
    )
    .await?;
    txn.commit().await?;
    let mut response: TaskCommentResponse = updated.into();
    response.mentions =
        crate::mentions::resolve_in_bodies(db, project_id, [response.body.as_str()]).await?;
    Ok(response)
}

pub async fn delete_comment(
    db: &DatabaseConnection,
    tenant_id: Uuid,
    task_id: Uuid,
    comment_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let comment = task_comments::Entity::find_by_id(comment_id)
        .filter(task_comments::Column::TaskId.eq(task_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    if comment.deleted_at.is_some() {
        return Err(AppError::NotFound);
    }
    let admin = is_tenant_admin(db, tenant_id, user_id).await?;
    if comment.user_id != user_id && !admin {
        return Err(AppError::Forbidden);
    }
    let comment_id = comment.id;
    let txn = db.begin().await?;
    let mut active: task_comments::ActiveModel = comment.into();
    active.deleted_at = Set(Some(chrono::Utc::now().into()));
    active.updated_at = Set(chrono::Utc::now().into());
    active.update(&txn).await?;
    record_activity(
        &txn,
        task_id,
        Some(user_id),
        "comment_deleted",
        serde_json::json!({ "comment_id": comment_id }),
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

pub async fn list_activities<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    q: &ListActivitiesQuery,
) -> Result<ActivityListResponse, AppError> {
    // 履歴は操作のたびに増えるので、全件返さず範囲を切る
    let limit = q.limit.clamp(1, MAX_ACTIVITIES_LIMIT);
    let base = task_activities::Entity::find().filter(task_activities::Column::TaskId.eq(task_id));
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
