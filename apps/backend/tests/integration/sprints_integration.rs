use crate::common::{TestApp, TestTenantProject, TestUser, create_status};
use axum::http::StatusCode;
use chrono::{Duration, NaiveDate, Utc};
use entity::sprints;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ConnectionTrait, EntityTrait, Statement};
use uuid::Uuid;

fn sprints_base(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/sprints",
        tp.tenant_id, tp.project_id
    )
}

async fn setup_project(app: &mut TestApp) -> (TestUser, TestTenantProject) {
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    (user, tp)
}

async fn create_sprint(app: &TestApp, tp: &TestTenantProject, name: &str) -> Uuid {
    let response = app
        .post_json_with_session(
            &sprints_base(tp),
            serde_json::json!({
                "name": name,
                "goal": "ship it",
                "start_date": "2026-06-01",
                "end_date": "2026-06-14",
            }),
        )
        .await;
    let status = response.status();
    let text = response.text().await.expect("sprint body");
    assert_eq!(status, StatusCode::CREATED, "create sprint failed: {text}");
    let body: serde_json::Value = serde_json::from_str(&text).expect("sprint json");
    assert_eq!(body["status"].as_str(), Some("planning"));
    body["id"]
        .as_str()
        .expect("sprint id")
        .parse()
        .expect("uuid")
}

