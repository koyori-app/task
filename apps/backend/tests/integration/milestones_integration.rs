use crate::common::{TestApp, insert_extra_project, insert_status};
use axum::http::StatusCode;
use entity::{project_statuses, tasks};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{Value, json};
use uuid::Uuid;

async fn insert_task(
    app: &TestApp,
    project_id: Uuid,
    created_by: Uuid,
    seq_id: i32,
    status_id: Uuid,
    milestone_id: Uuid,
    deleted: bool,
) -> Uuid {
    let task_id = Uuid::new_v4();
    tasks::ActiveModel {
        id: Set(task_id),
        project_id: Set(project_id),
        seq_id: Set(seq_id),
        title: Set(format!("task-{seq_id}")),
        description: Set(None),
        status_id: Set(status_id),
        priority: Set(tasks::TaskPriority::Medium),
        progress_pct: Set(0),
        progress_before_done: Set(None),
        parent_task_id: Set(None),
        milestone_id: Set(Some(milestone_id)),
        sprint_id: Set(None),
        soft_deadline: Set(None),
        hard_deadline: Set(None),
        planned_start_on: Set(None),
        require_all_assignees_done: Set(false),
        task_type_id: Set(None),
        estimated_minutes: Set(None),
        is_archived: Set(false),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
        updated_at: Set(chrono::Utc::now().into()),
        completed_at: Set(None),
        deleted_at: Set(deleted.then(|| chrono::Utc::now().into())),
        members_only: Set(false),
        created_via: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert task");
    task_id
}

/// マイルストーンの作成・一覧・詳細（進捗）・更新・削除と、別プロジェクトの ID の 404。
#[tokio::test]
async fn milestone_crud_and_progress() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let base = format!(
        "/v1/tenants/{}/projects/{}/milestones",
        tp.tenant_id, tp.project_id
    );

    // 作成 → 一覧に出る
    let created = app
        .post_json_with_session(
            &base,
            json!({ "name": "v1", "description": "最初", "due_date": "2026-07-01" }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.expect("milestone json");
    let id: Uuid = created["id"].as_str().expect("id").parse().expect("uuid");
    assert_eq!(created["created_by"], user.id.to_string());

    let list: Value = app
        .get_with_session(&base)
        .await
        .json()
        .await
        .expect("list");
    assert!(
        list.as_array()
            .expect("array")
            .iter()
            .any(|m| m["id"] == id.to_string())
    );

    // 詳細: タスク 0 件
    let path = format!("{base}/{id}");
    let detail = app.get_with_session(&path).await;
    assert_eq!(detail.status(), StatusCode::OK);
    let detail: Value = detail.json().await.expect("detail");
    assert_eq!(detail["progress_pct"], 0);
    assert_eq!(detail["task_counts"], json!({ "total": 0, "done": 0 }));
    assert_eq!(detail["name"], "v1");

    // 詳細: 2 件のうち 1 件が完了。削除済みは数えない
    let todo = Uuid::new_v4();
    insert_status(
        &app.state.db,
        todo,
        tp.project_id,
        "Todo",
        "#808080",
        0,
        project_statuses::StatusCategory::Todo,
        true,
        false,
    )
    .await
    .expect("todo status");
    let done = Uuid::new_v4();
    insert_status(
        &app.state.db,
        done,
        tp.project_id,
        "Done",
        "#00ff00",
        1,
        project_statuses::StatusCategory::Done,
        false,
        true,
    )
    .await
    .expect("done status");
    let open_task = insert_task(&app, tp.project_id, user.id, 1, todo, id, false).await;
    insert_task(&app, tp.project_id, user.id, 2, done, id, false).await;
    insert_task(&app, tp.project_id, user.id, 3, done, id, true).await;

    let detail: Value = app
        .get_with_session(&path)
        .await
        .json()
        .await
        .expect("detail");
    assert_eq!(detail["progress_pct"], 50);
    assert_eq!(detail["task_counts"], json!({ "total": 2, "done": 1 }));

    // 詳細: 割り切れない完了率は切り捨てる（3 件中 1 件で 33）
    insert_task(&app, tp.project_id, user.id, 4, todo, id, false).await;
    let detail: Value = app
        .get_with_session(&path)
        .await
        .json()
        .await
        .expect("detail");
    assert_eq!(detail["progress_pct"], 33);
    assert_eq!(detail["task_counts"], json!({ "total": 3, "done": 1 }));

    // 更新:名前の変更と説明の消去
    let updated = app
        .put_json_with_session(&path, json!({ "name": "v1.0", "clear_description": true }))
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated: Value = updated.json().await.expect("updated");
    assert_eq!(updated["name"], "v1.0");
    assert!(updated["description"].is_null());
    assert_eq!(updated["due_date"], "2026-07-01");

    // 別プロジェクトの ID では get・put・delete が 404
    let other_project = insert_extra_project(&app, tp.tenant_id).await;
    let other = format!(
        "/v1/tenants/{}/projects/{}/milestones/{id}",
        tp.tenant_id, other_project
    );
    assert_eq!(
        app.get_with_session(&other).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.put_json_with_session(&other, json!({ "name": "x" }))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.delete_with_session(&other).await.status(),
        StatusCode::NOT_FOUND
    );

    // 削除 → 詳細は 404、付いていたタスクの milestone_id は NULL
    assert_eq!(
        app.delete_with_session(&path).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.get_with_session(&path).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.delete_with_session(&path).await.status(),
        StatusCode::NOT_FOUND
    );
    let task = tasks::Entity::find_by_id(open_task)
        .one(&app.state.db)
        .await
        .expect("find task")
        .expect("task");
    assert_eq!(task.milestone_id, None);
}

// ---- 削除のロックの順（TASK-782） ----

use crate::common::{TestTenantProject, create_status, json_body};
use crate::sprints_integration::{hold, task_row_is_free};
use crate::task_update_concurrency_integration::wait_blocked;
use sea_orm::{ConnectionTrait, DatabaseBackend, Statement};

fn tasks_base(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    )
}

fn milestones_base(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/milestones",
        tp.tenant_id, tp.project_id
    )
}

