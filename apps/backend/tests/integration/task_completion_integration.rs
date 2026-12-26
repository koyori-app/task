//! 担当者ごとの完了（TASK-494、docs/dev/features/tasks/1.core.md の「担当者」）。
//!
//! `require_all_assignees_done` が on のタスクは、担当者全員が自分の分を完了にして初めて完了になる。
//! 完了ステータスへの直接移動は、未完了の担当者が残るかぎり 409 `assignees-not-done`。

use crate::common::{
    TestApp, TestUser, create_status, ensure_tenant_member_for_project, json_body, progress_of,
    set_auto_progress,
};
use axum::http::StatusCode;
use entity::{task_activities, task_assignees, tasks};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, prelude::Uuid};
use serde_json::{Value, json};

struct Fx {
    tenant_id: Uuid,
    project_id: Uuid,
    owner: TestUser,
    b: TestUser,
    c: TestUser,
    todo: Uuid,
    done: Uuid,
}

impl Fx {
    fn tasks_path(&self) -> String {
        format!(
            "/v1/tenants/{}/projects/{}/tasks",
            self.tenant_id, self.project_id
        )
    }
    fn task_path(&self, task_id: Uuid) -> String {
        format!("{}/{task_id}", self.tasks_path())
    }
    fn assignee_path(&self, task_id: Uuid, user_id: Uuid, action: &str) -> String {
        format!("{}/assignees/{user_id}/{action}", self.task_path(task_id))
    }
}

async fn login(app: &mut TestApp, user: &TestUser) {
    app.login_session_no_content(&user.email, &user.password)
        .await;
}

/// owner / b / c の 3 人がいるプロジェクトと、Todo（既定）・Done（完了）のステータス。
/// 終わったときは owner でログインしている。
async fn setup(app: &mut TestApp) -> Fx {
    let owner = app.insert_user(false, false).await;
    let b = app.insert_user(false, false).await;
    let c = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    ensure_tenant_member_for_project(&app.state.db, tp.project_id, b.id).await;
    ensure_tenant_member_for_project(&app.state.db, tp.project_id, c.id).await;
    login(app, &owner).await;
    let todo = create_status(app, &tp, "Todo", false).await;
    let done = create_status(app, &tp, "Done", true).await;
    Fx {
        tenant_id: tp.tenant_id,
        project_id: tp.project_id,
        owner,
        b,
        c,
        todo,
        done,
    }
}

fn assignees(users: &[&TestUser]) -> Value {
    Value::Array(
        users
            .iter()
            .map(|u| json!({ "user_id": u.id, "role": "assignee" }))
            .collect(),
    )
}

/// 現在ログインしている利用者でタスクを作る。
async fn create_task(
    app: &TestApp,
    fx: &Fx,
    users: &[&TestUser],
    require_all: bool,
    status: Uuid,
) -> reqwest::Response {
    app.post_json_with_session(
        &fx.tasks_path(),
        json!({
            "title": "task",
            "status_id": status,
            "assignees": assignees(users),
            "require_all_assignees_done": require_all,
        }),
    )
    .await
}

async fn create_ok(
    app: &TestApp,
    fx: &Fx,
    users: &[&TestUser],
    require_all: bool,
    status: Uuid,
) -> Uuid {
    let res = create_task(app, fx, users, require_all, status).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let body = json_body(res).await;
    assert_eq!(body["require_all_assignees_done"], require_all);
    body["id"].as_str().expect("id").parse().expect("uuid")
}

async fn complete(app: &TestApp, fx: &Fx, task: Uuid, user: Uuid) -> reqwest::Response {
    app.post_json_with_session(&fx.assignee_path(task, user, "complete"), json!({}))
        .await
}

async fn reopen(app: &TestApp, fx: &Fx, task: Uuid, user: Uuid) -> reqwest::Response {
    app.post_json_with_session(&fx.assignee_path(task, user, "reopen"), json!({}))
        .await
}

