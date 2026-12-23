//! 完了時に進捗を 100% にし、再開時に元へ戻す（`projects.auto_progress_on_done`）。
//! docs/dev/features/tasks/1.core.md の「完了時の進捗」。
//!
//! 完了へ入る直前の進捗は `tasks.progress_before_done` に退避する。退避は 100% にした間だけあり、
//! 再開か手での修正で消す。ステータスと同じ INSERT / UPDATE で書く。

use sea_orm::sea_query::{CaseStatement, Expr, SimpleExpr};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, ExprTrait, QuerySelect,
    UpdateMany, prelude::Uuid,
};

use entity::{projects, tasks};

const DONE_PROGRESS: i16 = 100;

/// プロジェクトの設定を読む。ロックは取らない（タスク行の後にプロジェクトの行を取ると、
/// ステータスの分類の変更とデッドロックする）
pub(crate) async fn enabled<C: ConnectionTrait>(db: &C, project_id: Uuid) -> Result<bool, DbErr> {
    projects::Entity::find_by_id(project_id)
        .select_only()
        .column(projects::Column::AutoProgressOnDone)
        .into_tuple::<bool>()
        .one(db)
        .await?
        .ok_or_else(|| DbErr::RecordNotFound(format!("project {project_id}")))
}

/// タスク 1 件の進捗と退避を決める。`active` の 2 つの列には今の値（作成なら初期値）を入れておく。
///
/// - `transition`: (変更前が完了, 変更後が完了)。ステータスの指定が無い更新だけ `None`
/// - `enabled`: 完了へ入るときの設定。ほかでは見ない（設定を切った後の再開でも戻す）
/// - `requested`: 要求が明示した進捗
pub(crate) fn apply(
    active: &mut tasks::ActiveModel,
    transition: Option<(bool, bool)>,
    enabled: bool,
    requested: Option<i16>,
) {
    let current = *active.progress_pct.as_ref();
    let saved = *active.progress_before_done.as_ref();
    let (progress, saved) = match (transition, saved) {
        (Some((false, true)), _) if enabled => (DONE_PROGRESS, Some(current)),
        // 完了のステータスと一緒に送り直された進捗は、100% にする前の古い値でありうる
        (Some((true, true)), Some(_)) => (current, saved),
        // 進捗だけを今と同じ値で送り直しても、手での修正とは扱わない
        (None, Some(_)) if requested.is_none_or(|v| v == current) => (current, saved),
        (Some((true, false)), Some(before)) => (requested.unwrap_or(before), None),
        _ => (requested.unwrap_or(current), None),
    };
    active.progress_pct = Set(progress);
    active.progress_before_done = Set(saved);
}

/// [`apply`] の一括版（ステータスの分類の変更と削除）。削除済みのタスクの進捗は変えない
pub(crate) fn apply_many(
    update: UpdateMany<tasks::Entity>,
    was_done: bool,
    now_done: bool,
    enabled: bool,
) -> UpdateMany<tasks::Entity> {
    let live = |column: tasks::Column, value: SimpleExpr| -> SimpleExpr {
        CaseStatement::new()
            .case(tasks::Column::DeletedAt.is_null(), value)
            .finally(Expr::col(column))
            .into()
    };
    let progress = tasks::Column::ProgressPct;
    let saved = tasks::Column::ProgressBeforeDone;
    let (next_progress, next_saved) = match (was_done, now_done) {
        (false, true) if enabled => (Expr::value(DONE_PROGRESS), Expr::col(progress)),
        (true, false) => (
            Expr::col(saved).if_null(Expr::col(progress)),
            Expr::value(Option::<i16>::None),
        ),
        _ => return update,
    };
    update
        .col_expr(progress, live(progress, next_progress))
        .col_expr(saved, live(saved, next_saved))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTER: Option<(bool, bool)> = Some((false, true));
    const STAY: Option<(bool, bool)> = Some((true, true));
    const LEAVE: Option<(bool, bool)> = Some((true, false));
    const OPEN: Option<(bool, bool)> = Some((false, false));

    #[test]
    fn progress_and_saved_value_for_each_transition() {
        // (今の進捗, 退避), 遷移, 設定, 明示の進捗 => (進捗, 退避)
        for (before, transition, enabled, requested, after) in [
            // 完了へ入る。0 と 100 も退避する。明示の進捗より 100% を優先する
            ((37, None), ENTER, true, None, (100, Some(37))),
            ((0, None), ENTER, true, None, (100, Some(0))),
            ((100, None), ENTER, true, None, (100, Some(100))),
            ((37, None), ENTER, true, Some(60), (100, Some(37))),
            // 設定が無効なら、これまでどおり明示の値だけを入れる
            ((37, None), ENTER, false, None, (37, None)),
            ((37, None), ENTER, false, Some(60), (60, None)),
            // 完了のまま（同じステータスの再送・完了間の移動）では退避し直さない
            ((100, Some(37)), STAY, true, None, (100, Some(37))),
            ((100, Some(37)), STAY, true, Some(60), (100, Some(37))),
            ((100, Some(0)), STAY, false, Some(0), (100, Some(0))),
            ((37, None), STAY, true, None, (37, None)),
            ((37, None), STAY, true, Some(60), (60, None)),
            // 進捗だけの更新。別の値なら手での修正として採り、退避を捨てる
            ((100, Some(37)), None, true, None, (100, Some(37))),
            ((100, Some(37)), None, true, Some(100), (100, Some(37))),
            ((100, Some(37)), None, true, Some(60), (60, None)),
            ((37, None), None, true, Some(60), (60, None)),
            // 再開は、明示の値・退避・今の値の順。設定が無効でも戻す
            ((100, Some(37)), LEAVE, true, None, (37, None)),
            ((100, Some(0)), LEAVE, false, None, (0, None)),
            ((100, Some(37)), LEAVE, false, Some(60), (60, None)),
            ((60, None), LEAVE, true, None, (60, None)),
            // 未完了の間
            ((37, None), OPEN, true, None, (37, None)),
            ((37, None), OPEN, true, Some(60), (60, None)),
        ] {
            let mut active = tasks::ActiveModel {
                progress_pct: Set(before.0),
                progress_before_done: Set(before.1),
                ..Default::default()
            };
            apply(&mut active, transition, enabled, requested);
            assert_eq!(
                (
                    active.progress_pct.unwrap(),
                    active.progress_before_done.unwrap()
                ),
                after,
                "{before:?} {transition:?} enabled={enabled} requested={requested:?}"
            );
        }
    }
}
