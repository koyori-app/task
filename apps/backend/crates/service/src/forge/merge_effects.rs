//! マージ時の副作用（docs/dev/features/tasks/github-tasks/webhook.md の「マージ時副作用」）と、
//! 副作用を実行しないまま確認済みにする操作（docs/dev/features/tasks/github-tasks/index.md の `merge-effects/acknowledge`）。
//!
//! どちらも PR 行をロックして `merge_effects_processed_at IS NULL` を確かめてから列を設定するので、
//! 再送・並行ジョブ・確認済み操作のどの組み合わせでも副作用は一度だけになる。

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, JoinType, QueryFilter, QueryOrder, QuerySelect, RelationTrait, TransactionTrait,
    prelude::Uuid, sea_query::LockType,
};

use entity::{forge_pull_request_links, forge_pull_requests, project_statuses, projects, tasks};

use super::events::ForgeRepo;
use super::pull_requests::PullRequestSnapshot;
use super::task_refs;
use crate::error::AppError;
use crate::notifications::notify_status_changed;
use crate::task_activities::{record_activity, record_activity_once};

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
    let Some(pull_request) = forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::ProjectId.eq(project_id))
        .filter(forge_pull_requests::Column::Host.eq(&repo.host))
        .filter(forge_pull_requests::Column::HostUrl.eq(&repo.host_url))
        .filter(forge_pull_requests::Column::RepoOwner.eq(&repo.repo_owner))
        .filter(forge_pull_requests::Column::RepoName.eq(&repo.repo_name))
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
        for target in task_refs::resolve(&txn, project.tenant_id, &task_refs::extract(text)).await?
        {
            targets.push((target.task_id, target.closes));
        }
    }
    // マージ後に足した手動リンクは過去のマージの対象にしない
    if let Some(merged_at) = event.merged_at {
        for link in forge_pull_request_links::Entity::find()
            .filter(forge_pull_request_links::Column::PullRequestId.eq(pull_request_id))
            .filter(forge_pull_request_links::Column::Source.eq("manual"))
            .filter(forge_pull_request_links::Column::CreatedAt.lte(merged_at))
            .all(&txn)
            .await?
        {
            targets.push((link.task_id, link.closes));
        }
    }
    let closes = closes_by_task(targets);

    let payload = serde_json::json!({
        "host": repo.host,
        "number": number,
        "title": event.title,
        "author_handle": event.author_handle,
        "html_url": event.html_url,
        "state": "merged",
    });
    let mut pending_push = Vec::new();
    for task_id in closes
        .into_iter()
        .filter_map(|(task_id, closes)| closes.then_some(task_id))
    {
        let Some(task) = tasks::Entity::find_by_id(task_id)
            .filter(tasks::Column::DeletedAt.is_null())
            .lock(LockType::Update)
            .one(&txn)
            .await?
        else {
            continue;
        };
        let current = project_statuses::Entity::find_by_id(task.status_id)
            .one(&txn)
            .await?;
        if current.as_ref().is_some_and(|status| status.is_done_state) {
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
        let Some(done) = project_statuses::Entity::find()
            .filter(project_statuses::Column::ProjectId.eq(task.project_id))
            .filter(project_statuses::Column::IsDoneState.eq(true))
            .order_by_desc(project_statuses::Column::IsDefaultDone)
            .order_by_asc(project_statuses::Column::Position)
            .one(&txn)
            .await?
        else {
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
        active.completed_at = Set(Some(completed_at.unwrap_or_else(|| now.into())));
        active.updated_at = Set(now.into());
        active.update(&txn).await?;
        // 通常のタスク更新と同じく、取り込み元 Issue への書き戻し要求を同じトランザクションで残す。
        // コミット後に積めなくても、印が残るのでスイープが拾う
        if crate::github::sync::mark_pending_push(&txn, task_id).await? {
            pending_push.push(task_id);
        }

        record_activity_once(
            &txn,
            task_id,
            None,
            PULL_REQUEST_MERGED_EVENT,
            payload.clone(),
            &format!("{PULL_REQUEST_MERGED_EVENT}:{pull_request_id}:{task_id}"),
        )
        .await?;
        record_activity(
            &txn,
            task_id,
            None,
            "status_changed",
            serde_json::json!({ "from": from, "to": done.name }),
        )
        .await?;
        notify_status_changed(&txn, task_project_id, task_id, None, &from, &done.name).await?;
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
pub async fn linked_tasks<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    pull_request_id: Uuid,
) -> Result<Vec<(Uuid, Uuid)>, DbErr> {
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
    db: &DatabaseConnection,
    project_id: Uuid,
    pull_request_id: Uuid,
    user_id: Uuid,
    authorized_project_ids: &BTreeSet<Uuid>,
) -> Result<(), AppError> {
    let txn = db.begin().await?;
    let pull_request = forge_pull_requests::Entity::find_by_id(pull_request_id)
        .filter(forge_pull_requests::Column::ProjectId.eq(project_id))
        .lock(LockType::Update)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if pull_request.state != "merged" || pull_request.merge_effects_processed_at.is_some() {
        return Err(AppError::Conflict);
    }

    let linked = linked_tasks(&txn, project_id, pull_request_id).await?;
    if linked
        .iter()
        .any(|(_, task_project_id)| !authorized_project_ids.contains(task_project_id))
    {
        return Err(AppError::Forbidden);
    }
    let payload = serde_json::json!({
        "host": pull_request.host,
        "pull_request_id": pull_request_id,
        "number": pull_request.number,
        "html_url": pull_request.html_url,
    });
    for (task_id, _) in linked {
        record_activity_once(
            &txn,
            task_id,
            Some(user_id),
            MERGE_EFFECTS_ACKNOWLEDGED_EVENT,
            payload.clone(),
            &format!("{MERGE_EFFECTS_ACKNOWLEDGED_EVENT}:{pull_request_id}:{task_id}"),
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