async fn put(app: &TestApp, fx: &Fx, task: Uuid, body: Value) -> reqwest::Response {
    app.put_json_with_session(&fx.task_path(task), body).await
}

async fn message(res: reqwest::Response) -> String {
    json_body(res).await["message"]
        .as_str()
        .expect("message")
        .to_string()
}

async fn task_row(app: &TestApp, task: Uuid) -> tasks::Model {
    tasks::Entity::find_by_id(task)
        .one(&app.state.db)
        .await
        .expect("query task")
        .expect("task row")
}

async fn assignee_rows(app: &TestApp, task: Uuid) -> Vec<task_assignees::Model> {
    task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task))
        .all(&app.state.db)
        .await
        .expect("query assignees")
}

async fn completed_count(app: &TestApp, task: Uuid) -> usize {
    assignee_rows(app, task)
        .await
        .iter()
        .filter(|a| a.completed_at.is_some())
        .count()
}

fn completed_in(body: &Value) -> usize {
    body["assignees"]
        .as_array()
        .expect("assignees")
        .iter()
        .filter(|a| !a["completed_at"].is_null())
        .count()
}

async fn activity_count(app: &TestApp, task: Uuid, event_type: &str) -> u64 {
    task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(task))
        .filter(task_activities::Column::EventType.eq(event_type))
        .count(&app.state.db)
        .await
        .expect("count activities")
}

#[tokio::test]
async fn task_completes_only_after_every_assignee_is_done() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;

    // 1 人目: ステータスは動かず、完了が 1 つ入る
    let first = complete(&app, &fx, task, fx.owner.id).await;
    assert_eq!(first.status(), StatusCode::OK);
    let body = json_body(first).await;
    assert_eq!(body["status_id"], fx.todo.to_string());
    assert_eq!(completed_in(&body), 1);
    assert!(task_row(&app, task).await.completed_at.is_none());

    // 同じ人の 2 回目は冪等
    let again = complete(&app, &fx, task, fx.owner.id).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(activity_count(&app, task, "assignee_completed").await, 1);

    // 2 人目: 既定の完了ステータスへ移る
    login(&mut app, &fx.b).await;
    let second = complete(&app, &fx, task, fx.b.id).await;
    assert_eq!(second.status(), StatusCode::OK);
    let body = json_body(second).await;
    assert_eq!(body["status_id"], fx.done.to_string());
    assert!(!body["completed_at"].is_null());
    assert_eq!(completed_in(&body), 2);
    assert_eq!(activity_count(&app, task, "status_changed").await, 1);
    assert_eq!(activity_count(&app, task, "assignee_completed").await, 2);
    assert_eq!(task_row(&app, task).await.status_id, fx.done);
}

#[tokio::test]
async fn direct_move_to_done_is_rejected_while_someone_is_pending() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let blocked = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;

    let res = put(&app, &fx, blocked, json!({ "status_id": fx.done })).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(message(res).await, "assignees-not-done");
    let row = task_row(&app, blocked).await;
    assert_eq!(row.status_id, fx.todo, "DB は変わらない");
    assert!(row.completed_at.is_none());

    // 対照: 設定 off の同じタスク
    let off = create_ok(&app, &fx, &[&fx.owner, &fx.b], false, fx.todo).await;
    let res = put(&app, &fx, off, json!({ "status_id": fx.done })).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(task_row(&app, off).await.status_id, fx.done);

    // 対照: 設定 on でも担当者 0 人なら止めない
    let nobody = create_ok(&app, &fx, &[], true, fx.todo).await;
    let res = put(&app, &fx, nobody, json!({ "status_id": fx.done })).await;
    assert_eq!(res.status(), StatusCode::OK);

    // 同じ要求で設定を on にしても、未完了の担当者が残れば止まる
    let later = create_ok(&app, &fx, &[&fx.owner], false, fx.todo).await;
    let res = put(
        &app,
        &fx,
        later,
        json!({ "status_id": fx.done, "require_all_assignees_done": true }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(task_row(&app, later).await.status_id, fx.todo);
    assert!(!task_row(&app, later).await.require_all_assignees_done);
}

#[tokio::test]
async fn only_the_assignee_can_complete_their_own_part() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;

    // 他人の分は 403（完了も取り消しも）
    let res = complete(&app, &fx, task, fx.b.id).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = reopen(&app, &fx, task, fx.b.id).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(completed_count(&app, task).await, 0);

    // 担当者でない本人は 404
    login(&mut app, &fx.c).await;
    let res = complete(&app, &fx, task, fx.c.id).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // 設定 off のタスクは 409
    login(&mut app, &fx.owner).await;
    let off = create_ok(&app, &fx, &[&fx.owner], false, fx.todo).await;
    let res = complete(&app, &fx, off, fx.owner.id).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(message(res).await, "completion-not-required");
    let res = reopen(&app, &fx, off, fx.owner.id).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);

    // 対照: 本人は 200
    let res = complete(&app, &fx, task, fx.owner.id).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(completed_count(&app, task).await, 1);
}