async fn create_task(app: &TestApp, tp: &TestTenantProject, status_id: Uuid, title: &str) -> Uuid {
    let path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );
    let response = app
        .post_json_with_session(
            &path,
            serde_json::json!({
                "title": title,
                "status_id": status_id,
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: serde_json::Value = response.json().await.expect("task json");
    body["id"].as_str().expect("task id").parse().expect("uuid")
}

#[tokio::test]
async fn sprints_integration_suite() {
    let mut app = TestApp::new().await;
    let (user, tp) = setup_project(&mut app).await;
    let todo_status = create_status(&app, &tp, "Todo", false).await;
    let done_status = create_status(&app, &tp, "Done", true).await;

    let sprint_a = create_sprint(&app, &tp, "Sprint A").await;
    let sprint_b = create_sprint(&app, &tp, "Sprint B").await;

    let start_path = format!("{}/{}/start", sprints_base(&tp), sprint_a);
    let start_resp = app
        .post_json_with_session(&start_path, serde_json::json!({}))
        .await;
    assert_eq!(start_resp.status(), StatusCode::OK);
    let started: serde_json::Value = start_resp.json().await.expect("started json");
    assert_eq!(started["status"].as_str(), Some("active"));

    // second active sprint should conflict
    let start_b_path = format!("{}/{}/start", sprints_base(&tp), sprint_b);
    let conflict = app
        .post_json_with_session(&start_b_path, serde_json::json!({}))
        .await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    // assign tasks + burndown detail
    let task1 = create_task(&app, &tp, todo_status, "Task 1").await;
    let task2 = create_task(&app, &tp, todo_status, "Task 2").await;
    let assign_path = format!("{}/{}/tasks", sprints_base(&tp), sprint_a);
    let assign = app
        .post_json_with_session(
            &assign_path,
            serde_json::json!({ "task_ids": [task1, task2] }),
        )
        .await;
    assert_eq!(assign.status(), StatusCode::OK);
    let assigned: Vec<serde_json::Value> = assign.json().await.expect("assigned json");
    assert_eq!(assigned.len(), 2);

    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            app.state.db.get_database_backend(),
            "UPDATE tasks SET created_at = $1::timestamptz, updated_at = $1::timestamptz WHERE id IN ($2, $3)",
            [
                "2026-06-01T09:00:00Z".into(),
                task1.into(),
                task2.into(),
            ],
        ))
        .await
        .expect("set deterministic task timestamps");

    let detail = app
        .get_with_session(&format!("{}/{}", sprints_base(&tp), sprint_a))
        .await;
    assert_eq!(detail.status(), StatusCode::OK);
    let detail_body: serde_json::Value = detail.json().await.expect("detail json");
    assert_eq!(detail_body["task_counts"]["total"].as_u64(), Some(2));
    let burndown = detail_body["burndown"].as_array().expect("burndown array");
    assert!(!burndown.is_empty());
    let first = &burndown[0];
    assert_eq!(first["ideal_remaining"].as_i64(), Some(2));
    let last = burndown.last().expect("last burndown point");
    assert_eq!(last["actual_remaining"].as_u64(), Some(2));

    // mark one task done and verify counts
    let task_path = format!(
        "/v1/tenants/{}/projects/{}/tasks/{}",
        tp.tenant_id, tp.project_id, task1
    );
    let update = app
        .client()
        .put(format!("{}{}", app.base_url(), task_path))
        .json(&serde_json::json!({ "status_id": done_status }))
        .send()
        .await
        .expect("put task");
    assert_eq!(update.status(), StatusCode::OK);

    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            app.state.db.get_database_backend(),
            "UPDATE tasks SET completed_at = $1::timestamptz, updated_at = $1::timestamptz WHERE id = $2",
            ["2026-06-02T12:00:00Z".into(), task1.into()],
        ))
        .await
        .expect("set deterministic completion timestamp");

    let edit_completed = app
        .client()
        .put(format!("{}{}", app.base_url(), task_path))
        .json(&serde_json::json!({ "title": "Task 1 edited after completion" }))
        .send()
        .await
        .expect("edit completed task");
    assert_eq!(edit_completed.status(), StatusCode::OK);
    let edit_body: serde_json::Value = edit_completed.json().await.expect("edit body");
    assert_eq!(
        edit_body["completed_at"].as_str(),
        Some("2026-06-02T12:00:00Z"),
        "editing a completed task must not clear completed_at"
    );

    let detail2 = app
        .get_with_session(&format!("{}/{}", sprints_base(&tp), sprint_a))
        .await;
    let detail2_body: serde_json::Value = detail2.json().await.expect("detail2 json");
    assert_eq!(detail2_body["task_counts"]["done"].as_u64(), Some(1));
    assert_eq!(detail2_body["task_counts"]["in_progress"].as_u64(), Some(1));
    let burndown2 = detail2_body["burndown"].as_array().expect("burndown array");
    let june_1 = &burndown2[0];
    let june_2 = &burndown2[1];
    assert_eq!(june_1["actual_remaining"].as_u64(), Some(2));
    assert_eq!(june_2["actual_remaining"].as_u64(), Some(1));

    // complete sprint moves incomplete to backlog by default
    let complete_path = format!("{}/{}/complete", sprints_base(&tp), sprint_a);
    let self_target = app
        .post_json_with_session(
            &complete_path,
            serde_json::json!({ "move_incomplete_to_sprint_id": sprint_a }),
        )
        .await;
    assert_eq!(self_target.status(), StatusCode::BAD_REQUEST);

    let complete = app
        .post_json_with_session(&complete_path, serde_json::json!({}))
        .await;
    assert_eq!(complete.status(), StatusCode::OK);

    use entity::tasks;
    let task2_row = tasks::Entity::find_by_id(task2)
        .one(&app.state.db)
        .await
        .expect("load task2")
        .expect("task2 exists");
    assert!(task2_row.sprint_id.is_none());

    // permission: non-member cannot create sprint
    let outsider = app.insert_user_default().await;
    app.login_session_no_content(&outsider.email, &outsider.password)
        .await;
    let forbidden = app
        .post_json_with_session(
            &sprints_base(&tp),
            serde_json::json!({
                "name": "Sprint C",
                "start_date": "2026-06-01",
                "end_date": "2026-06-14",
            }),
        )
        .await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    app.login_session_no_content(&user.email, &user.password)
        .await;

    // concurrent start_sprint: exactly one succeeds, the other returns 409
    let sprint_c = create_sprint(&app, &tp, "Sprint C").await;
    let sprint_d = create_sprint(&app, &tp, "Sprint D").await;
    let base = app.base_url();
    let client = app.client().clone();
    let body = serde_json::json!({});
    let path_c = format!("{base}{}/{}/start", sprints_base(&tp), sprint_c);
    let path_d = format!("{base}{}/{}/start", sprints_base(&tp), sprint_d);
    let (r1, r2) = tokio::join!(
        client.post(&path_c).json(&body).send(),
        client.post(&path_d).json(&body).send(),
    );
    let s1 = r1.expect("start sprint c").status();
    let s2 = r2.expect("start sprint d").status();
    let ok_count = [s1, s2].iter().filter(|s| **s == StatusCode::OK).count();
    let conflict_count = [s1, s2]
        .iter()
        .filter(|s| **s == StatusCode::CONFLICT)
        .count();
    assert_eq!(ok_count, 1, "only one concurrent start may succeed");
    assert_eq!(conflict_count, 1, "other concurrent start must return 409");

    // list filter by status
    let list = app
        .get_with_session(&format!("{}?status=completed", sprints_base(&tp)))
        .await;
    assert_eq!(list.status(), StatusCode::OK);
    let list_body: Vec<serde_json::Value> = list.json().await.expect("list json");
    assert!(
        list_body
            .iter()
            .any(|s| s["id"].as_str() == Some(sprint_a.to_string().as_str()))
    );
}