async fn create_milestone(app: &TestApp, tp: &TestTenantProject, name: &str) -> Uuid {
    let created = app
        .post_json_with_session(
            &milestones_base(tp),
            json!({ "name": name, "due_date": "2026-07-01" }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    json_body(created).await["id"]
        .as_str()
        .expect("id")
        .parse()
        .expect("uuid")
}

async fn create_task_with(app: &TestApp, tp: &TestTenantProject, body: Value) -> Uuid {
    let created = app.post_json_with_session(&tasks_base(tp), body).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    json_body(created).await["id"]
        .as_str()
        .expect("id")
        .parse()
        .expect("uuid")
}

/// 2 件のタスクを作り、大きい ID → 小さい ID の順に 1 件ずつ `change` を送って (小さい ID, 大きい ID) を返す。
/// 書き直した行は物理順でも索引の順でも後ろに並ぶので、小さい ID が大きい ID の後ろへ回る
pub(crate) async fn two_tasks_with(
    app: &TestApp,
    tp: &TestTenantProject,
    status_id: Uuid,
    change: Value,
) -> (Uuid, Uuid) {
    let a = create_task_with(app, tp, json!({ "title": "A", "status_id": status_id })).await;
    let b = create_task_with(app, tp, json!({ "title": "B", "status_id": status_id })).await;
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    for id in [high, low] {
        let updated = app
            .put_json_with_session(&format!("{}/{id}", tasks_base(tp)), change.clone())
            .await;
        assert_eq!(updated.status(), StatusCode::OK);
    }
    (low, high)
}

pub(crate) async fn soft_delete(app: &TestApp, id: Uuid) {
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE tasks SET deleted_at = now() WHERE id = $1",
            [id.into()],
        ))
        .await
        .expect("soft-delete task");
}