#[tokio::test]
async fn reopening_the_task_clears_everyones_completion() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;
    complete(&app, &fx, task, fx.owner.id).await;
    login(&mut app, &fx.b).await;
    complete(&app, &fx, task, fx.b.id).await;
    assert_eq!(task_row(&app, task).await.status_id, fx.done);
    assert_eq!(completed_count(&app, task).await, 2);

    // 完了から未完了へ戻すと、全員の完了が消える
    let res = put(&app, &fx, task, json!({ "status_id": fx.todo })).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(completed_count(&app, task).await, 0);
    assert!(task_row(&app, task).await.completed_at.is_none());

    // 戻した直後の直接完了は止まる
    let res = put(&app, &fx, task, json!({ "status_id": fx.done })).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(message(res).await, "assignees-not-done");
}

#[tokio::test]
async fn reopen_own_part() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;

    // 未完了のタスクでは取り消せる
    complete(&app, &fx, task, fx.owner.id).await;
    assert_eq!(completed_count(&app, task).await, 1);
    let res = reopen(&app, &fx, task, fx.owner.id).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(completed_in(&json_body(res).await), 0);
    assert_eq!(completed_count(&app, task).await, 0);
    assert_eq!(activity_count(&app, task, "assignee_reopened").await, 1);

    // 完了済みのタスクでは取り消せない
    complete(&app, &fx, task, fx.owner.id).await;
    login(&mut app, &fx.b).await;
    complete(&app, &fx, task, fx.b.id).await;
    assert_eq!(task_row(&app, task).await.status_id, fx.done);
    let res = reopen(&app, &fx, task, fx.b.id).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(message(res).await, "task-already-done");
    assert_eq!(completed_count(&app, task).await, 2);
}

