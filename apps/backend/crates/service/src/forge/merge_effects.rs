//! マージ時の副作用（docs/dev/features/tasks/github-tasks/webhook.md の「マージ時副作用」）と、
//! 副作用を実行しないまま確認済みにする操作（docs/dev/features/tasks/github-tasks/index.md の `merge-effects/acknowledge`）。
//!
//! どちらも PR 行をロックして `merge_effects_processed_at IS NULL` を確かめてから列を設定するので、
//! 再送・並行ジョブ・確認済み操作のどの組み合わせでも副作用は一度だけになる。

use crate::db_handle::DbConn;
use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, DbErr, EntityTrait,
    JoinType, QueryFilter, QuerySelect, RelationTrait, TransactionTrait, prelude::Uuid,
    sea_query::LockType,
};

use entity::{forge_pull_request_links, forge_pull_requests, project_statuses, projects, tasks};

use payload::task_activities::{PullRequestActivity, PullRequestRefActivity};

use super::events::ForgeRepo;
use super::pull_requests::PullRequestSnapshot;
use super::task_refs;
use crate::error::AppError;
use crate::events::task::{TaskEvent, TaskEventContext, dispatch};

pub const PULL_REQUEST_MERGED_EVENT: &str = "forge_pull_request_merged";
pub const MERGE_EFFECTS_ACKNOWLEDGED_EVENT: &str = "forge_merge_effects_acknowledged";

