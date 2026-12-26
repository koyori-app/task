use crate::common::{
    TestApp, TestTenantProject, TestUser, progress_of, set_auto_progress, set_progress,
};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    routing::put,
};
use sea_orm::{ConnectOptions, ConnectionTrait, DatabaseBackend, Statement, TransactionTrait};
use serde_json::{Value, json};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

/// 重ねた要求が終わるのを待つ上限。止まったままの要求を見つけるためだけに置く。
///
/// デッドロックの検出には使わない。ロックの順が食い違えば、Postgres が `deadlock_timeout`
/// （既定 1 秒）で片方を誤りで返し、応答の状態の確かめで落ちる。この上限を伸ばしても、
/// デッドロックは通らない。
///
/// CI の runner の負荷のもとでは、ロックを放してから要求が終わるまでに 10〜18 秒かかった
/// （手元では 1 秒前後）。負荷のもとの最も遅い値より十分に長くする。
pub(crate) const FINISH_TIMEOUT: Duration = Duration::from_secs(60);

/// 要求がロックを待つ状態になるまでの上限。負荷のもとで要求が届くのが遅れても落とさない。
pub(crate) const BLOCKED_TIMEOUT: Duration = Duration::from_secs(30);

async fn request(
    router: &Router,
    token: &str,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn assignee_writes_reuse_the_transaction_connection() {
    let (app, tp, owner, task_id, path) = setup().await;
    let member = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let r = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", tp.tenant_id),
            json!({"user_id": member.id, "role": "Member"}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let r = app.post_json_with_session("/v1/personal_tokens", json!({"name": "single-connection", "tenant_ids": [tp.tenant_id], "scopes": ["read:task", "write:task"]})).await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let token: Value = r.json().await.unwrap();
    let token = token["token"].as_str().unwrap();
    let mut options = ConnectOptions::new(std::env::var("DATABASE_URL").unwrap());
    options
        .max_connections(1)
        .min_connections(1)
        .acquire_timeout(Duration::from_millis(300));
    let mut state = app.state.clone();
    state.db = sea_orm::Database::connect(options).await.unwrap().into();
    let router = Router::new()
        .route(
            "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}",
            put(backend::handlers::tasks::update_task),
        )
        .route(
            "/v1/tenants/{tenant_id}/projects/{project_id}/tasks",
            axum::routing::post(backend::handlers::tasks::create_task),
        )
        .route(
            "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/bulk",
            axum::routing::post(backend::handlers::task_extensions::bulk_update_tasks),
        )
        .with_state(state);
    let task_path = format!("{path}/tasks/{task_id}");
    // Exercise both the owner fast path and all membership checks with only one connection.
    for user_id in [owner.id, member.id] {
        let (status, task) = request(
            &router,
            token,
            "PUT",
            &task_path,
            json!({"title": "updated", "assignees": [{"user_id": user_id, "role": "assignee"}]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(task["title"], "updated");
        assert_eq!(task["assignees"].as_array().unwrap().len(), 1);
        assert_eq!(task["assignees"][0]["user"]["id"], user_id.to_string());
    }
    let (status, _) = request(
        &router,
        token,
        "PUT",
        &task_path,
        json!({"title": "rejected", "assignees": [{"user_id": outsider.id, "role": "assignee"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let task: Value = app.get_with_session(&task_path).await.json().await.unwrap();
    assert_eq!(task["title"], "updated");
    assert_eq!(task["assignees"][0]["user"]["id"], member.id.to_string());
    let (status, cleared) =
        request(&router, token, "PUT", &task_path, json!({"assignees": []})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["assignees"], json!([]));
    let (status, created) = request(&router, token, "POST", &format!("{path}/tasks"), json!({"title": "created", "status_id": task["status_id"], "assignees": [{"user_id": member.id, "role": "assignee"}]})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["assignees"][0]["user"]["id"], member.id.to_string());
    let (status, bulk) = request(
        &router,
        token,
        "POST",
        &format!("{path}/tasks/bulk"),
        json!({"task_ids": [task_id], "update": {"assignee_id": member.id}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bulk["updated"], 1);
    assert_eq!(bulk["failed"], json!([]));
    let task: Value = app.get_with_session(&task_path).await.json().await.unwrap();
    assert_eq!(task["assignees"][0]["user"]["id"], member.id.to_string());
}

async fn setup() -> (TestApp, TestTenantProject, TestUser, Uuid, String) {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);
    let r = app
        .post_json_with_session(
            &format!("{path}/statuses"),
            json!({"name":"Todo","color":"#336699","position":0,"is_default":true}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let status: Value = r.json().await.unwrap();
    let r = app
        .post_json_with_session(
            &format!("{path}/tasks"),
            json!({"title":"original","status_id":status["id"]}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let task: Value = r.json().await.unwrap();
    (
        app,
        tp,
        user,
        task["id"].as_str().unwrap().parse().unwrap(),
        path,
    )
}
pub(crate) async fn wait_blocked(app: &TestApp, pid: i32, n: i64) {
    tokio::time::timeout(BLOCKED_TIMEOUT, async {
        loop {
            let row = app
                .state
                .db
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "WITH RECURSIVE blocked(pid) AS (
                    SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))
                    UNION
                    SELECT a.pid FROM pg_stat_activity a
                    JOIN blocked b ON b.pid = ANY(pg_blocking_pids(a.pid))
                ) SELECT count(*)::bigint AS n FROM blocked",
                    [pid.into()],
                ))
                .await
                .unwrap()
                .unwrap();
            if row.try_get::<i64>("", "n").unwrap() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("requests blocked on task row");
}

#[tokio::test]
async fn task_update_and_sprint_operations_use_the_same_lock_order() {
    for complete in [false, true] {
        let (app, _tp, _user, task_id, path) = setup().await;
        let r=app.post_json_with_session(&format!("{path}/sprints"),json!({"name":"planning","goal":"test","start_date":"2026-09-01","end_date":"2026-09-14"})).await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let sprint: Value = r.json().await.unwrap();
        let sprint_id = sprint["id"].as_str().unwrap().to_string();
        if complete {
            let r = app
                .post_json_with_session(&format!("{path}/sprints/{sprint_id}/start"), json!({}))
                .await;
            assert_eq!(r.status(), StatusCode::OK);
            let r = app
                .put_json_with_session(
                    &format!("{path}/tasks/{task_id}"),
                    json!({"sprint_id": sprint_id}),
                )
                .await;
            assert_eq!(r.status(), StatusCode::OK);
        }
        // Block the task so both requests overlap deterministically, including indirect waiters.
        let blocker = app.state.db.begin().await.unwrap();
        blocker
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT id FROM tasks WHERE id=$1 FOR UPDATE",
                [task_id.into()],
            ))
            .await
            .unwrap();
        let pid: i32 = blocker
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT pg_backend_pid() AS pid",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "pid")
            .unwrap();
        let client = app.session_client();
        let url = format!("{}{path}/tasks/{task_id}", app.base_url());
        let sid = sprint_id.clone();
        let first = tokio::spawn(async move {
            client
                .put(url)
                .json(&json!({"sprint_id":sid}))
                .send()
                .await
                .unwrap()
        });
        wait_blocked(&app, pid, 1).await;
        let client = app.session_client();
        let action = if complete { "complete" } else { "tasks" };
        let url = format!("{}{path}/sprints/{sprint_id}/{action}", app.base_url());
        let body = if complete {
            json!({})
        } else {
            json!({"task_ids": [task_id]})
        };
        let second =
            tokio::spawn(async move { client.post(url).json(&body).send().await.unwrap() });
        wait_blocked(&app, pid, 2).await;
        blocker.commit().await.unwrap();
        let (a, b) = tokio::time::timeout(FINISH_TIMEOUT, async {
            (first.await.unwrap(), second.await.unwrap())
        })
        .await
        .unwrap();
        assert_eq!(a.status(), StatusCode::OK);
        assert_eq!(b.status(), StatusCode::OK);
        let task: Value = app
            .get_with_session(&format!("{path}/tasks/{task_id}"))
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(
            task["sprint_id"],
            if complete {
                Value::Null
            } else {
                json!(sprint_id)
            }
        );
        if complete {
            let r = app
                .put_json_with_session(
                    &format!("{path}/tasks/{task_id}"),
                    json!({"title": "rejected", "sprint_id": sprint_id}),
                )
                .await;
            assert_eq!(r.status(), StatusCode::CONFLICT);
            let task: Value = app
                .get_with_session(&format!("{path}/tasks/{task_id}"))
                .await
                .json()
                .await
                .unwrap();
            assert_eq!(task["title"], "original");
            // Clear takes precedence even when the supplied sprint is completed or missing.
            for sid in [sprint_id, Uuid::new_v4().to_string()] {
                let r = app
                    .put_json_with_session(
                        &format!("{path}/tasks/{task_id}"),
                        json!({"clear_sprint_id": true, "sprint_id": sid}),
                    )
                    .await;
                assert_eq!(r.status(), StatusCode::OK);
            }
        }
    }
}

// ---- 移す先のステータスと完了の時刻（TASK-780） ----

/// `held` のタスク行を試験のトランザクションで持ったまま `first` を始めて待たせ、`second` を重ねて
/// 待たせてから放す。どちらも [`FINISH_TIMEOUT`] で終わらなければ落とす（デッドロックの検出は Postgres が 1 秒で返す）
pub(crate) async fn overlap<A: std::future::Future, B: std::future::Future>(
    app: &TestApp,
    held: Uuid,
    first: impl FnOnce() -> A,
    second: impl FnOnce() -> B,
) -> (A::Output, B::Output) {
    let blocker = app.state.db.begin().await.unwrap();
    blocker
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM tasks WHERE id = $1 FOR UPDATE",
            [held.into()],
        ))
        .await
        .unwrap();
    let pid: i32 = blocker
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "pid")
        .unwrap();
    let (a, b, ()) = tokio::time::timeout(FINISH_TIMEOUT, async {
        tokio::join!(
            first(),
            async {
                wait_blocked(app, pid, 1).await;
                second().await
            },
            async {
                wait_blocked(app, pid, 2).await;
                blocker.commit().await.unwrap();
            }
        )
    })
    .await
    .expect("both operations finish");
    (a, b)
}

/// プロジェクトの生存タスクのうち、`completed_at` の有無が居るステータスの区分と食い違う件数
pub(crate) async fn mismatched_completion(app: &TestApp, project_id: Uuid) -> i64 {
    app.state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT count(*)::bigint AS n FROM tasks t
             JOIN project_statuses s ON s.id = t.status_id
             WHERE t.project_id = $1 AND t.deleted_at IS NULL
               AND (t.completed_at IS NOT NULL) <> (s.category = 'done')",
            [project_id.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "n")
        .unwrap()
}
//
// 重ね方は共通: 移す先のステータスに居る別のタスクの行を試験のトランザクションで持つ。
// 分類の変更を送ると、そこに居るタスク行を取るところで止まる（ステータス行は持ったまま）。
// 続けて移す操作を送り、待ったのを確かめてから放す。

/// 完了・未完了の 2 つずつのステータスを持つプロジェクト。`todo` が既定、`done` が既定の完了
struct MoveFx {
    app: TestApp,
    user: TestUser,
    project_id: Uuid,
    path: String,
    todo: Uuid,
    todo_b: Uuid,
    done: Uuid,
    done_b: Uuid,
}

impl MoveFx {
    async fn new() -> Self {
        let mut app = TestApp::new().await;
        let user = app.insert_user_default().await;
        app.login_session_no_content(&user.email, &user.password)
            .await;
        let tp = app.insert_tenant_project(user.id).await;
        let path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);
        let mut ids = Vec::new();
        for (i, (name, category, is_default, is_default_done)) in [
            ("Todo", "todo", true, false),
            ("Todo B", "todo", false, false),
            ("Done", "done", false, true),
            ("Done B", "done", false, false),
        ]
        .into_iter()
        .enumerate()
        {
            let r = app
                .post_json_with_session(
                    &format!("{path}/statuses"),
                    json!({"name": name, "color": "#336699", "position": i, "category": category,
                           "is_default": is_default, "is_default_done": is_default_done}),
                )
                .await;
            assert_eq!(r.status(), StatusCode::CREATED);
            let body: Value = r.json().await.unwrap();
            ids.push(body["id"].as_str().unwrap().parse().unwrap());
        }
        Self {
            app,
            user,
            project_id: tp.project_id,
            path,
            todo: ids[0],
            todo_b: ids[1],
            done: ids[2],
            done_b: ids[3],
        }
    }

    async fn task_with(&self, body: Value) -> Uuid {
        let r = self
            .app
            .post_json_with_session(&format!("{}/tasks", self.path), body)
            .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let task: Value = r.json().await.unwrap();
        task["id"].as_str().unwrap().parse().unwrap()
    }

    async fn task(&self, status: Uuid) -> Uuid {
        self.task_with(json!({"title": "task", "status_id": status}))
            .await
    }

    fn send(&self, method: &str, path: String, body: Value) -> tokio::task::JoinHandle<StatusCode> {
        let client = self.app.session_client();
        let url = format!("{}{}{path}", self.app.base_url(), self.path);
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        tokio::spawn(async move {
            client
                .request(method, url)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status()
        })
    }

    /// ステータスの分類の変更を送る
    fn change_category(&self, status: Uuid, category: &str) -> tokio::task::JoinHandle<StatusCode> {
        self.send(
            "PUT",
            format!("/statuses/{status}"),
            json!({"category": category}),
        )
    }

    async fn overlap(
        &self,
        held: Uuid,
        first: impl FnOnce() -> tokio::task::JoinHandle<StatusCode>,
        second: impl FnOnce() -> tokio::task::JoinHandle<StatusCode>,
    ) -> (StatusCode, StatusCode) {
        let (a, b) = overlap(&self.app, held, first, second).await;
        (a.unwrap(), b.unwrap())
    }

    async fn mismatched(&self) -> i64 {
        mismatched_completion(&self.app, self.project_id).await
    }

    /// タスクの (ステータス, completed_at が入っているか)
    async fn state(&self, task: Uuid) -> (Uuid, bool) {
        let row = self
            .app
            .state
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT status_id, completed_at IS NOT NULL AS completed FROM tasks WHERE id = $1",
                [task.into()],
            ))
            .await
            .unwrap()
            .unwrap();
        (
            row.try_get("", "status_id").unwrap(),
            row.try_get("", "completed").unwrap(),
        )
    }

    async fn completed_at(&self, task: Uuid) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        self.app
            .state
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT completed_at FROM tasks WHERE id = $1",
                [task.into()],
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "completed_at")
            .unwrap()
    }
}

#[tokio::test]
async fn moves_overlapping_a_done_to_open_category_change_leave_completed_at_empty() {
    // 単体更新・一括更新・作成・一括作成で、移す先を完了から未完了へ変える操作と重ねる
    for op in ["update", "bulk_update", "create", "bulk_create"] {
        let fx = MoveFx::new().await;
        let held = fx.task(fx.done).await;
        let task = fx.task(fx.todo).await;
        let done = fx.done;
        let (changed, moved) = fx
            .overlap(
                held,
                || fx.change_category(done, "todo"),
                || match op {
                    "update" => {
                        fx.send("PUT", format!("/tasks/{task}"), json!({"status_id": done}))
                    }
                    "bulk_update" => fx.send(
                        "POST",
                        "/tasks/bulk".into(),
                        json!({"task_ids": [task], "update": {"status_id": done}}),
                    ),
                    "create" => fx.send(
                        "POST",
                        "/tasks".into(),
                        json!({"title": "new", "status_id": done}),
                    ),
                    _ => fx.send(
                        "POST",
                        "/tasks/bulk-create".into(),
                        json!({"tasks": [{"title": "a", "status_id": done},
                                         {"title": "b", "status_id": done}]}),
                    ),
                },
            )
            .await;
        assert_eq!(changed, StatusCode::OK, "{op}");
        assert!(moved.is_success(), "{op}: {moved}");
        assert_eq!(fx.mismatched().await, 0, "{op}");
    }
}

#[tokio::test]
async fn update_overlapping_an_open_to_done_category_change_sets_completed_at() {
    let fx = MoveFx::new().await;
    let held = fx.task(fx.todo_b).await;
    let task = fx.task(fx.todo).await;
    let target = fx.todo_b;
    let (changed, moved) = fx
        .overlap(
            held,
            || fx.change_category(target, "done"),
            || {
                fx.send(
                    "PUT",
                    format!("/tasks/{task}"),
                    json!({"status_id": target}),
                )
            },
        )
        .await;
    assert_eq!((changed, moved), (StatusCode::OK, StatusCode::OK));
    assert_eq!(fx.state(task).await, (target, true));
    assert_eq!(fx.mismatched().await, 0);
}

#[tokio::test]
async fn last_assignee_completion_follows_the_reassigned_default_done_status() {
    let fx = MoveFx::new().await;
    let held = fx.task(fx.done).await;
    let task = fx
        .task_with(json!({
            "title": "task",
            "status_id": fx.todo,
            "assignees": [{"user_id": fx.user.id, "role": "assignee"}],
            "require_all_assignees_done": true,
        }))
        .await;
    let done = fx.done;
    let user = fx.user.id;
    let (changed, completed) = fx
        .overlap(
            held,
            || fx.change_category(done, "todo"),
            || {
                fx.send(
                    "POST",
                    format!("/tasks/{task}/assignees/{user}/complete"),
                    json!({}),
                )
            },
        )
        .await;
    assert_eq!((changed, completed), (StatusCode::OK, StatusCode::OK));
    // 既定の完了は次の完了ステータスへ付け替わり、タスクもそこへ移る
    assert_eq!(fx.state(task).await, (fx.done_b, true));
    assert_eq!(fx.mismatched().await, 0);
}

#[tokio::test]
async fn update_overlapping_the_deletion_of_its_target_is_not_found() {
    let fx = MoveFx::new().await;
    let held = fx.task(fx.todo_b).await;
    let task = fx.task(fx.todo).await;
    let (target, todo) = (fx.todo_b, fx.todo);
    let (deleted, moved) = fx
        .overlap(
            held,
            || {
                fx.send(
                    "DELETE",
                    format!("/statuses/{target}?migrate_to_status_id={todo}"),
                    json!({}),
                )
            },
            || {
                fx.send(
                    "PUT",
                    format!("/tasks/{task}"),
                    json!({"status_id": target, "title": "moved"}),
                )
            },
        )
        .await;
    assert_eq!(deleted, StatusCode::NO_CONTENT);
    assert_eq!(moved, StatusCode::NOT_FOUND);
    assert_eq!(fx.state(task).await, (fx.todo, false));
    let title: String = fx
        .app
        .state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT title FROM tasks WHERE id = $1",
            [task.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "title")
        .unwrap();
    assert_eq!(title, "task");
}

#[tokio::test]
async fn moves_out_of_or_within_a_status_do_not_deadlock_with_its_category_change() {
    // 移す元の分類の変更と、今と同じ status_id を送る保存。どちらの順でも両方成功する
    for (same_status, category_first) in
        [(false, true), (false, false), (true, true), (true, false)]
    {
        let fx = MoveFx::new().await;
        let task = fx.task(fx.done).await;
        let (done, todo) = (fx.done, fx.todo);
        let target = if same_status { done } else { todo };
        let change = || fx.change_category(done, "todo");
        let save = || {
            fx.send(
                "PUT",
                format!("/tasks/{task}"),
                json!({"status_id": target, "title": "saved"}),
            )
        };
        let (a, b) = if category_first {
            fx.overlap(task, change, save).await
        } else {
            fx.overlap(task, save, change).await
        };
        let case = format!("same_status={same_status} category_first={category_first}");
        assert_eq!((a, b), (StatusCode::OK, StatusCode::OK), "{case}");
        assert_eq!(fx.state(task).await, (target, false), "{case}");
        assert_eq!(fx.mismatched().await, 0, "{case}");
    }
}

#[tokio::test]
async fn moves_without_overlap_keep_completed_at_in_step_with_the_status() {
    let fx = MoveFx::new().await;
    let task = fx.task(fx.todo).await;
    let task_path = format!("{}/tasks/{task}", fx.path);
    let put = |status: Uuid| {
        fx.app
            .put_json_with_session(&task_path, json!({"status_id": status}))
    };
    assert_eq!(put(fx.done).await.status(), StatusCode::OK);
    let first = fx.completed_at(task).await;
    assert!(first.is_some());
    // 完了から完了へ移しても値は変わらない
    assert_eq!(put(fx.done_b).await.status(), StatusCode::OK);
    assert_eq!(fx.completed_at(task).await, first);
    assert_eq!(put(fx.todo).await.status(), StatusCode::OK);
    assert_eq!(fx.completed_at(task).await, None);

    // 別のプロジェクトのステータスは 404
    let other = MoveFx::new().await;
    assert_eq!(put(other.done).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(fx.state(task).await, (fx.todo, false));

    // 担当者が残る完了は 409
    let pending = fx
        .task_with(json!({
            "title": "pending",
            "status_id": fx.todo,
            "assignees": [{"user_id": fx.user.id, "role": "assignee"}],
            "require_all_assignees_done": true,
        }))
        .await;
    let r = fx
        .app
        .put_json_with_session(
            &format!("{}/tasks/{pending}", fx.path),
            json!({"status_id": fx.done}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(fx.state(pending).await, (fx.todo, false));
}

/// ステータスの分類を変える（API と同じ service の関数）
pub(crate) async fn change_category(
    app: &TestApp,
    project_id: Uuid,
    status_id: Uuid,
    category: &str,
) -> Result<(), common::error::AppError> {
    let payload = serde_json::from_value(json!({"category": category})).unwrap();
    service::statuses::update_status(&app.state.db, project_id, status_id, payload)
        .await
        .map(|_| ())
}

/// 既定の完了が完了でないステータスを指していても（壊れたデータ）、引き直しを繰り返さずに 409 を返す
#[tokio::test]
async fn completion_with_a_non_done_default_done_pointer_does_not_spin() {
    let fx = MoveFx::new().await;
    let task = fx
        .task_with(json!({
            "title": "task",
            "status_id": fx.todo,
            "assignees": [{"user_id": fx.user.id, "role": "assignee"}],
            "require_all_assignees_done": true,
        }))
        .await;
    fx.app
        .state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE projects SET default_done_status_id = $1 WHERE id = $2",
            [fx.todo_b.into(), fx.project_id.into()],
        ))
        .await
        .unwrap();
    let r = tokio::time::timeout(
        FINISH_TIMEOUT,
        fx.app.post_json_with_session(
            &format!("{}/tasks/{task}/assignees/{}/complete", fx.path, fx.user.id),
            json!({}),
        ),
    )
    .await
    .expect("returns without spinning");
    assert_eq!(r.status(), StatusCode::CONFLICT);
    assert_eq!(fx.state(task).await, (fx.todo, false));
}

// ---- 一括更新のスプリントのロックの順（TASK-781） ----

/// 一括更新でスプリントを設定するときは、スプリント行をタスク行より先に取る。スプリント行で待つ間、
/// タスク行は空いている（修正前はタスク行を持ってから外部キーの検査でスプリント行を待っていた）
#[tokio::test]
async fn bulk_sprint_change_takes_the_sprint_row_before_the_task_row() {
    let (app, _tp, _user, task_id, path) = setup().await;
    let sprint = |name: &'static str| {
        let app = &app;
        let path = &path;
        async move {
            let r = app
                .post_json_with_session(
                    &format!("{path}/sprints"),
                    json!({"name": name, "start_date": "2026-09-01", "end_date": "2026-09-14"}),
                )
                .await;
            assert_eq!(r.status(), StatusCode::CREATED);
            let body: Value = r.json().await.unwrap();
            body["id"].as_str().unwrap().parse::<Uuid>().unwrap()
        }
    };
    let bulk = |sprint_id: Uuid| {
        let client = app.session_client();
        let url = format!("{}{path}/tasks/bulk", app.base_url());
        async move {
            let r = client
                .post(url)
                .json(&json!({"task_ids": [task_id], "update": {"sprint_id": sprint_id}}))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK);
            r.json::<Value>().await.unwrap()
        }
    };
    let sprint_of = || async {
        let task: Value = app
            .get_with_session(&format!("{path}/tasks/{task_id}"))
            .await
            .json()
            .await
            .unwrap();
        task["sprint_id"].clone()
    };

    let open = sprint("open").await;
    let blocker = app.state.db.begin().await.unwrap();
    blocker
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM sprints WHERE id = $1 FOR UPDATE",
            [open.into()],
        ))
        .await
        .unwrap();
    let pid: i32 = blocker
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get("", "pid")
        .unwrap();
    let pending = tokio::spawn(bulk(open));
    wait_blocked(&app, pid, 1).await;
    let probe = app.state.db.begin().await.unwrap();
    let free = probe
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM tasks WHERE id = $1 FOR UPDATE NOWAIT",
            [task_id.into()],
        ))
        .await
        .is_ok();
    probe.rollback().await.unwrap();
    assert!(free, "スプリント行で待つ間はタスク行を持たない");
    blocker.commit().await.unwrap();
    let result = tokio::time::timeout(FINISH_TIMEOUT, pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["updated"], 1);
    assert_eq!(sprint_of().await, json!(open.to_string()));

    // 対照: 完了済みのスプリントも今と同じく設定でき、無いスプリントは not-found
    let closed = sprint("closed").await;
    for action in ["start", "complete"] {
        let r = app
            .post_json_with_session(&format!("{path}/sprints/{closed}/{action}"), json!({}))
            .await;
        assert_eq!(r.status(), StatusCode::OK);
    }
    let result = bulk(closed).await;
    assert_eq!(result["updated"], 1);
    assert_eq!(sprint_of().await, json!(closed.to_string()));
    let result = bulk(Uuid::new_v4()).await;
    assert_eq!(result["updated"], 0);
    assert_eq!(result["failed"][0]["reason"], "not-found");
    assert_eq!(sprint_of().await, json!(closed.to_string()));
}