#[tokio::test]
async fn assignee_changes() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;
    complete(&app, &fx, task, fx.owner.id).await;

    // 足した担当者は未完了で始まる
    let res = put(
        &app,
        &fx,
        task,
        json!({ "assignees": assignees(&[&fx.owner, &fx.b, &fx.c]) }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let rows = assignee_rows(&app, task).await;
    assert_eq!(rows.len(), 3);
    assert_eq!(completed_count(&app, task).await, 1);

    // 同じ要求で完了へ移すときは、置き換え後の担当者で判定する
    let res = put(
        &app,
        &fx,
        task,
        json!({ "assignees": assignees(&[&fx.owner, &fx.c]), "status_id": fx.done }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(assignee_rows(&app, task).await.len(), 3, "全体が巻き戻る");

    // 未完了の担当者を外しても、自動では完了にならない
    let res = put(
        &app,
        &fx,
        task,
        json!({ "assignees": assignees(&[&fx.owner]) }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(task_row(&app, task).await.status_id, fx.todo);
    assert_eq!(completed_count(&app, task).await, 1);

    // その後の直接完了は通る
    let res = put(&app, &fx, task, json!({ "status_id": fx.done })).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(task_row(&app, task).await.status_id, fx.done);

    // 完了済みのタスクは、担当者を足しても動かさない
    let res = put(
        &app,
        &fx,
        task,
        json!({ "assignees": assignees(&[&fx.owner, &fx.c]) }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(task_row(&app, task).await.status_id, fx.done);
}

#[tokio::test]
async fn turning_the_rule_off_clears_completions() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;
    complete(&app, &fx, task, fx.owner.id).await;
    assert_eq!(completed_count(&app, task).await, 1);

    let res = put(
        &app,
        &fx,
        task,
        json!({ "require_all_assignees_done": false }),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json_body(res).await["require_all_assignees_done"], false);
    assert_eq!(completed_count(&app, task).await, 0);
    assert_eq!(
        activity_count(&app, task, "completion_rule_changed").await,
        1
    );

    // off になったので直接完了できる
    let res = put(&app, &fx, task, json!({ "status_id": fx.done })).await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn create_with_rule_and_done_status_is_rejected() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;

    let res = create_task(&app, &fx, &[&fx.owner], true, fx.done).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(message(res).await, "assignees-not-done");

    // 対照: 未完了ステータスなら作れる
    let task = create_ok(&app, &fx, &[&fx.owner], true, fx.todo).await;
    assert!(task_row(&app, task).await.require_all_assignees_done);
    // 対照: 設定 off なら完了ステータスでも作れる
    create_ok(&app, &fx, &[&fx.owner], false, fx.done).await;
}

#[tokio::test]
async fn last_completion_fails_when_required_custom_field_is_missing() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;
    let field = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/custom-fields",
                fx.tenant_id, fx.project_id
            ),
            json!({ "name": "Points", "field_type": "number", "is_required": true }),
        )
        .await;
    assert_eq!(field.status(), StatusCode::CREATED);

    assert_eq!(
        complete(&app, &fx, task, fx.owner.id).await.status(),
        StatusCode::OK
    );
    login(&mut app, &fx.b).await;
    let res = complete(&app, &fx, task, fx.b.id).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    // 最後の人の完了も記録されず、ステータスも動かない
    assert_eq!(completed_count(&app, task).await, 1);
    assert_eq!(task_row(&app, task).await.status_id, fx.todo);
}

/// タスク行を `FOR NO KEY UPDATE` でロックして保持するトランザクション。
/// 担当者の追加・削除が先にタスク行を `FOR UPDATE` で取るなら、これが解けるまで待つ。
/// （外部キーの検査が取る `FOR KEY SHARE` とは衝突しないので、タスク行を先に取らない旧実装は待たずに終わる）
async fn hold_task_row(app: &TestApp, task: Uuid) -> sea_orm::DatabaseTransaction {
    use sea_orm::{ConnectionTrait, TransactionTrait};
    let txn = app.state.db.begin().await.expect("begin");
    txn.execute_unprepared(&format!(
        "SELECT id FROM tasks WHERE id = '{task}' FOR NO KEY UPDATE"
    ))
    .await
    .expect("lock task row");
    txn
}

/// 担当者の追加・削除・ロール変更は、完了処理と同じ順（タスク行 → 担当者行）でロックする。
/// タスク行が他で掴まれている間は進まず、解けると完了する。
#[tokio::test]
async fn assignee_changes_wait_for_the_task_row_lock() {
    use std::time::Duration;
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;

    // ロール変更
    let txn = hold_task_row(&app, task).await;
    let role_path = format!("{}/assignees/{}", fx.task_path(task), fx.b.id);
    let role = app.put_json_with_session(&role_path, json!({ "role": "reviewer" }));
    tokio::pin!(role);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut role)
            .await
            .is_err(),
        "タスク行のロックが解けるまでロール変更は進まない"
    );
    txn.commit().await.expect("commit");
    assert_eq!(role.await.status(), StatusCode::OK);
    let rows = assignee_rows(&app, task).await;
    assert!(
        rows.iter()
            .any(|a| a.user_id == fx.b.id && a.role == "reviewer")
    );

    // 削除
    let txn = hold_task_row(&app, task).await;
    let remove_path = format!("{}/assignees/{}", fx.task_path(task), fx.b.id);
    let remove = app.delete_with_session(&remove_path);
    tokio::pin!(remove);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut remove)
            .await
            .is_err(),
        "タスク行のロックが解けるまで削除は進まない"
    );
    txn.commit().await.expect("commit");
    assert_eq!(remove.await.status(), StatusCode::NO_CONTENT);
    assert_eq!(assignee_rows(&app, task).await.len(), 1);

    // 追加
    let txn = hold_task_row(&app, task).await;
    let add_path = format!("{}/assignees", fx.task_path(task));
    let add =
        app.post_json_with_session(&add_path, json!({ "user_id": fx.c.id, "role": "assignee" }));
    tokio::pin!(add);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut add)
            .await
            .is_err(),
        "タスク行のロックが解けるまで追加は進まない"
    );
    txn.commit().await.expect("commit");
    assert_eq!(add.await.status(), StatusCode::CREATED);
    assert_eq!(assignee_rows(&app, task).await.len(), 2);
}