/// `Closed { merged: true }` のイベントからマージ時の副作用（タスク完了）を一度だけ行う。
/// 今回処理したら `Some`（中身は取り込み元 Issue への書き戻しの印を立てたタスク。
/// 呼び出し側がコミット後に書き戻しを積む）、処理済み・確認済み・PR 行が無いときは `None`。
///
/// 完了対象は現在のリンク表ではなく、イベントのタイトル・本文・head ブランチ（マージ時点の内容）と、
/// マージ前に作られて今も残る `manual` 行から決める。共通処理が古いイベントとして読み飛ばした場合も行う。
///
/// `generation` は接続の世代（`integration::hold_generation`）。その連携行がもう無ければ何もせず `None`。
pub async fn apply_merge_effects(
    db: &DatabaseConnection,
    project_id: Uuid,
    repo: &ForgeRepo,
    number: i32,
    event: &PullRequestSnapshot,
    generation: Option<Uuid>,
) -> Result<Option<Vec<Uuid>>, anyhow::Error> {
    let Some(project) = projects::Entity::find_by_id(project_id).one(db).await? else {
        return Ok(None);
    };

    let txn = db.begin().await?;
    // 読むだけなので、リポジトリの行は作らない
    let Some(repository_id) = super::repository::find(&txn, project_id, repo).await? else {
        return Ok(None);
    };
    let Some(pull_request) = forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::ProjectId.eq(project_id))
        .filter(forge_pull_requests::Column::RepositoryId.eq(repository_id))
        .filter(forge_pull_requests::Column::Number.eq(number))
        .lock(LockType::Update)
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    if !super::integration::hold_generation(&txn, generation).await? {
        return Ok(None);
    }
    // 並行ジョブの片方はロック待ちの後でここに来る。行ロック後に読み直した値で判定する
    if pull_request.merge_effects_processed_at.is_some() {
        return Ok(None);
    }
    let pull_request_id = pull_request.id;

    let mut targets = Vec::new();
    for text in [&event.title, &event.body, &event.head_branch] {
        let refs = task_refs::extract_from_host(
            text,
            &format_args!("{}/{}#{number} merge", repo.repo_owner, repo.repo_name),
        );
        for target in task_refs::resolve(&txn, project.tenant_id, &refs).await? {
            targets.push((target.task_id, target.closes));
        }
    }
    // マージ後に足した手動リンクは過去のマージの対象にしない
    if let Some(merged_at) = event.merged_at {
        for link in forge_pull_request_links::Entity::find()
            .filter(forge_pull_request_links::Column::PullRequestId.eq(pull_request_id))
            .filter(
                forge_pull_request_links::Column::Source
                    .eq(entity::forge_pull_request_links::LinkSource::Manual),
            )
            .filter(forge_pull_request_links::Column::CreatedAt.lte(merged_at))
            .all(&txn)
            .await?
        {
            targets.push((link.task_id, link.closes));
        }
    }
    let closes = closes_by_task(targets);

    let activity = PullRequestActivity {
        host: repo.host.clone(),
        number,
        title: event.title.clone(),
        author_handle: event.author_handle.clone(),
        html_url: event.html_url.clone(),
        state: "merged".into(),
        source: None,
    };
    let closing: Vec<Uuid> = closes
        .into_iter()
        .filter_map(|(task_id, closes)| closes.then_some(task_id))
        .collect();
    // 移す先（プロジェクトごとの既定の完了）を、タスク行より先に KEY SHARE で取る。
    // タスク行を持ったまま外部キーの検査で既定の完了の行を待つと、分類の変更とデッドロックする
    // 値は (既定の完了, 完了時に進捗を 100% にするか)
    let mut done_by_project: BTreeMap<Uuid, (project_statuses::Model, bool)> = BTreeMap::new();
    if !closing.is_empty() {
        let projects: BTreeSet<Uuid> = tasks::Entity::find()
            .select_only()
            .column(tasks::Column::ProjectId)
            .filter(tasks::Column::Id.is_in(closing.clone()))
            .into_tuple::<Uuid>()
            .all(&txn)
            .await?
            .into_iter()
            .collect();
        for project_id in projects {
            if let Some(done) = crate::statuses::lock_default_done_status(&txn, project_id).await? {
                let auto_progress = crate::task_progress::enabled(&txn, project_id).await?;
                done_by_project.insert(project_id, (done, auto_progress));
            }
        }
    }
    let mut pending_push = Vec::new();
    // closes は BTreeMap なので、タスク行は ID 順に取る
    for task_id in closing {
        let Some(task) = tasks::Entity::find_by_id(task_id)
            .filter(tasks::Column::DeletedAt.is_null())
            .lock(LockType::NoKeyUpdate)
            .one(&txn)
            .await?
        else {
            continue;
        };
        let current = project_statuses::Entity::find_by_id(task.status_id)
            .one(&txn)
            .await?;
        if current.as_ref().is_some_and(|status| status.is_done()) {
            continue;
        }
        // 担当者全員の完了が必要なタスクは、未完了の担当者が残るかぎり完了にしない。
        // PR は処理済みになり再処理されないので、タスクは手で完了にする
        if crate::task_completion::has_pending_assignees(&txn, &task).await? {
            tracing::info!(
                %task_id,
                %pull_request_id,
                "task still has assignees who have not completed their part; merged pull request leaves the task open"
            );
            continue;
        }
        // 取った後にタスクのプロジェクトが変わることは無い（移動の API が無い）
        let Some((done, auto_progress)) = done_by_project.get(&task.project_id).cloned() else {
            tracing::warn!(
                %task_id,
                task_project_id = %task.project_id,
                %pull_request_id,
                "project has no done status; merged pull request leaves the task open"
            );
            continue;
        };

        let task_project_id = task.project_id;
        let from = current.map(|status| status.name).unwrap_or_default();
        let now = Utc::now();
        let completed_at = task.completed_at;
        let mut active: tasks::ActiveModel = task.into();
        active.status_id = Set(done.id);
        active.completed_at = Set(crate::statuses::completed_at_in(&done, completed_at));
        crate::task_progress::apply(&mut active, Some((false, true)), auto_progress, None);
        active.updated_at = Set(now.into());
        active.update(&txn).await?;
        // 通常のタスク更新と同じく、取り込み元 Issue への書き戻し要求を同じトランザクションで残す。
        // コミット後に積めなくても、印が残るのでスイープが拾う
        let ctx = TaskEventContext {
            project_id: task_project_id,
            task_id,
            actor_id: None,
            notify: true,
        };
        if dispatch(&txn, &ctx, TaskEvent::Updated).await?.pending_push {
            pending_push.push(task_id);
        }

        dispatch(
            &txn,
            &ctx,
            TaskEvent::PullRequestMerged {
                pull_request_id,
                activity: activity.clone(),
            },
        )
        .await?;
        dispatch(
            &txn,
            &ctx,
            TaskEvent::StatusChanged {
                from,
                to: done.name.clone(),
            },
        )
        .await?;
    }

    let mut active: forge_pull_requests::ActiveModel = pull_request.into();
    active.merge_effects_processed_at = Set(Some(Utc::now().into()));
    active.update(&txn).await?;
    txn.commit().await?;
    Ok(Some(pending_push))
}

