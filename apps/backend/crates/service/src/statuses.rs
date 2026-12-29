//! プロジェクトの既定のステータスと、区分ごとの先頭のステータスを引く。

use crate::db_handle::DbConn;
use crate::error::AppError;
use entity::project_statuses::{self, StatusCategory};
use entity::{projects, tasks};
use payload::statuses::{CreateStatusRequest, ReorderRequest, UpdateStatusRequest};
use sea_orm::prelude::DateTimeWithTimeZone;
use sea_orm::sea_query::{CaseStatement, Expr, Func, LockType, Query};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbErr, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
    TransactionTrait,
};
use std::collections::HashSet;
use uuid::Uuid;

// ポインターとステータスを 1 文で読む。2 文に分けると、付け替えの COMMIT をまたいで古い行を掴める
async fn pointed<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    pointer: projects::Column,
) -> Result<Option<project_statuses::Model>, DbErr> {
    project_statuses::Entity::find()
        .filter(
            project_statuses::Column::Id.in_subquery(
                Query::select()
                    .column(pointer)
                    .from(projects::Entity)
                    .and_where(projects::Column::Id.eq(project_id))
                    .to_owned(),
            ),
        )
        .one(db)
        .await
}

/// プロジェクトの既定のステータス。無ければ `None`
async fn default_status<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<project_statuses::Model>, DbErr> {
    pointed(db, project_id, projects::Column::DefaultStatusId).await
}

/// プロジェクトの既定の完了ステータス。無ければ `None`
async fn default_done_status<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<project_statuses::Model>, DbErr> {
    pointed(db, project_id, projects::Column::DefaultDoneStatusId).await
}

/// 区分の中で並び順が最初のステータス。無ければ `None`
async fn first_in_category<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    category: StatusCategory,
) -> Result<Option<project_statuses::Model>, DbErr> {
    project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .filter(project_statuses::Column::Category.eq(category))
        .order_by_asc(project_statuses::Column::Position)
        .order_by_asc(project_statuses::Column::Id)
        .one(db)
        .await
}

// 以下の lock_* は、タスクを移す・作る経路がタスク行より先に呼ぶ。分類の変更・削除が取る
// FOR UPDATE とだけ競合する KEY SHARE で移す先を持ち、タスク行を持ったままステータス行を待たない。

/// ID で引いたステータスを `FOR KEY SHARE` で取る。別のプロジェクトのものや無いものは `None`
pub async fn lock_status<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
    status_id: Uuid,
) -> Result<Option<project_statuses::Model>, DbErr> {
    project_statuses::Entity::find_by_id(status_id)
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .lock(LockType::KeyShare)
        .one(txn)
        .await
}

// ロックなしで引いた行を KEY SHARE で取り直し、条件を満たさなくなっていれば引き直す。
// 1 文で FOR KEY SHARE を付けると、分類の変更を待った後に条件を外れた前の行が返る。
// 引き直しは別のステータスの書き込みが確定したときだけ起きるので、回数は有限。
// 取ったまま条件を外れている行がまた返ったら、ロック中は変わらないので無いものとして扱う。
async fn lock_matching<C, F, Fut>(
    txn: &C,
    project_id: Uuid,
    find: F,
    matches: impl Fn(&project_statuses::Model) -> bool,
) -> Result<Option<project_statuses::Model>, DbErr>
where
    C: ConnectionTrait,
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<Option<project_statuses::Model>, DbErr>>,
{
    let mut rejected = None;
    loop {
        let Some(found) = find().await? else {
            return Ok(None);
        };
        if rejected == Some(found.id) {
            return Ok(None);
        }
        match lock_status(txn, project_id, found.id).await? {
            Some(locked) if matches(&locked) => return Ok(Some(locked)),
            Some(locked) => rejected = Some(locked.id),
            None => {}
        }
    }
}