/// 「自分の分の完了」と、同じ担当者の削除・別の担当者の追加が同時に来ても、
/// デッドロックや 500 にならず、どちらの順でも矛盾しない状態に収まる。
#[tokio::test]
async fn completing_while_assignees_change_never_errors() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;

    for _ in 0..8 {
        // (a)(b) 完了と、同じ担当者の削除
        let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;
        let remove_path = format!("{}/assignees/{}", fx.task_path(task), fx.owner.id);
        let (done, removed) = tokio::join!(
            complete(&app, &fx, task, fx.owner.id),
            app.delete_with_session(&remove_path),
        );
        assert_eq!(removed.status(), StatusCode::NO_CONTENT);
        // 先に消えていれば 404（500 ではない）、先に完了していれば 200
        assert!(
            matches!(done.status(), StatusCode::OK | StatusCode::NOT_FOUND),
            "完了は 200 か 404: {}",
            done.status()
        );

        // (c) 最後の 1 人の完了と、担当者の追加
        let task = create_ok(&app, &fx, &[&fx.owner], true, fx.todo).await;
        let add_path = format!("{}/assignees", fx.task_path(task));
        let (done, added) = tokio::join!(
            complete(&app, &fx, task, fx.owner.id),
            app.post_json_with_session(
                &add_path,
                json!({ "user_id": fx.c.id, "role": "assignee" }),
            ),
        );
        assert_eq!(done.status(), StatusCode::OK);
        assert_eq!(added.status(), StatusCode::CREATED);
        let row = task_row(&app, task).await;
        let rows = assignee_rows(&app, task).await;
        assert_eq!(rows.len(), 2);
        if row.status_id == fx.done {
            // 追加より先に完了した（完了済みのタスクは担当者の増減で動かさない）
            assert!(
                rows.iter()
                    .any(|a| a.user_id == fx.owner.id && a.completed_at.is_some())
            );
        } else {
            // 追加が先なら、追加された人が未完了のまま完了へ移らない
            assert_eq!(row.status_id, fx.todo);
            assert!(
                rows.iter()
                    .any(|a| a.user_id == fx.c.id && a.completed_at.is_none())
            );
        }
    }
}

/// 完了済みで、全員が自分の分を完了にしているタスク（ルール on）。
async fn done_task_with_completed_assignees(app: &TestApp, fx: &Fx) -> Uuid {
    use sea_orm::{ActiveModelTrait, Set, sea_query::Expr};
    let task = create_ok(app, fx, &[&fx.owner, &fx.b], false, fx.done).await;
    tasks::Entity::update_many()
        .col_expr(tasks::Column::RequireAllAssigneesDone, Expr::value(true))
        .filter(tasks::Column::Id.eq(task))
        .exec(&app.state.db)
        .await
        .expect("turn the rule on");
    for row in assignee_rows(app, task).await {
        let mut active: task_assignees::ActiveModel = row.into();
        active.completed_at = Set(Some(chrono::Utc::now().into()));
        active.update(&app.state.db).await.expect("complete");
    }
    assert_eq!(completed_count(app, task).await, 2);
    task
}