/// 開始はプロジェクト行のロックで直列になる。有効スプリントの一意性は DB の制約ではなく
/// このロックが守るので、待ちを pg_blocking_pids で観測して確かめる。
#[tokio::test]
async fn start_sprint_waits_on_project_row() {
    use sea_orm::{DatabaseBackend, TransactionTrait};
    use std::time::Duration;

    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let sprint_c = create_sprint(&app, &tp, "Sprint C").await;
    let sprint_d = create_sprint(&app, &tp, "Sprint D").await;

    let db = &app.state.db;
    let holder = db.begin().await.expect("begin holder");
    let holder_pid: i32 = holder
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await
        .expect("holder pid")
        .expect("holder pid row")
        .try_get("", "pid")
        .expect("pid");
    holder
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM projects WHERE id = $1 FOR UPDATE",
            [tp.project_id.into()],
        ))
        .await
        .expect("lock project row");

    let base = app.base_url();
    let client = app.client().clone();
    let body = serde_json::json!({});
    let path_c = format!("{base}{}/{}/start", sprints_base(&tp), sprint_c);
    let path_d = format!("{base}{}/{}/start", sprints_base(&tp), sprint_d);
    // 2 つ目の開始は、1 つ目が取った行の待ち（タプルロック）に並ぶので、holder を直接の
    // 相手としないことがある。そのため「projects を読んで待っている接続」を数える
    let observe = async move {
        let waited = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let row = db
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "SELECT count(*) AS n FROM pg_stat_activity \
                         WHERE datname = current_database() AND pid <> $1 \
                         AND cardinality(pg_blocking_pids(pid)) > 0 \
                         AND query LIKE '%projects%'",
                        [holder_pid.into()],
                    ))
                    .await
                    .expect("count waiters")
                    .expect("count row");
                if row.try_get::<i64>("", "n").expect("n") >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        holder.rollback().await.expect("release project row");
        waited
    };
    let (r1, r2, waited) = tokio::join!(
        client.post(&path_c).json(&body).send(),
        client.post(&path_d).json(&body).send(),
        observe,
    );
    waited.expect("both starts must wait on the project row");
    let s1 = r1.expect("start sprint c").status();
    let s2 = r2.expect("start sprint d").status();
    let mut statuses = [s1, s2];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);

    let active: i64 = db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT count(*) AS n FROM sprints WHERE project_id = $1 AND status = 'active'",
            [tp.project_id.into()],
        ))
        .await
        .expect("count active")
        .expect("count row")
        .try_get("", "n")
        .expect("n");
    assert_eq!(active, 1, "exactly one sprint may be active");

    // 対照: 勝った方を完了すれば、負けた方は開始できる（ロックは残らない）
    let (winner, loser) = if s1 == StatusCode::OK {
        (sprint_c, sprint_d)
    } else {
        (sprint_d, sprint_c)
    };
    let complete = app
        .post_json_with_session(
            &format!("{}/{}/complete", sprints_base(&tp), winner),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(complete.status(), StatusCode::OK);
    let restart = app
        .post_json_with_session(
            &format!("{}/{}/start", sprints_base(&tp), loser),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(restart.status(), StatusCode::OK);
}

// ---- スプリントのロックの順（TASK-781） ----

use crate::task_update_concurrency_integration::{change_category, wait_blocked};
use sea_orm::{DatabaseBackend, DatabaseTransaction, TransactionTrait};

/// `sql`（`$1` に `id`）でロックを取ったトランザクションと、その接続の pid
pub(crate) async fn hold(app: &TestApp, sql: &str, id: Uuid) -> (DatabaseTransaction, i32) {
    let txn = app.state.db.begin().await.expect("begin holder");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        sql,
        [id.into()],
    ))
    .await
    .expect("take lock");
    let pid: i32 = txn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await
        .expect("pid")
        .expect("pid row")
        .try_get("", "pid")
        .expect("pid");
    (txn, pid)
}