/// 既定のステータスを `FOR KEY SHARE` で取る。無ければ `None`
pub async fn lock_default_status<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
) -> Result<Option<project_statuses::Model>, DbErr> {
    // 既定は分類を問わない。行が消えたときだけ引き直す
    lock_matching(
        txn,
        project_id,
        || default_status(txn, project_id),
        |_| true,
    )
    .await
}

/// 既定の完了ステータスを `FOR KEY SHARE` で取る。無ければ `None`
pub async fn lock_default_done_status<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
) -> Result<Option<project_statuses::Model>, DbErr> {
    lock_matching(
        txn,
        project_id,
        || default_done_status(txn, project_id),
        project_statuses::Model::is_done,
    )
    .await
}

/// 区分の中で並び順が最初のステータスを `FOR KEY SHARE` で取る。無ければ `None`
pub async fn lock_first_in_category<C: ConnectionTrait>(
    txn: &C,
    project_id: Uuid,
    category: StatusCategory,
) -> Result<Option<project_statuses::Model>, DbErr> {
    lock_matching(
        txn,
        project_id,
        || first_in_category(txn, project_id, category),
        |status| status.category == category,
    )
    .await
}

/// 移す先のステータスで `completed_at` を決める。区分が `done` なら今の値か現在時刻、ほかは `None`
pub fn completed_at_in(
    status: &project_statuses::Model,
    current: Option<DateTimeWithTimeZone>,
) -> Option<DateTimeWithTimeZone> {
    status
        .is_done()
        .then(|| current.unwrap_or_else(|| chrono::Utc::now().into()))
}

// プロジェクトの行のロックの中で呼ぶ。`project` の 2 つの参照を DB へ書く
async fn save_default_pointers(
    txn: &DatabaseTransaction,
    project: &projects::Model,
) -> Result<(), AppError> {
    projects::Entity::update_many()
        .col_expr(
            projects::Column::DefaultStatusId,
            Expr::value(project.default_status_id),
        )
        .col_expr(
            projects::Column::DefaultDoneStatusId,
            Expr::value(project.default_done_status_id),
        )
        .filter(projects::Column::Id.eq(project.id))
        .exec(txn)
        .await?;
    Ok(())
}

/// `except` を除いた完了ステータスのうち、並び順が最初のもの
fn next_done(statuses: &[project_statuses::Model], except: Uuid) -> Option<Uuid> {
    statuses
        .iter()
        .filter(|status| status.is_done() && status.id != except)
        .min_by_key(|status| (status.position, status.id))
        .map(|status| status.id)
}

/// プロジェクトとそのステータス（position 順）。プロジェクトが無ければ NotFound
pub async fn list_statuses<C: DbConn>(
    db: &C,
    project_id: Uuid,
) -> Result<(projects::Model, Vec<project_statuses::Model>), AppError> {
    let db = db.conn();
    // 既定の参照とステータスを 1 文で読む。2 文に分けると、既定の付け替えの COMMIT をまたいで
    // 「どの行も既定でない」「完了でない行が既定の完了」の組が返る
    projects::Entity::find_by_id(project_id)
        .find_with_related(project_statuses::Entity)
        .order_by_asc(project_statuses::Column::Position)
        .all(db)
        .await?
        .pop()
        .ok_or(AppError::NotFound)
}