async fn milestone_of(app: &TestApp, id: Uuid) -> Option<Uuid> {
    tasks::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("load task")
        .expect("task exists")
        .milestone_id
}

/// 削除は、付いているタスク行を ID 順に先に取る。大きい ID の行を持って待たせる間、削除済みの小さい ID の
/// 行はもう取られている（修正前は外部キーの `SET NULL` が物理順に書くので、小さい ID は空いていた）
#[tokio::test]
async fn deleting_a_milestone_locks_its_tasks_in_id_order() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let milestone = create_milestone(&app, &tp, "v1").await;
    let (low, high) = two_tasks_with(&app, &tp, todo, json!({ "milestone_id": milestone })).await;
    soft_delete(&app, low).await;

    let (holder, pid) = hold(&app, "SELECT id FROM tasks WHERE id = $1 FOR UPDATE", high).await;
    let client = app.session_client();
    let url = format!("{}{}/{milestone}", app.base_url(), milestones_base(&tp));
    let delete =
        tokio::spawn(async move { client.delete(url).send().await.expect("delete").status() });
    wait_blocked(&app, pid, 1).await;
    assert!(
        !task_row_is_free(&app, low).await,
        "削除は大きい ID の行を待つ前に、削除済みの小さい ID の行を取っている"
    );
    holder.commit().await.expect("release");
    assert_eq!(delete.await.expect("join"), StatusCode::NO_CONTENT);
    assert_eq!(milestone_of(&app, low).await, None);
    assert_eq!(milestone_of(&app, high).await, None);
}

/// 削除・付いていないタスクに付ける単体更新・タスク行を ID 順に取る第三者（分類の変更や PR のマージ）の 3 者が輪に
/// ならない。第三者が付いている小さい ID の行を持ち、削除がそれを待つ間に、大きい ID のタスクへ付ける更新が届く。
/// 更新は付ける行を先に `FOR KEY SHARE` で取るので削除を待ち、大きい ID の行を持たない。修正前は大きい ID の行を
/// 持ったまま外部キーの検査で削除を待ち、第三者が大きい ID の行を求めると `deadlock detected` になった。
/// `field` は `milestone_id` か `task_type_id`、`delete_path` は `target` の削除の URL
pub(crate) async fn assigning_does_not_deadlock_with_delete_and_id_order(
    app: &TestApp,
    tp: &TestTenantProject,
    status_id: Uuid,
    field: &str,
    target: Uuid,
    delete_path: String,
) {
    let a = create_task_with(app, tp, json!({ "title": "A", "status_id": status_id })).await;
    let b = create_task_with(app, tp, json!({ "title": "B", "status_id": status_id })).await;
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    let attached = app
        .put_json_with_session(
            &format!("{}/{low}", tasks_base(tp)),
            json!({ field: target }),
        )
        .await;
    assert_eq!(attached.status(), StatusCode::OK);

    let (third, pid) = hold(
        app,
        "SELECT id FROM tasks WHERE id = $1 FOR NO KEY UPDATE",
        low,
    )
    .await;
    let client = app.session_client();
    let delete_url = format!("{}{delete_path}", app.base_url());
    let delete_client = client.clone();
    let delete = tokio::spawn(async move {
        delete_client
            .delete(delete_url)
            .send()
            .await
            .expect("delete")
            .status()
    });
    wait_blocked(app, pid, 1).await;
    let update_url = format!("{}{}/{high}", app.base_url(), tasks_base(tp));
    let body = json!({ field: target });
    let update = tokio::spawn(async move {
        client
            .put(update_url)
            .json(&body)
            .send()
            .await
            .expect("update")
            .status()
    });
    wait_blocked(app, pid, 2).await;

    // 第三者が ID 順の 2 件目を取る
    let second = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        third.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM tasks WHERE id = $1 FOR NO KEY UPDATE",
            [high.into()],
        )),
    )
    .await
    .expect("第三者が大きい ID の行を待ち続けた");
    assert!(second.is_ok(), "第三者がデッドロックで落ちた: {second:?}");
    third.commit().await.expect("release");

    assert_eq!(delete.await.expect("join"), StatusCode::NO_CONTENT, "削除");
    assert_eq!(update.await.expect("join"), StatusCode::NOT_FOUND, "更新");
    for id in [low, high] {
        let row = tasks::Entity::find_by_id(id)
            .one(&app.state.db)
            .await
            .expect("load task")
            .expect("task exists");
        assert_eq!((row.milestone_id, row.task_type_id), (None, None));
    }
}