/// 完了を巻き戻す側（`reset` ）が、担当者の削除（タスク行 → 担当者行の順）と重なってもデッドロックしない。
///
/// 削除側に見立てたトランザクションでタスク行を握っている間に `reset` を始め、
/// そのあと同じトランザクションで担当者行を消す。`reset` が先に担当者行を更新する順序だと、
/// 互いに相手の行を待ってデッドロックになり、どちらかがエラーになる。
async fn assert_reset_does_not_deadlock_with_assignee_removal<F>(
    app: &TestApp,
    task: Uuid,
    victim: Uuid,
    reset: F,
) -> reqwest::Response
where
    F: std::future::Future<Output = reqwest::Response>,
{
    use sea_orm::ConnectionTrait;
    use std::time::Duration;
    let txn = hold_task_row(app, task).await;
    tokio::pin!(reset);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut reset)
            .await
            .is_err(),
        "タスク行のロックが解けるまで巻き戻しは進まない"
    );
    txn.execute_unprepared(&format!(
        "DELETE FROM task_assignees WHERE task_id = '{task}' AND user_id = '{victim}'"
    ))
    .await
    .expect("担当者の削除がデッドロックで失敗した");
    txn.commit().await.expect("commit");
    reset.await
}

/// 完了フラグを外すと、そのステータスのタスクの担当者の完了が消える。担当者の削除と重なってもエラーにならない。
#[tokio::test]
async fn demoting_done_status_does_not_deadlock_with_assignee_removal() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let spare = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                fx.tenant_id, fx.project_id
            ),
            json!({ "name": "Closed", "color": "#336699", "position": 3, "category": "done" }),
        )
        .await;
    assert_eq!(spare.status(), StatusCode::CREATED);
    let task = done_task_with_completed_assignees(&app, &fx).await;

    let status_path = format!(
        "/v1/tenants/{}/projects/{}/statuses/{}",
        fx.tenant_id, fx.project_id, fx.done
    );
    let res = assert_reset_does_not_deadlock_with_assignee_removal(
        &app,
        task,
        fx.b.id,
        app.put_json_with_session(&status_path, json!({ "category": "todo" })),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(completed_count(&app, task).await, 0);
    assert_eq!(assignee_rows(&app, task).await.len(), 1);
}

/// 完了ステータスを消して未完了へ移すときも同じ。
#[tokio::test]
async fn deleting_done_status_does_not_deadlock_with_assignee_removal() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let spare = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                fx.tenant_id, fx.project_id
            ),
            json!({ "name": "Closed", "color": "#336699", "position": 3, "category": "done" }),
        )
        .await;
    assert_eq!(spare.status(), StatusCode::CREATED);
    let task = done_task_with_completed_assignees(&app, &fx).await;

    let status_path = format!(
        "/v1/tenants/{}/projects/{}/statuses/{}?migrate_to_status_id={}",
        fx.tenant_id, fx.project_id, fx.done, fx.todo
    );
    let res = assert_reset_does_not_deadlock_with_assignee_removal(
        &app,
        task,
        fx.b.id,
        app.delete_with_session(&status_path),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(task_row(&app, task).await.status_id, fx.todo);
    assert_eq!(completed_count(&app, task).await, 0);
}

// ---- 完了時に進捗を 100% にする設定（TASK-686） ----

/// 更新して、応答の進捗と DB の (進捗, 退避) を返す。退避は応答に出さない
async fn put_progress(app: &TestApp, fx: &Fx, task: Uuid, body: Value) -> (i16, Option<i16>) {
    let res = put(app, fx, task, body).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = json_body(res).await;
    assert!(body.get("progress_before_done").is_none());
    let row = progress_of(&app.state.db, task).await;
    assert_eq!(body["progress_pct"], row.0);
    row
}