/// ステータスを作る。作ったステータスと、既定の参照を更新した後のプロジェクトを返す
pub async fn create_status(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    payload: CreateStatusRequest,
) -> Result<(project_statuses::Model, projects::Model), AppError> {
    let db = db.conn();
    // 完了ステータスは複数持てる。既定の完了（「完了にする」操作の移動先）は
    // 完了ステータスにしか付けられない。
    if payload.is_default_done && payload.category != StatusCategory::Done {
        return Err(AppError::BadRequest);
    }
    let txn = db.begin().await?;
    // 既定の参照はプロジェクトの行が持つ。その行のロックで、このプロジェクトの
    // ステータスの書き込みを直列にする（update_status と同じ順）。NO KEY UPDATE なので、
    // タスクの保存の外部キーの検査（KEY SHARE）は待たせない。
    let mut project = projects::Entity::find_by_id(project_id)
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let status = project_statuses::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        name: Set(payload.name),
        color: Set(payload.color),
        position: Set(payload.position),
        category: Set(payload.category),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&txn)
    .await?;
    if payload.is_default {
        project.default_status_id = Some(status.id);
    }
    // 既定の完了が無いプロジェクトへ足す完了ステータスは、既定の完了にする。
    if payload.is_default_done || (status.is_done() && project.default_done_status_id.is_none()) {
        project.default_done_status_id = Some(status.id);
    }
    save_default_pointers(&txn, &project).await?;
    txn.commit().await?;
    Ok((status, project))
}

/// プロジェクトの全ステータスを `NO KEY UPDATE` で読み、対象の 1 行だけを `UPDATE` で取り直す。
///
/// 対象の行は、そこへタスクを移す保存の外部キーの検査（KEY SHARE）の確定を待ち、
/// 移動中のタスクを取りこぼさない。ほかの行はタスクの保存を待たせない。
async fn lock_statuses(
    txn: &DatabaseTransaction,
    project_id: Uuid,
    id: Uuid,
) -> Result<(Vec<project_statuses::Model>, project_statuses::Model), AppError> {
    let statuses = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .lock(LockType::NoKeyUpdate)
        .all(txn)
        .await?;
    let status = project_statuses::Entity::find_by_id(id)
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((statuses, status))
}

/// ステータスを更新する。更新後のステータスとプロジェクトと、確定後に書き戻しのジョブを
/// 積むタスク（完了が変わり、Issue とのリンクがあるもの）を返す
pub async fn update_status(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    id: Uuid,
    payload: UpdateStatusRequest,
) -> Result<(project_statuses::Model, projects::Model, Vec<Uuid>), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    // Serialize status changes for the project. In particular, two concurrent requests
    // must not both observe themselves as the next Done state.
    let mut project = projects::Entity::find_by_id(project_id)
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let (statuses, status) = lock_statuses(&txn, project_id, id).await?;
    let was_done = status.is_done();
    let becomes_done = payload.category.unwrap_or(status.category) == StatusCategory::Done;
    // 既定と既定の完了は外すだけの操作ができない。別のステータスへ付け替える。
    if payload.is_default == Some(false) && project.default_status_id == Some(id) {
        return Err(AppError::BadRequest);
    }
    if payload.is_default_done == Some(false) && project.default_done_status_id == Some(id) {
        return Err(AppError::BadRequest);
    }
    // 完了ステータスは複数持てるが、0 個にはできない（完了の行き先が無くなる）。
    let demoting_done = was_done && !becomes_done;
    let fallback_done = next_done(&statuses, id);
    if demoting_done && fallback_done.is_none() {
        return Err(AppError::BadRequest);
    }
    // 既定の完了は完了ステータスにしか付けられない。
    if payload.is_default_done == Some(true) && !becomes_done {
        return Err(AppError::BadRequest);
    }
    if payload.is_default == Some(true) {
        project.default_status_id = Some(id);
    }
    if payload.is_default_done == Some(true)
        || (becomes_done && project.default_done_status_id.is_none())
    {
        project.default_done_status_id = Some(id);
    }
    if demoting_done && project.default_done_status_id == Some(id) {
        project.default_done_status_id = fallback_done;
    }
    let mut active: project_statuses::ActiveModel = status.into();
    let mut push_task_ids = Vec::new();
    if was_done != becomes_done {
        // ロック順は「タスク行（ID 順）→ リンク行 → 担当者行」。タスク行を取った後は
        // 居るタスクの集まりが動かないので、要求を立てたタスクと完了を書き換えるタスクが一致する
        crate::task_completion::lock_tasks_in_status(&txn, id).await?;
        push_task_ids = crate::events::task::request_push_in_status(&txn, id).await?;
    }
    if demoting_done {
        // 完了でなくなったので、このステータスに居るタスクの完了時刻と担当者の完了を消す。
        let update = tasks::Entity::update_many().col_expr(
            tasks::Column::CompletedAt,
            Expr::value(Option::<chrono::DateTime<chrono::Utc>>::None),
        );
        crate::task_progress::apply_many(update, true, false, project.auto_progress_on_done)
            .filter(tasks::Column::StatusId.eq(id))
            .filter(tasks::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
        // ロック順は「タスク行 → 担当者行」。タスクの更新より前に担当者行を触らない
        crate::task_completion::reset_assignee_completions_in_status(&txn, id).await?;
    }
    if becomes_done && !was_done {
        let update = tasks::Entity::update_many().col_expr(
            tasks::Column::CompletedAt,
            Expr::expr(Func::coalesce([
                Expr::col(tasks::Column::CompletedAt),
                Expr::current_timestamp(),
            ])),
        );
        crate::task_progress::apply_many(update, false, true, project.auto_progress_on_done)
            .filter(tasks::Column::StatusId.eq(id))
            .filter(tasks::Column::DeletedAt.is_null())
            .exec(&txn)
            .await?;
    }
    if let Some(v) = payload.name {
        active.name = Set(v);
    }
    if let Some(v) = payload.color {
        active.color = Set(v);
    }
    if let Some(v) = payload.position {
        active.position = Set(v);
    }
    if let Some(v) = payload.category {
        active.category = Set(v);
    }
    let updated = active.update(&txn).await?;
    save_default_pointers(&txn, &project).await?;

    txn.commit().await?;
    Ok((updated, project, push_task_ids))
}