#[tokio::test]
async fn assigning_a_milestone_does_not_deadlock_with_delete_and_id_order() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let milestone = create_milestone(&app, &tp, "v1").await;
    let path = format!("{}/{milestone}", milestones_base(&tp));
    assigning_does_not_deadlock_with_delete_and_id_order(
        &app,
        &tp,
        todo,
        "milestone_id",
        milestone,
        path,
    )
    .await;
}

/// (タスク, 履歴, 通知, 配信行) の行数
async fn row_counts(app: &TestApp) -> (i64, i64, i64, i64) {
    let row = app
        .state
        .db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT (SELECT count(*) FROM tasks) AS tasks,
                    (SELECT count(*) FROM task_activities) AS activities,
                    (SELECT count(*) FROM notifications) AS notifications,
                    (SELECT count(*) FROM webhook_deliveries) AS deliveries",
        ))
        .await
        .expect("count rows")
        .expect("count row");
    (
        row.try_get("", "tasks").expect("tasks"),
        row.try_get("", "activities").expect("activities"),
        row.try_get("", "notifications").expect("notifications"),
        row.try_get("", "deliveries").expect("deliveries"),
    )
}

/// 削除が確定前に止まっている間に付けると、作成（ロックなしで確かめ、外部キーの検査で待つ）も単体更新
/// （マイルストーンの行を `FOR KEY SHARE` で待つ）も削除を待ち、確定後に 404 になる（修正前は 500）。何も書かれない
#[tokio::test]
async fn assigning_a_milestone_deleted_after_the_check_is_not_found() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let milestone = create_milestone(&app, &tp, "v1").await;
    let task = create_task_with(&app, &tp, json!({ "title": "既存", "status_id": todo })).await;
    let before = row_counts(&app).await;

    // 削除を確定させずに止める。作成は確認を通って外部キーの検査で、更新はマイルストーンの行で待つ
    let (holder, pid) = hold(&app, "DELETE FROM milestones WHERE id = $1", milestone).await;
    let client = app.session_client();
    let update_url = format!("{}{}/{task}", app.base_url(), tasks_base(&tp));
    let update_client = client.clone();
    let update = tokio::spawn(async move {
        update_client
            .put(update_url)
            .json(&json!({ "milestone_id": milestone }))
            .send()
            .await
            .expect("update")
            .status()
    });
    let create_url = format!("{}{}", app.base_url(), tasks_base(&tp));
    let create = tokio::spawn(async move {
        client
            .post(create_url)
            .json(&json!({ "title": "新規", "status_id": todo, "milestone_id": milestone }))
            .send()
            .await
            .expect("create")
            .status()
    });
    wait_blocked(&app, pid, 2).await;
    holder.commit().await.expect("commit delete");

    assert_eq!(update.await.expect("join"), StatusCode::NOT_FOUND, "更新");
    assert_eq!(create.await.expect("join"), StatusCode::NOT_FOUND, "作成");
    assert_eq!(milestone_of(&app, task).await, None);
    assert_eq!(row_counts(&app).await, before);
}

