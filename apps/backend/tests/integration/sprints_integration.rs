use crate::common::{TestApp, TestTenantProject, TestUser, create_status};
use axum::http::StatusCode;
use sea_orm::{ConnectionTrait, EntityTrait, Statement};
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