async fn create_with_progress(app: &TestApp, fx: &Fx, status: Uuid, progress: i16) -> Uuid {
    let task = create_ok(app, fx, &[], false, fx.todo).await;
    put_progress(app, fx, task, json!({ "progress_pct": progress })).await;
    if status != fx.todo {
        put_progress(app, fx, task, json!({ "status_id": status })).await;
    }
    task
}

/// 設定の API で有効にし、完了で 100% になり、再開で元の進捗に戻る
#[tokio::test]
async fn done_sets_progress_to_100_and_reopening_restores_it() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let res = app
        .put_json_with_session(
            &format!("/v1/tenants/{}/projects/{}", fx.tenant_id, fx.project_id),
            json!({ "auto_progress_on_done": true }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(json_body(res).await["auto_progress_on_done"], true);

    // 0 と 100 も元の値として戻す
    for before in [37, 0, 100] {
        let task = create_with_progress(&app, &fx, fx.todo, before).await;
        for _ in 0..2 {
            let done = put_progress(&app, &fx, task, json!({ "status_id": fx.done })).await;
            assert_eq!(done, (100, Some(before)));
            let reopened = put_progress(&app, &fx, task, json!({ "status_id": fx.todo })).await;
            assert_eq!(reopened, (before, None));
        }
    }
}

#[tokio::test]
async fn progress_is_untouched_while_the_setting_is_off() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let task = create_with_progress(&app, &fx, fx.done, 37).await;
    assert_eq!(progress_of(&app.state.db, task).await, (37, None));

    // 有効にしても、既に完了のタスクは変えない（同じ完了への再送でも退避しない）
    set_auto_progress(&app.state.db, fx.project_id, true).await;
    assert_eq!(progress_of(&app.state.db, task).await, (37, None));
    let same = put_progress(&app, &fx, task, json!({ "status_id": fx.done })).await;
    assert_eq!(same, (37, None));
    let reopened = put_progress(&app, &fx, task, json!({ "status_id": fx.todo })).await;
    assert_eq!(reopened, (37, None));

    // 自動で 100% にした後に無効へ戻しても、再開では元の値に戻す
    put_progress(&app, &fx, task, json!({ "status_id": fx.done })).await;
    set_auto_progress(&app.state.db, fx.project_id, false).await;
    assert_eq!(progress_of(&app.state.db, task).await, (100, Some(37)));
    let reopened = put_progress(&app, &fx, task, json!({ "status_id": fx.todo })).await;
    assert_eq!(reopened, (37, None));
}

#[tokio::test]
async fn saved_progress_survives_updates_that_stay_done() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let tp = crate::common::TestTenantProject {
        tenant_id: fx.tenant_id,
        project_id: fx.project_id,
    };
    let other_done = create_status(&app, &tp, "Closed", true).await;
    set_auto_progress(&app.state.db, fx.project_id, true).await;
    let task = create_with_progress(&app, &fx, fx.done, 37).await;

    for body in [
        json!({ "status_id": fx.done }),
        json!({ "status_id": fx.done, "progress_pct": 60 }),
        json!({ "status_id": other_done, "progress_pct": 60 }),
        json!({ "title": "renamed" }),
        json!({ "is_archived": true }),
        json!({ "progress_pct": 100 }),
    ] {
        let after = put_progress(&app, &fx, task, body.clone()).await;
        assert_eq!(after, (100, Some(37)), "{body}");
    }
    let reopened = put_progress(&app, &fx, task, json!({ "status_id": fx.todo })).await;
    assert_eq!(reopened, (37, None));
}