/// 互いを親にする 2 本の更新を、どちらも相手の親を読む前の版（スナップショット）で走らせる。循環の検査は両方とも
/// 通るので、SERIALIZABLE が片方を直列化の失敗（40001）にする。その 1 本はやり直して循環を見つけ 409 になる
/// （修正前は 500）。どちらの順でも循環はできない
#[tokio::test]
async fn updates_making_each_other_the_parent_end_in_one_success_and_one_conflict() {
    let fx = MoveFx::new().await;
    let (a, b) = (fx.task(fx.todo).await, fx.task(fx.todo).await);
    // 2 本とも最初の文（移す先のステータス行の KEY SHARE）で待たせ、同じ時点の版を持たせてから放す
    let (holder, pid) = crate::sprints_integration::hold(
        &fx.app,
        "SELECT id FROM project_statuses WHERE id = $1 FOR UPDATE",
        fx.todo,
    )
    .await;
    let put = |task: Uuid, parent: Uuid| {
        fx.send(
            "PUT",
            format!("/tasks/{task}"),
            json!({"status_id": fx.todo, "parent_task_id": parent}),
        )
    };
    let (first, second) = (put(a, b), put(b, a));
    wait_blocked(&fx.app, pid, 2).await;
    holder.commit().await.unwrap();

    let mut statuses = [first.await.unwrap(), second.await.unwrap()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let db = &fx.app.state.db;
    let parent_of = |id: Uuid| async move {
        db.query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT parent_task_id FROM tasks WHERE id = $1",
            [id.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<Option<Uuid>>("", "parent_task_id")
        .unwrap()
    };
    let parents = (parent_of(a).await, parent_of(b).await);
    assert!(
        parents == (Some(b), None) || parents == (None, Some(a)),
        "片方だけが親を持つ: {parents:?}"
    );
}

/// 互いを逆向きにブロックする 2 本の関係の追加を、どちらも相手の関係を読む前の版で走らせる。循環の検査は両方とも
/// 通るので、SERIALIZABLE が片方を直列化の失敗（40001）にする。その 1 本はやり直して循環を見つけ 409 になる
/// （修正前は 500）。どちらの順でも循環はできない
#[tokio::test]
async fn inverse_blocking_relations_end_in_one_success_and_one_conflict() {
    let fx = MoveFx::new().await;
    let (a, b) = (fx.task(fx.todo).await, fx.task(fx.todo).await);
    // 2 本とも循環の検査（最初の文）を終えてから、関係の行の外部キーの検査（タスク行の KEY SHARE）で待たせる
    let (holder, pid) = crate::sprints_integration::hold(
        &fx.app,
        "SELECT id FROM tasks WHERE id = $1 FOR UPDATE",
        a,
    )
    .await;
    let add = |task: Uuid, target: Uuid| {
        fx.send(
            "POST",
            format!("/tasks/{task}/relations"),
            json!({"type": "blocks", "target_task_id": target}),
        )
    };
    let (first, second) = (add(a, b), add(b, a));
    wait_blocked(&fx.app, pid, 2).await;
    holder.commit().await.unwrap();

    let mut statuses = [first.await.unwrap(), second.await.unwrap()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::CONFLICT]);
    let edges = fx
        .app
        .state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT count(*)::bigint AS n FROM task_relations \
             WHERE blocker_task_id IN ($1, $2) OR blocked_task_id IN ($1, $2)",
            [a.into(), b.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<i64>("", "n")
        .unwrap();
    assert_eq!(edges, 1, "片方の向きだけが残る");
}

// ---- 完了時に進捗を 100% にする設定（TASK-686） ----

/// 分類の変更と移動が重なっても、進捗は確定した区分に合う
#[tokio::test]
async fn progress_follows_the_category_that_a_concurrent_change_committed() {
    // (移す先を未完了から完了へ変えるか, 移すタスク, 前から居たタスク)
    for (promote, moved_to, held_to) in [
        (true, (100, Some(37)), (100, Some(20))),
        (false, (37, None), (20, None)),
    ] {
        let fx = MoveFx::new().await;
        let db = &fx.app.state.db;
        set_auto_progress(db, fx.project_id, true).await;
        let (target, category) = if promote {
            (fx.todo_b, "done")
        } else {
            (fx.done, "todo")
        };
        let held = fx.task(target).await;
        let task = fx.task(fx.todo).await;
        if promote {
            set_progress(db, held, 20, None).await;
        } else {
            set_progress(db, held, 100, Some(20)).await;
        }
        set_progress(db, task, 37, None).await;
        let statuses = fx
            .overlap(
                held,
                || fx.change_category(target, category),
                || {
                    fx.send(
                        "PUT",
                        format!("/tasks/{task}"),
                        json!({"status_id": target}),
                    )
                },
            )
            .await;
        assert_eq!(statuses, (StatusCode::OK, StatusCode::OK));
        assert_eq!(progress_of(db, task).await, moved_to, "promote={promote}");
        assert_eq!(progress_of(db, held).await, held_to, "promote={promote}");
    }
}

/// 進捗の更新と完了が重なったら、確定した順に適用した値になる。親を同時に変える更新は
/// 直列化の失敗でやり直しても、確定後の進捗を退避する
#[tokio::test]
async fn progress_update_overlapping_completion_is_applied_in_commit_order() {
    let fx = MoveFx::new().await;
    let db = &fx.app.state.db;
    set_auto_progress(db, fx.project_id, true).await;
    let parent = fx.task(fx.todo).await;
    let edit = json!({"progress_pct": 60});
    let finish = json!({"status_id": fx.done});
    let finish_with_parent = json!({"status_id": fx.done, "parent_task_id": parent});
    for (first, second, expected, reopened) in [
        (&edit, &finish, (100, Some(60)), 60),
        (&edit, &finish_with_parent, (100, Some(60)), 60),
        (&finish, &edit, (60, None), 60),
        (&finish, &finish, (100, Some(37)), 37),
    ] {
        let task = fx.task(fx.todo).await;
        set_progress(db, task, 37, None).await;
        let path = format!("/tasks/{task}");
        let statuses = fx
            .overlap(
                task,
                || fx.send("PUT", path.clone(), first.clone()),
                || fx.send("PUT", path.clone(), second.clone()),
            )
            .await;
        assert_eq!(
            statuses,
            (StatusCode::OK, StatusCode::OK),
            "{first} {second}"
        );
        assert_eq!(progress_of(db, task).await, expected, "{first} {second}");
        let status = fx
            .send("PUT", path, json!({"status_id": fx.todo}))
            .await
            .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(progress_of(db, task).await, (reopened, None));
    }
}