/// 解いた参照と `manual` 行の `(task_id, closes)` を task_id ごとの bool_or(closes) に集める。
/// BTreeMap の順でタスクをロックし、並行処理どうしのデッドロックを避ける
fn closes_by_task(targets: impl IntoIterator<Item = (Uuid, bool)>) -> BTreeMap<Uuid, bool> {
    let mut closes: BTreeMap<Uuid, bool> = BTreeMap::new();
    for (task_id, target_closes) in targets {
        *closes.entry(task_id).or_default() |= target_closes;
    }
    closes
}

/// パスのプロジェクトの PR に今リンクされているタスクと、そのプロジェクト（`(task_id, project_id)`）。
/// 別プロジェクトの PR なら空
pub async fn linked_tasks<C: DbConn>(
    db: &C,
    project_id: Uuid,
    pull_request_id: Uuid,
) -> Result<Vec<(Uuid, Uuid)>, DbErr> {
    let db = db.conn();
    forge_pull_request_links::Entity::find()
        .join(
            JoinType::InnerJoin,
            forge_pull_request_links::Relation::ForgePullRequests.def(),
        )
        .join(
            JoinType::InnerJoin,
            forge_pull_request_links::Relation::Tasks.def(),
        )
        .filter(forge_pull_request_links::Column::PullRequestId.eq(pull_request_id))
        .filter(forge_pull_requests::Column::ProjectId.eq(project_id))
        .select_only()
        .column(forge_pull_request_links::Column::TaskId)
        .column(tasks::Column::ProjectId)
        .distinct()
        .into_tuple()
        .all(db)
        .await
}

/// マージ時の副作用を実行しないまま確認済みにする（§8）。タスクは完了させない。
///
/// パスのプロジェクトの PR でなければ 404、`merged` でないか処理済み・確認済みなら 409。
/// `authorized_project_ids` は呼び出し側が編集権限を確かめたプロジェクトで、リンク先タスクの
/// プロジェクトが一つでも含まれなければ 403（確かめた後に別プロジェクトへのリンクが増えた場合も）。
pub async fn acknowledge_merge_effects(
    db: &impl DbConn<Conn = DatabaseConnection>,
    project_id: Uuid,
    pull_request_id: Uuid,
    user_id: Uuid,
    authorized_project_ids: &BTreeSet<Uuid>,
) -> Result<(), AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let pull_request = forge_pull_requests::Entity::find_by_id(pull_request_id)
        .filter(forge_pull_requests::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if pull_request.state != entity::forge_pull_requests::PullRequestState::Merged
        || pull_request.merge_effects_processed_at.is_some()
    {
        return Err(AppError::Conflict);
    }

    let linked = linked_tasks(&txn, project_id, pull_request_id).await?;
    if linked
        .iter()
        .any(|(_, task_project_id)| !authorized_project_ids.contains(task_project_id))
    {
        return Err(AppError::Forbidden);
    }
    let activity = PullRequestRefActivity {
        host: super::repository::get(&txn, pull_request.repository_id)
            .await?
            .host,
        number: pull_request.number,
        html_url: pull_request.html_url.clone(),
        pull_request_id,
    };
    for (task_id, task_project_id) in linked {
        dispatch(
            &txn,
            &TaskEventContext {
                project_id: task_project_id,
                task_id,
                actor_id: Some(user_id),
                notify: true,
            },
            TaskEvent::MergeEffectsAcknowledged(activity.clone()),
        )
        .await?;
    }

    let mut active: forge_pull_requests::ActiveModel = pull_request.into();
    active.merge_effects_processed_at = Set(Some(Utc::now().into()));
    active.merge_effects_acknowledged_by = Set(Some(user_id));
    active.update(&txn).await?;
    txn.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_wins_over_plain_refs_to_the_same_task() {
        let task = Uuid::new_v4();
        assert_eq!(
            closes_by_task([(task, false), (task, true), (task, false)]),
            BTreeMap::from([(task, true)])
        );
    }

    #[test]
    fn overlapping_sources_collapse_to_one_entry_per_task() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        // タイトル・本文・ブランチ・manual の順に並べた参照
        let title = [(a, false)];
        let body = [(a, false), (b, false)];
        let branch = [(b, false)];
        let manual = [(b, true)];
        assert_eq!(
            closes_by_task(title.into_iter().chain(body).chain(branch).chain(manual)),
            BTreeMap::from([(a, false), (b, true)])
        );
        assert!(closes_by_task([]).is_empty());
    }
}