#[tokio::test]
async fn explicit_progress_wins_except_when_entering_done() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    set_auto_progress(&app.state.db, fx.project_id, true).await;

    // 完了への移動では 100% を優先し、退避は移す前の値
    let task = create_with_progress(&app, &fx, fx.todo, 37).await;
    let done = json!({ "status_id": fx.done, "progress_pct": 60 });
    let after = put_progress(&app, &fx, task, done).await;
    assert_eq!(after, (100, Some(37)));

    // 完了の後の手での修正は、再開しても残る
    let edited = put_progress(&app, &fx, task, json!({ "progress_pct": 60 })).await;
    assert_eq!(edited, (60, None));
    let reopened = put_progress(&app, &fx, task, json!({ "status_id": fx.todo })).await;
    assert_eq!(reopened, (60, None));

    // 再開と同時の指定は、退避した値より優先する
    put_progress(&app, &fx, task, json!({ "status_id": fx.done })).await;
    let reopen = json!({ "status_id": fx.todo, "progress_pct": 5 });
    assert_eq!(put_progress(&app, &fx, task, reopen).await, (5, None));

    // 範囲外は拒み、行を変えない
    put_progress(&app, &fx, task, json!({ "status_id": fx.done })).await;
    for value in [-1, 101] {
        let body = json!({ "status_id": fx.todo, "progress_pct": value });
        let res = put(&app, &fx, task, body).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(progress_of(&app.state.db, task).await, (100, Some(5)));
    }
}

#[tokio::test]
async fn tasks_created_as_done_keep_the_requested_progress_for_reopening() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    let bulk_path = format!("{}/bulk-create", fx.tasks_path());
    for (enabled, expected) in [
        (true, [(100, Some(40)), (100, Some(0)), (40, None)]),
        (false, [(40, None), (0, None), (40, None)]),
    ] {
        set_auto_progress(&app.state.db, fx.project_id, enabled).await;
        let items = [
            json!({ "title": "a", "status_id": fx.done, "progress_pct": 40 }),
            json!({ "title": "b", "status_id": fx.done }),
            json!({ "title": "c", "status_id": fx.todo, "progress_pct": 40 }),
        ];
        let mut created = Vec::new();
        for item in &items {
            let res = app
                .post_json_with_session(&fx.tasks_path(), item.clone())
                .await;
            assert_eq!(res.status(), StatusCode::CREATED);
            created.push(json_body(res).await);
        }
        let res = app
            .post_json_with_session(&bulk_path, json!({ "tasks": items }))
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        created.extend(
            json_body(res).await["tasks"]
                .as_array()
                .expect("tasks")
                .clone(),
        );
        assert_eq!(created.len(), 6);
        for (i, body) in created.iter().enumerate() {
            let id: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");
            let row = progress_of(&app.state.db, id).await;
            assert_eq!(row, expected[i % 3], "enabled={enabled} {i}");
            assert_eq!(body["progress_pct"], row.0);
        }
        // 再開で作成時の値に戻る
        let first: Uuid = created[0]["id"].as_str().unwrap().parse().unwrap();
        let reopened = put_progress(&app, &fx, first, json!({ "status_id": fx.todo })).await;
        assert_eq!(reopened, (40, None));
    }
}

#[tokio::test]
async fn progress_changes_only_when_the_last_assignee_finishes() {
    let mut app = TestApp::new().await;
    let fx = setup(&mut app).await;
    set_auto_progress(&app.state.db, fx.project_id, true).await;
    let task = create_ok(&app, &fx, &[&fx.owner, &fx.b], true, fx.todo).await;
    put_progress(&app, &fx, task, json!({ "progress_pct": 37 })).await;

    // 未完了の担当者が残る間は、直接の移動が 409 になり、2 つの列とも変わらない
    let res = put(&app, &fx, task, json!({ "status_id": fx.done })).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(message(res).await, "assignees-not-done");
    assert_eq!(progress_of(&app.state.db, task).await, (37, None));

    let res = complete(&app, &fx, task, fx.owner.id).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(progress_of(&app.state.db, task).await, (37, None));

    login(&mut app, &fx.b).await;
    // 2 回目は完了済みのまま（退避し直さない）
    for _ in 0..2 {
        let res = complete(&app, &fx, task, fx.b.id).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(json_body(res).await["progress_pct"], 100);
        assert_eq!(progress_of(&app.state.db, task).await, (100, Some(37)));
    }
}