/// ステータスの並びを `payload.ids` の順にする。プロジェクトと並び替え後のステータスを返す
pub async fn reorder_statuses(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    payload: ReorderRequest,
) -> Result<(projects::Model, Vec<project_statuses::Model>), AppError> {
    let db = db.conn();
    // 並べ替えは全件の並びを渡す。ステータスを 1 件も持たないプロジェクトでも空の入力は受けない
    // （0 件同士で件数の検査を通り、WHEN の無い CASE が構文エラーになって 500 だった）。
    if payload.ids.is_empty() {
        return Err(AppError::BadRequest);
    }

    let txn = db.begin().await?;
    // Same lock order as create_status / update_status: take the stable project
    // row first, then the whole status set, so concurrent status writes for this
    // project serialize instead of racing on an unlocked read. NO KEY UPDATE keeps
    // task saves' FK checks (KEY SHARE) on these rows from waiting.
    let project = projects::Entity::find_by_id(project_id)
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let existing = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .lock(LockType::NoKeyUpdate)
        .all(&txn)
        .await?;
    if payload.ids.len() != existing.len() {
        return Err(AppError::BadRequest);
    }
    let existing_ids: HashSet<Uuid> = existing.iter().map(|s| s.id).collect();
    if payload.ids.len() != payload.ids.iter().collect::<HashSet<_>>().len()
        || payload.ids.iter().any(|id| !existing_ids.contains(id))
    {
        return Err(AppError::BadRequest);
    }

    // Reassign every position in a single UPDATE via a CASE expression instead of
    // the previous per-id find + update loop (N+1). The payload is a bijection
    // onto the locked status set, and (project_id, position) has no unique
    // constraint, so reassigning the whole set at once cannot transiently collide.
    // The final `finally` keeps any unmatched row's current position, guarding the
    // NOT NULL column even though the bijection means every row is matched.
    let mut position_case = CaseStatement::new();
    for (pos, sid) in payload.ids.iter().enumerate() {
        position_case = position_case.case(
            project_statuses::Column::Id.eq(*sid),
            Expr::value(pos as i16),
        );
    }
    project_statuses::Entity::update_many()
        .col_expr(
            project_statuses::Column::Position,
            position_case
                .finally(Expr::col(project_statuses::Column::Position))
                .into(),
        )
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .exec(&txn)
        .await?;

    let updated = project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .order_by_asc(project_statuses::Column::Position)
        .all(&txn)
        .await?;
    txn.commit().await?;
    Ok((project, updated))
}