/// 別の接続から、タスク行を待たずに取れるか
pub(crate) async fn task_row_is_free(app: &TestApp, id: Uuid) -> bool {
    task_row_lockable(app, id, "FOR UPDATE").await
}

/// 別の接続から、タスク行を `strength`（`FOR KEY SHARE` など）で待たずに取れるか
pub(crate) async fn task_row_lockable(app: &TestApp, id: Uuid, strength: &str) -> bool {
    let txn = app.state.db.begin().await.expect("begin probe");
    let free = txn
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            format!("SELECT id FROM tasks WHERE id = $1 {strength} NOWAIT"),
            [id.into()],
        ))
        .await
        .is_ok();
    txn.rollback().await.expect("rollback probe");
    free
}

async fn sprint_of(app: &TestApp, id: Uuid) -> Option<Uuid> {
    entity::tasks::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("load task")
        .expect("task exists")
        .sprint_id
}

/// 2 件のタスクを作り、大きい ID → 小さい ID の順に 1 件ずつ `sprint` へ割り当てて (小さい ID, 大きい ID) を
/// 返す。`sprint_id` を書き直した行は物理順（走査順）でも `sprint_id` の索引でも後ろに並ぶので、小さい ID が
/// 大きい ID の後ろへ回る（索引の無い列だけの書き直しは HOT になり、索引の順が変わらない）
async fn two_tasks_in(
    app: &TestApp,
    tp: &TestTenantProject,
    status: Uuid,
    sprint: Uuid,
) -> (Uuid, Uuid) {
    let a = create_task(app, tp, status, "A").await;
    let b = create_task(app, tp, status, "B").await;
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    for id in [high, low] {
        let assign = app
            .post_json_with_session(
                &format!("{}/{}/tasks", sprints_base(tp), sprint),
                serde_json::json!({ "task_ids": [id] }),
            )
            .await;
        assert_eq!(assign.status(), StatusCode::OK);
    }
    (low, high)
}

/// 完了と削除は、スプリントのタスク行を ID 順に先に取る。大きい ID の行を持って待たせる間、小さい ID の行は
/// もう取られている（修正前は物理順に 1 件ずつ書くので、大きい ID で待つ間に小さい ID は空いていた）
#[tokio::test]
async fn sprint_complete_and_delete_lock_tasks_in_id_order() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let todo = create_status(&app, &tp, "Todo", false).await;

    // 完了: 未完了の 2 件がバックログへ移る
    let active = create_sprint(&app, &tp, "Active").await;
    let start = app
        .post_json_with_session(
            &format!("{}/{}/start", sprints_base(&tp), active),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(start.status(), StatusCode::OK);
    let (low, high) = two_tasks_in(&app, &tp, todo, active).await;
    let (holder, pid) = hold(&app, "SELECT id FROM tasks WHERE id = $1 FOR UPDATE", high).await;
    let client = app.session_client();
    let url = format!(
        "{}{}/{}/complete",
        app.base_url(),
        sprints_base(&tp),
        active
    );
    let complete = tokio::spawn(async move {
        client
            .post(url)
            .json(&serde_json::json!({}))
            .send()
            .await
            .expect("complete")
            .status()
    });
    wait_blocked(&app, pid, 1).await;
    assert!(
        !task_row_is_free(&app, low).await,
        "完了は大きい ID の行を待つ前に小さい ID の行を取っている"
    );
    holder.commit().await.expect("release");
    assert_eq!(complete.await.expect("join"), StatusCode::OK);
    assert_eq!(sprint_of(&app, low).await, None);
    assert_eq!(sprint_of(&app, high).await, None);

    // 削除: 削除済みのタスク（小さい ID）も外部キーが書くので、先に取る
    let planning = create_sprint(&app, &tp, "Planning").await;
    let (low, high) = two_tasks_in(&app, &tp, todo, planning).await;
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE tasks SET deleted_at = now() WHERE id = $1",
            [low.into()],
        ))
        .await
        .expect("soft-delete the lower id");
    let (holder, pid) = hold(&app, "SELECT id FROM tasks WHERE id = $1 FOR UPDATE", high).await;
    let client = app.session_client();
    let url = format!("{}{}/{}", app.base_url(), sprints_base(&tp), planning);
    let delete =
        tokio::spawn(async move { client.delete(url).send().await.expect("delete").status() });
    wait_blocked(&app, pid, 1).await;
    assert!(
        !task_row_is_free(&app, low).await,
        "削除は大きい ID の行を待つ前に、削除済みの小さい ID の行を取っている"
    );
    holder.commit().await.expect("release");
    assert_eq!(delete.await.expect("join"), StatusCode::NO_CONTENT);
    assert_eq!(sprint_of(&app, low).await, None);
    assert_eq!(sprint_of(&app, high).await, None);
}