/// 親の変更と一緒に付ける単体更新（SERIALIZABLE）も、確かめた後に消えたマイルストーンは 404 になる。待った後の
/// `FOR KEY SHARE` は直列化の失敗（40001）になるが、やり直すとマイルストーンが無いと分かる（修正前は 500）
#[tokio::test]
async fn assigning_a_deleted_milestone_together_with_a_new_parent_is_not_found() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let milestone = create_milestone(&app, &tp, "v1").await;
    let parent = create_task_with(&app, &tp, json!({ "title": "親", "status_id": todo })).await;
    let task = create_task_with(&app, &tp, json!({ "title": "子", "status_id": todo })).await;
    let before = row_counts(&app).await;

    let (holder, pid) = hold(&app, "DELETE FROM milestones WHERE id = $1", milestone).await;
    let url = format!("{}{}/{task}", app.base_url(), tasks_base(&tp));
    let client = app.session_client();
    let update = tokio::spawn(async move {
        client
            .put(url)
            .json(&json!({ "parent_task_id": parent, "milestone_id": milestone }))
            .send()
            .await
            .expect("update")
            .status()
    });
    wait_blocked(&app, pid, 1).await;
    holder.commit().await.expect("commit delete");

    assert_eq!(update.await.expect("join"), StatusCode::NOT_FOUND);
    assert_eq!(milestone_of(&app, task).await, None);
    assert_eq!(row_counts(&app).await, before);
}

/// 対照: 重ならない削除は付いていたタスク（削除済みも）だけを未設定に戻し、別のマイルストーンのタスクは
/// 変えない。生きているマイルストーンは作成でも更新でも付けられる。無い ID と別のプロジェクトの ID は 404
#[tokio::test]
async fn deleting_a_milestone_clears_only_its_tasks() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let todo = create_status(&app, &tp, "Todo", false).await;
    let gone = create_milestone(&app, &tp, "gone").await;
    let kept = create_milestone(&app, &tp, "kept").await;
    let live = create_task_with(
        &app,
        &tp,
        json!({ "title": "live", "status_id": todo, "milestone_id": gone }),
    )
    .await;
    let deleted = create_task_with(
        &app,
        &tp,
        json!({ "title": "deleted", "status_id": todo, "milestone_id": gone }),
    )
    .await;
    soft_delete(&app, deleted).await;
    let other = create_task_with(&app, &tp, json!({ "title": "other", "status_id": todo })).await;
    let updated = app
        .put_json_with_session(
            &format!("{}/{other}", tasks_base(&tp)),
            json!({ "milestone_id": kept }),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);

    // 拒否: 無い ID と別のプロジェクトの ID。タスクは変わらない
    let other_project = insert_extra_project(&app, tp.tenant_id).await;
    for path in [
        format!("{}/{}", milestones_base(&tp), Uuid::new_v4()),
        format!(
            "/v1/tenants/{}/projects/{other_project}/milestones/{gone}",
            tp.tenant_id
        ),
    ] {
        assert_eq!(
            app.delete_with_session(&path).await.status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(milestone_of(&app, live).await, Some(gone));
    assert_eq!(milestone_of(&app, deleted).await, Some(gone));

    assert_eq!(
        app.delete_with_session(&format!("{}/{gone}", milestones_base(&tp)))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(milestone_of(&app, live).await, None);
    assert_eq!(milestone_of(&app, deleted).await, None);
    assert_eq!(milestone_of(&app, other).await, Some(kept));
}

/// 説明は 10,000 文字まで（バイト数ではなく文字数）。修正前は上限が無く、超えても通る。
#[tokio::test]
async fn milestone_description_is_limited() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let base = milestones_base(&tp);
    let id = create_milestone(&app, &tp, "v0").await;

    for (length, create, update) in [
        (10_001, StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST),
        (10_000, StatusCode::CREATED, StatusCode::OK),
    ] {
        let description = "あ".repeat(length);
        let created = app
            .post_json_with_session(
                &base,
                json!({ "name": "v1", "description": description, "due_date": "2026-07-01" }),
            )
            .await;
        assert_eq!(created.status(), create, "作成 {length}");
        let updated = app
            .put_json_with_session(
                &format!("{base}/{id}"),
                json!({ "description": description }),
            )
            .await;
        assert_eq!(updated.status(), update, "更新 {length}");
    }
}