/// ステータスを消す。タスクが残っていれば `migrate_to_status_id` へ移す
pub async fn delete_status(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    id: Uuid,
    migrate_to_status_id: Option<Uuid>,
) -> Result<Vec<Uuid>, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let mut project = projects::Entity::find_by_id(project_id)
        .lock(LockType::NoKeyUpdate)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let (statuses, status) = lock_statuses(&txn, project_id, id).await?;
    let mut push_task_ids = Vec::new();

    if project.default_status_id == Some(id) {
        return Err(AppError::BadRequest);
    }
    if status.is_done() {
        let Some(fallback_done) = next_done(&statuses, id) else {
            return Err(AppError::BadRequest);
        };
        // 既定の完了を消すときは、消す前に残りの完了の先頭へ付け替える（FK が DELETE を止める）
        if project.default_done_status_id == Some(id) {
            project.default_done_status_id = Some(fallback_done);
            save_default_pointers(&txn, &project).await?;
        }
    }

    let live_count = tasks::Entity::find()
        .filter(tasks::Column::StatusId.eq(id))
        .filter(tasks::Column::DeletedAt.is_null())
        .count(&txn)
        .await?;
    let task_count = tasks::Entity::find()
        .filter(tasks::Column::StatusId.eq(id))
        .count(&txn)
        .await?;

    // 削除済みのタスクも外部キーで DELETE を止めるので一緒に移す。生存タスクが居なければ
    // 移す先は省けて、既定のステータスへ移す
    if task_count > 0 {
        let migrate_to = if live_count > 0 {
            migrate_to_status_id
        } else {
            migrate_to_status_id.or(project.default_status_id)
        }
        .ok_or(AppError::BadRequest)?;
        if migrate_to == id {
            return Err(AppError::BadRequest);
        }
        // The locked snapshot also verifies that the target belongs to this project.
        let target_status = statuses
            .iter()
            .find(|status| status.id == migrate_to)
            .ok_or(AppError::NotFound)?;

        let mut update =
            tasks::Entity::update_many().col_expr(tasks::Column::StatusId, Expr::value(migrate_to));
        // ロック順は「タスク行（ID 順）→ リンク行 → 担当者行」。移す前に居るタスクを全部取る
        crate::task_completion::lock_tasks_in_status(&txn, id).await?;
        if status.is_done() != target_status.is_done() {
            push_task_ids = crate::events::task::request_push_in_status(&txn, id).await?;
        }
        // 完了から未完了へ移すタスクは、担当者の完了も消す
        if status.is_done() && !target_status.is_done() {
            crate::task_completion::reset_assignee_completions_in_status(&txn, id).await?;
        }
        update = if target_status.is_done() {
            update.col_expr(
                tasks::Column::CompletedAt,
                Expr::expr(Func::coalesce([
                    Expr::col(tasks::Column::CompletedAt),
                    Expr::current_timestamp(),
                ])),
            )
        } else {
            update.col_expr(
                tasks::Column::CompletedAt,
                Expr::value(Option::<chrono::DateTime<chrono::Utc>>::None),
            )
        };
        crate::task_progress::apply_many(
            update,
            status.is_done(),
            target_status.is_done(),
            project.auto_progress_on_done,
        )
        .filter(tasks::Column::StatusId.eq(id))
        .exec(&txn)
        .await?;
    }
    project_statuses::Entity::delete_by_id(id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(push_task_ids)
}