/// 割り当てはタスク行をロックしてから削除済みかを見る。待つ間に削除されたタスクがあれば 404 で、
/// ほかのタスクも割り当てない（修正前は削除済みの行に書いて 200 を返した）
#[tokio::test]
async fn assign_rejects_a_task_deleted_while_it_waited() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let sprint = create_sprint(&app, &tp, "Sprint").await;
    let kept = create_task(&app, &tp, todo, "kept").await;
    let deleted = create_task(&app, &tp, todo, "deleted").await;

    let (holder, pid) = hold(
        &app,
        "SELECT id FROM tasks WHERE id = $1 FOR UPDATE",
        deleted,
    )
    .await;
    let client = app.session_client();
    let url = format!("{}{}/{}/tasks", app.base_url(), sprints_base(&tp), sprint);
    let assign = tokio::spawn(async move {
        client
            .post(url)
            .json(&serde_json::json!({ "task_ids": [kept, deleted] }))
            .send()
            .await
            .expect("assign")
            .status()
    });
    wait_blocked(&app, pid, 1).await;
    holder
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE tasks SET deleted_at = now() WHERE id = $1",
            [deleted.into()],
        ))
        .await
        .expect("delete task");
    holder.commit().await.expect("release");
    assert_eq!(assign.await.expect("join"), StatusCode::NOT_FOUND);
    assert_eq!(sprint_of(&app, kept).await, None);
    assert_eq!(sprint_of(&app, deleted).await, None);
}

/// 完了は、タスク行を取った後の区分で未完了を決める。スプリント行を持って待たせる間に、タスクの居る
/// 完了ステータスを未完了に変えると、そのタスクも移る（修正前は待つ前に読んだ区分で残していた）
#[tokio::test]
async fn sprint_complete_judges_incomplete_after_locking_tasks() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let done = create_status(&app, &tp, "Done", true).await;
    // 完了ステータスを 0 個にはできないので、区分を変える方とは別に残す
    create_status(&app, &tp, "Shipped", true).await;
    let sprint = create_sprint(&app, &tp, "Sprint").await;
    let start = app
        .post_json_with_session(
            &format!("{}/{}/start", sprints_base(&tp), sprint),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(start.status(), StatusCode::OK);
    let task = create_task(&app, &tp, done, "was done").await;
    let assign = app
        .post_json_with_session(
            &format!("{}/{}/tasks", sprints_base(&tp), sprint),
            serde_json::json!({ "task_ids": [task] }),
        )
        .await;
    assert_eq!(assign.status(), StatusCode::OK);

    let (holder, pid) = hold(
        &app,
        "SELECT id FROM sprints WHERE id = $1 FOR UPDATE",
        sprint,
    )
    .await;
    let client = app.session_client();
    let url = format!(
        "{}{}/{}/complete",
        app.base_url(),
        sprints_base(&tp),
        sprint
    );
    let complete = tokio::spawn(async move {
        client
            .post(url)
            .json(&serde_json::json!({}))
            .send()
            .await
            .expect("complete")
            .status()
    });
    wait_blocked(&app, pid, 1).await;
    change_category(&app, tp.project_id, done, "todo")
        .await
        .expect("change category");
    holder.commit().await.expect("release");
    assert_eq!(complete.await.expect("join"), StatusCode::OK);
    assert_eq!(sprint_of(&app, task).await, None);
}

/// 対照: ロックの順を変えても、完了・割り当て・削除の結果は変わらない
#[tokio::test]
async fn sprint_operations_keep_their_results() {
    let mut app = TestApp::new().await;
    let (user, tp) = setup_project(&mut app).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let done = create_status(&app, &tp, "Done", true).await;
    let base = sprints_base(&tp);

    // 完了で未完了だけが行き先のスプリントへ移り、完了済みは残る
    let first = create_sprint(&app, &tp, "First").await;
    let next = create_sprint(&app, &tp, "Next").await;
    let r = app
        .post_json_with_session(&format!("{base}/{first}/start"), serde_json::json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let open = create_task(&app, &tp, todo, "open").await;
    let closed = create_task(&app, &tp, done, "closed").await;
    let r = app
        .post_json_with_session(
            &format!("{base}/{first}/tasks"),
            serde_json::json!({ "task_ids": [open, closed] }),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = app
        .post_json_with_session(
            &format!("{base}/{first}/complete"),
            serde_json::json!({ "move_incomplete_to_sprint_id": next }),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(sprint_of(&app, open).await, Some(next));
    assert_eq!(sprint_of(&app, closed).await, Some(first));

    // 別のプロジェクトのタスクを含む割り当ては 404 で、全件そのまま
    let other = app.insert_tenant_project(user.id).await;
    let other_status = create_status(&app, &other, "Todo", false).await;
    let foreign = create_task(&app, &other, other_status, "foreign").await;
    let fresh = create_task(&app, &tp, todo, "fresh").await;
    let r = app
        .post_json_with_session(
            &format!("{base}/{next}/tasks"),
            serde_json::json!({ "task_ids": [fresh, foreign] }),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert_eq!(sprint_of(&app, fresh).await, None);
    assert_eq!(sprint_of(&app, foreign).await, None);

    // planning の削除は 204 でタスクの sprint_id が NULL。active の削除は 409
    let r = app.delete_with_session(&format!("{base}/{next}")).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert_eq!(sprint_of(&app, open).await, None);
    let active = create_sprint(&app, &tp, "Active").await;
    let r = app
        .post_json_with_session(&format!("{base}/{active}/start"), serde_json::json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = app.delete_with_session(&format!("{base}/{active}")).await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
}

/// ゴールは 10,000 文字まで（バイト数ではなく文字数）。修正前は上限が無く、超えても通る。
#[tokio::test]
async fn sprint_goal_is_limited() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let base = sprints_base(&tp);
    let id = create_sprint(&app, &tp, "s0").await;

    for (length, create, update) in [
        (10_001, StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST),
        (10_000, StatusCode::CREATED, StatusCode::OK),
    ] {
        let goal = "あ".repeat(length);
        let created = app
            .post_json_with_session(
                &base,
                serde_json::json!({
                    "name": "s1",
                    "goal": goal,
                    "start_date": "2026-06-01",
                    "end_date": "2026-06-14",
                }),
            )
            .await;
        assert_eq!(created.status(), create, "作成 {length}");
        let updated = app
            .put_json_with_session(&format!("{base}/{id}"), serde_json::json!({ "goal": goal }))
            .await;
        assert_eq!(updated.status(), update, "更新 {length}");
    }
}

/// 1 回の割り当ては 100 件まで。101 件は 400 で、どのタスクも割り当てない
#[tokio::test]
async fn assign_accepts_at_most_100_tasks() {
    let mut app = TestApp::new().await;
    let (_, tp) = setup_project(&mut app).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let sprint = create_sprint(&app, &tp, "Limit").await;
    let path = format!("{}/{sprint}/tasks", sprints_base(&tp));
    let mut ids = Vec::new();
    for i in 0..101 {
        ids.push(create_task(&app, &tp, todo, &format!("task {i}")).await);
    }

    let rejected = app
        .post_json_with_session(&path, serde_json::json!({ "task_ids": ids }))
        .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let rejected: serde_json::Value = rejected.json().await.expect("error json");
    assert_eq!(rejected["message"], "task_ids: 1〜100 件で指定してください");
    assert_eq!(sprint_of(&app, ids[0]).await, None);
    assert_eq!(sprint_of(&app, ids[100]).await, None);

    let assigned = app
        .post_json_with_session(&path, serde_json::json!({ "task_ids": ids[..100] }))
        .await;
    assert_eq!(assigned.status(), StatusCode::OK);
    let assigned: serde_json::Value = assigned.json().await.expect("tasks json");
    assert_eq!(assigned.as_array().expect("tasks").len(), 100);
}

/// 期間は 92 日まで。上限より長い既存のスプリントは、バーンダウンを直近の 93 点だけ返す
#[tokio::test]
async fn sprint_period_is_capped() {
    let mut app = TestApp::new().await;
    let (user, tp) = setup_project(&mut app).await;
    let base = sprints_base(&tp);
    let date = |s: &str| s.parse::<NaiveDate>().expect("date");

    for (start, end, expected) in [
        ("0001-01-01", "2026-06-14", StatusCode::BAD_REQUEST),
        ("2026-06-01", "2026-09-01", StatusCode::CREATED),
        ("2026-06-01", "2026-09-02", StatusCode::BAD_REQUEST),
    ] {
        let r = app
            .post_json_with_session(
                &base,
                serde_json::json!({ "name": "period", "start_date": start, "end_date": end }),
            )
            .await;
        assert_eq!(r.status(), expected, "create {start}..{end}");
    }

    // 更新は、保存済みの日付（2026-06-01 開始）と合わせた期間で見る
    let sprint = create_sprint(&app, &tp, "Sprint").await;
    // 上限を入れる前に作られた長いスプリント
    let insert = async |start: NaiveDate, end: NaiveDate| {
        sprints::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(tp.project_id),
            name: Set("Long".into()),
            goal: Set(None),
            start_date: Set(start),
            end_date: Set(end),
            status: Set(sprints::SprintStatus::Planning),
            created_by: Set(user.id),
            created_at: Set(Utc::now().into()),
            updated_at: Set(Utc::now().into()),
        }
        .insert(&app.state.db)
        .await
        .expect("insert long sprint")
        .id
    };
    let long = insert(date("0001-01-01"), date("2999-12-31")).await;
    for (id, body, expected) in [
        (
            sprint,
            serde_json::json!({ "end_date": "2026-09-02" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            sprint,
            serde_json::json!({ "end_date": "2026-09-01" }),
            StatusCode::OK,
        ),
        (
            sprint,
            serde_json::json!({ "start_date": "0001-01-01" }),
            StatusCode::BAD_REQUEST,
        ),
        // 日付を送らない更新は、長いスプリントでも通る
        (
            long,
            serde_json::json!({ "name": "renamed" }),
            StatusCode::OK,
        ),
        (
            long,
            serde_json::json!({ "end_date": "2999-12-30" }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let r = app
            .client()
            .put(format!("{}{base}/{id}", app.base_url()))
            .json(&body)
            .send()
            .await
            .expect("put sprint");
        assert_eq!(r.status(), expected, "update {body}");
    }

    let burndown = async |id: Uuid| {
        let r = app.get_with_session(&format!("{base}/{id}")).await;
        assert_eq!(r.status(), StatusCode::OK);
        let body: serde_json::Value = r.json().await.expect("detail json");
        body["burndown"].as_array().expect("burndown").clone()
    };

    let before = Utc::now().date_naive();
    let points = burndown(long).await;
    let after = Utc::now().date_naive();
    assert_eq!(points.len(), 93);
    let last = date(points[92]["date"].as_str().expect("last date"));
    // 日付を跨いでも落ちないよう、応答の前後どちらかの今日と比べる
    assert!(last == before || last == after, "last point is {last}");
    let first = date(points[0]["date"].as_str().expect("first date"));
    assert_eq!(first, last - Duration::days(92));

    // 理想線は、切った先頭ではなく元の開始日から引く（直近の先頭を起点にすると最後が 1 になる）
    let ideal = insert(before - Duration::days(240), before + Duration::days(160)).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let task = create_task(&app, &tp, todo, "old").await;
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            app.state.db.get_database_backend(),
            "UPDATE tasks SET sprint_id = $1, created_at = now() - interval '300 days' WHERE id = $2",
            [ideal.into(), task.into()],
        ))
        .await
        .expect("put old task into sprint");
    let points = burndown(ideal).await;
    assert_eq!(points.len(), 93);
    assert_eq!(points[0]["ideal_remaining"].as_i64(), Some(1));
    assert_eq!(points[92]["ideal_remaining"].as_i64(), Some(0));

    // 終わった長いスプリントは、今日ではなく終了日までの 93 日を返す
    let ended_on = before - Duration::days(10);
    let ended = insert(before - Duration::days(400), ended_on).await;
    let points = burndown(ended).await;
    assert_eq!(points.len(), 93);
    assert_eq!(
        date(points[92]["date"].as_str().expect("last date")),
        ended_on
    );
    assert_eq!(
        date(points[0]["date"].as_str().expect("first date")),
        ended_on - Duration::days(92)
    );
}
