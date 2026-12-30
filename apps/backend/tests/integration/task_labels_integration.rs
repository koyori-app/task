use crate::common::TestApp;
use axum::http::StatusCode;
use sea_orm::{ConnectionTrait, DatabaseBackend, QueryResult, Statement, TransactionTrait};
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

async fn blocker_pid(txn: &sea_orm::DatabaseTransaction) -> i32 {
    txn.query_one_raw(Statement::from_string(
        DatabaseBackend::Postgres,
        "SELECT pg_backend_pid() AS pid",
    ))
    .await
    .expect("query blocker backend pid")
    .expect("blocker backend pid row")
    .try_get("", "pid")
    .expect("blocker backend pid")
}

async fn wait_until_both_requests_are_blocked(app: &TestApp, blocker_pid: i32) {
    wait_until_blocked(app, blocker_pid, 2, || false).await;
}

/// `blocker_pid` を直接・間接に待つ接続が `expected` 個になるか、`done` が真になるまで待つ。
async fn wait_until_blocked(
    app: &TestApp,
    blocker_pid: i32,
    expected: i64,
    done: impl Fn() -> bool,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let row: QueryResult = app
                .state
                .db
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "WITH RECURSIVE blocked(pid) AS ( \
                         SELECT pid FROM pg_stat_activity \
                         WHERE $1 = ANY(pg_blocking_pids(pid)) \
                         UNION \
                         SELECT activity.pid FROM pg_stat_activity AS activity \
                         JOIN blocked ON blocked.pid = ANY(pg_blocking_pids(activity.pid)) \
                     ) SELECT COUNT(*)::bigint AS count FROM blocked",
                    [blocker_pid.into()],
                ))
                .await
                .expect("query blocked task updates")
                .expect("blocked task updates count");
            let count: i64 = row.try_get("", "count").expect("blocked request count");
            if count >= expected || done() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("requests should wait for the blocker");
}

/// タスクのラベル付与（作成時 label_ids・更新時 label_ids 置き換え・レスポンス埋め込み）の統合テスト。
#[tokio::test]
async fn task_labels_suite() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;

    let status_path = format!(
        "/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let status = app
        .post_json_with_session(
            &status_path,
            serde_json::json!({
                "name": "Backlog",
                "color": "#336699",
                "position": 0,
                "is_default": true
            }),
        )
        .await;
    assert_eq!(status.status(), StatusCode::CREATED);
    let status_body: Value = status.json().await.expect("status json");
    let status_id = status_body["id"].as_str().expect("status id");

    let labels_path = format!(
        "/v1/tenants/{}/projects/{}/labels",
        tp.tenant_id, tp.project_id
    );
    let mut label_ids = Vec::new();
    for (name, color) in [
        ("bug", "#e11d48"),
        ("feature", "#3b82f6"),
        ("docs", "#10b981"),
    ] {
        let resp = app
            .post_json_with_session(
                &labels_path,
                serde_json::json!({ "name": name, "color": color }),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("label json");
        label_ids.push(body["id"].as_str().expect("label id").to_string());
    }

    // 作成時にラベルを付与でき、レスポンスに labels が埋め込まれる
    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );
    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({
                "title": "ラベル付きタスク",
                "status_id": status_id,
                "label_ids": [label_ids[0]]
            }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_body: Value = created.json().await.expect("created json");
    let task_id = created_body["id"].as_str().expect("task id").to_string();
    let created_labels = created_body["labels"].as_array().expect("labels array");
    assert_eq!(created_labels.len(), 1);
    assert_eq!(created_labels[0]["name"], "bug");

    // label_ids だけのボディで置き換え更新できる（他フィールド変更なしでも 200）
    let task_path = format!("{tasks_path}/{task_id}");
    let replaced = app
        .put_json_with_session(
            &task_path,
            serde_json::json!({ "label_ids": [label_ids[1]] }),
        )
        .await;
    assert_eq!(replaced.status(), StatusCode::OK);
    let replaced_body: Value = replaced.json().await.expect("replaced json");
    let replaced_labels = replaced_body["labels"].as_array().expect("labels array");
    assert_eq!(replaced_labels.len(), 1);
    assert_eq!(replaced_labels[0]["name"], "feature");

    // 置き換えは label_added / label_removed アクティビティとして 1 ラベル 1 件で記録される
    let activities_path = format!("{task_path}/activities");
    let activities = app.get_with_session(&activities_path).await;
    assert_eq!(activities.status(), StatusCode::OK);
    let activities_body: Value = activities.json().await.expect("activities json");
    let added_events: Vec<&Value> = activities_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_added")
        .collect();
    let removed_events: Vec<&Value> = activities_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_removed")
        .collect();
    assert_eq!(added_events.len(), 1);
    assert_eq!(added_events[0]["payload"]["label_id"], label_ids[1]);
    assert_eq!(added_events[0]["payload"]["name"], "feature");
    assert_eq!(removed_events.len(), 1);
    assert_eq!(removed_events[0]["payload"]["label_id"], label_ids[0]);
    assert_eq!(removed_events[0]["payload"]["name"], "bug");

    // 同じ集合への置き換えは記録されない
    let noop = app
        .put_json_with_session(
            &task_path,
            serde_json::json!({ "label_ids": [label_ids[1]] }),
        )
        .await;
    assert_eq!(noop.status(), StatusCode::OK);
    let activities_after_noop = app.get_with_session(&activities_path).await;
    let noop_body: Value = activities_after_noop.json().await.expect("noop json");
    let noop_events = noop_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_added" || a["event_type"] == "label_removed")
        .count();
    assert_eq!(noop_events, 2);

    // GET 詳細にも labels が載る
    let detail = app.get_with_session(&task_path).await;
    assert_eq!(detail.status(), StatusCode::OK);
    let detail_body: Value = detail.json().await.expect("detail json");
    assert_eq!(detail_body["labels"].as_array().expect("labels").len(), 1);

    // 一覧にも labels が載る
    let list = app.get_with_session(&tasks_path).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list_body: Value = list.json().await.expect("list json");
    let listed_task = list_body["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .find(|t| t["id"] == task_id.as_str())
        .expect("task in list");
    assert_eq!(listed_task["labels"][0]["name"], "feature");

    // label_id フィルタ: 指定ラベルが付いたタスクだけが返る
    let feature_task = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({
                "title": "feature ラベルのタスク",
                "status_id": status_id,
                "label_ids": [label_ids[1]]
            }),
        )
        .await;
    assert_eq!(feature_task.status(), StatusCode::CREATED);
    let feature_task_body: Value = feature_task.json().await.expect("feature task json");
    let feature_task_id = feature_task_body["id"].as_str().expect("task id");

    let filtered = app
        .get_with_session(&format!("{tasks_path}?label_id={}", label_ids[1]))
        .await;
    assert_eq!(filtered.status(), StatusCode::OK);
    let filtered_body: Value = filtered.json().await.expect("filtered json");
    let filtered_tasks = filtered_body["tasks"].as_array().expect("tasks array");
    assert_eq!(filtered_tasks.len(), 2);
    assert!(
        filtered_tasks
            .iter()
            .all(|t| t["id"] == task_id.as_str() || t["id"] == feature_task_id)
    );

    let filtered_bug = app
        .get_with_session(&format!("{tasks_path}?label_id={}", label_ids[0]))
        .await;
    assert_eq!(filtered_bug.status(), StatusCode::OK);
    let filtered_bug_body: Value = filtered_bug.json().await.expect("filtered bug json");
    assert_eq!(
        filtered_bug_body["tasks"].as_array().expect("tasks").len(),
        0
    );

    // 別プロジェクトのラベル ID は 400（付け替えも起きない）
    let other = app.insert_tenant_project(user.id).await;
    let other_labels_path = format!(
        "/v1/tenants/{}/projects/{}/labels",
        other.tenant_id, other.project_id
    );
    let foreign = app
        .post_json_with_session(
            &other_labels_path,
            serde_json::json!({ "name": "foreign", "color": "#000000" }),
        )
        .await;
    assert_eq!(foreign.status(), StatusCode::CREATED);
    let foreign_body: Value = foreign.json().await.expect("foreign json");
    let foreign_id = foreign_body["id"].as_str().expect("foreign id");

    let rejected = app
        .put_json_with_session(&task_path, serde_json::json!({ "label_ids": [foreign_id] }))
        .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let after_reject = app.get_with_session(&task_path).await;
    let after_reject_body: Value = after_reject.json().await.expect("after reject json");
    assert_eq!(after_reject_body["labels"][0]["name"], "feature");

    // 空配列で全解除
    let cleared = app
        .put_json_with_session(&task_path, serde_json::json!({ "label_ids": [] }))
        .await;
    assert_eq!(cleared.status(), StatusCode::OK);
    let cleared_body: Value = cleared.json().await.expect("cleared json");
    assert_eq!(cleared_body["labels"].as_array().expect("labels").len(), 0);

    // label_ids を送らなければ既存ラベルは維持される
    let relabel = app
        .put_json_with_session(
            &task_path,
            serde_json::json!({ "label_ids": [label_ids[0], label_ids[1]] }),
        )
        .await;
    assert_eq!(relabel.status(), StatusCode::OK);
    let untouched = app
        .put_json_with_session(&task_path, serde_json::json!({ "title": "改題" }))
        .await;
    assert_eq!(untouched.status(), StatusCode::OK);
    let untouched_body: Value = untouched.json().await.expect("untouched json");
    assert_eq!(
        untouched_body["labels"].as_array().expect("labels").len(),
        2
    );

    // 一括更新の add_label_ids も label_added として記録される
    let task_uuid = uuid::Uuid::parse_str(&task_id).expect("task uuid");
    let bulk_path = format!(
        "/v1/tenants/{}/projects/{}/tasks/bulk",
        tp.tenant_id, tp.project_id
    );
    let bulk_add = app
        .post_json_with_session(
            &bulk_path,
            serde_json::json!({
                "task_ids": [task_uuid],
                "update": { "add_label_ids": [label_ids[2]] }
            }),
        )
        .await;
    assert_eq!(bulk_add.status(), StatusCode::OK);
    let bulk_activities = app.get_with_session(&activities_path).await;
    let bulk_body: Value = bulk_activities.json().await.expect("bulk activities json");
    let bulk_added: Vec<&Value> = bulk_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_added")
        .collect();
    // 内訳: 置き換えで feature / 再付与で bug と feature / bulk 追加で docs
    assert_eq!(bulk_added.len(), 4);
    let docs_event = bulk_added
        .iter()
        .find(|a| a["payload"]["name"] == "docs")
        .expect("bulk label_added event");
    assert_eq!(docs_event["payload"]["label_id"], label_ids[2]);

    // 一括更新の remove_label_ids でラベルを外せる（label_removed として記録される）
    let bulk_remove = app
        .post_json_with_session(
            &bulk_path,
            serde_json::json!({
                "task_ids": [task_uuid],
                "update": { "remove_label_ids": [label_ids[2]] }
            }),
        )
        .await;
    assert_eq!(bulk_remove.status(), StatusCode::OK);
    let after_remove = app.get_with_session(&task_path).await;
    let after_remove_body: Value = after_remove.json().await.expect("after remove json");
    let mut names: Vec<&str> = after_remove_body["labels"]
        .as_array()
        .expect("labels")
        .iter()
        .map(|l| l["name"].as_str().expect("name"))
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["bug", "feature"]);
    let remove_activities = app.get_with_session(&activities_path).await;
    let remove_body: Value = remove_activities.json().await.expect("remove json");
    let removed_events: Vec<&Value> = remove_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_removed")
        .collect();
    // 内訳: 置き換えで bug と feature + 今回の bulk remove で docs
    assert_eq!(removed_events.len(), 3);
    let docs_removed = removed_events
        .iter()
        .find(|a| a["payload"]["name"] == "docs")
        .expect("bulk label_removed event");
    assert_eq!(docs_removed["payload"]["label_id"], label_ids[2]);

    // add と remove に同じ ID を含む一括更新は 400
    let conflicting = app
        .post_json_with_session(
            &bulk_path,
            serde_json::json!({
                "task_ids": [task_uuid],
                "update": {
                    "add_label_ids": [label_ids[0]],
                    "remove_label_ids": [label_ids[0]]
                }
            }),
        )
        .await;
    assert_eq!(conflicting.status(), StatusCode::BAD_REQUEST);

    // 未付与・他プロジェクトのラベル ID の remove は 200 の no-op（記録もされない）
    let harmless = app
        .post_json_with_session(
            &bulk_path,
            serde_json::json!({
                "task_ids": [task_uuid],
                "update": { "remove_label_ids": [foreign_id] }
            }),
        )
        .await;
    assert_eq!(harmless.status(), StatusCode::OK);
    let harmless_body: Value = harmless.json().await.expect("harmless json");
    assert_eq!(harmless_body["updated"], 1);
    let final_task = app.get_with_session(&task_path).await;
    let final_body: Value = final_task.json().await.expect("final json");
    assert_eq!(final_body["labels"].as_array().expect("labels").len(), 2);
    let final_activities = app.get_with_session(&activities_path).await;
    let final_activities_body: Value = final_activities.json().await.expect("final acts json");
    let final_count = final_activities_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_added" || a["event_type"] == "label_removed")
        .count();
    // no-op なので直前から増えない（label_added 4 件 + label_removed 3 件）
    assert_eq!(final_count, 7);

    // 互いに異なる ID なら add と remove を 1 リクエストで同時適用できる
    // （未付与の docs を add、付与済みの bug を remove → [docs, feature]）
    let bulk_both = app
        .post_json_with_session(
            &bulk_path,
            serde_json::json!({
                "task_ids": [task_uuid],
                "update": {
                    "add_label_ids": [label_ids[2]],
                    "remove_label_ids": [label_ids[0]]
                }
            }),
        )
        .await;
    assert_eq!(bulk_both.status(), StatusCode::OK);
    let after_both = app.get_with_session(&task_path).await;
    let after_both_body: Value = after_both.json().await.expect("after both json");
    let mut both_names: Vec<&str> = after_both_body["labels"]
        .as_array()
        .expect("labels")
        .iter()
        .map(|l| l["name"].as_str().expect("name"))
        .collect();
    both_names.sort_unstable();
    assert_eq!(both_names, ["docs", "feature"]);
    let both_activities = app.get_with_session(&activities_path).await;
    let both_body: Value = both_activities.json().await.expect("both acts json");
    let both_added: Vec<&Value> = both_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_added")
        .collect();
    let both_removed: Vec<&Value> = both_body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .filter(|a| a["event_type"] == "label_removed")
        .collect();
    // 同時適用は add 側と remove 側を両方記録する（docs の追加 / bug の削除が 1 件ずつ増える）
    assert_eq!(both_added.len(), 5);
    assert_eq!(both_removed.len(), 4);
    let docs_added = both_added
        .iter()
        .filter(|a| a["payload"]["name"] == "docs")
        .count();
    let bug_removed = both_removed
        .iter()
        .filter(|a| a["payload"]["name"] == "bug")
        .count();
    // docs は bulk 追加と今回の同時適用で 2 件、bug は最初の置き換えと今回で 2 件
    assert_eq!(docs_added, 2);
    assert_eq!(bug_removed, 2);
}

/// 同じタスクのラベル集合を並行して置換しても、二つの集合が合流しない。
#[tokio::test]
async fn concurrent_label_replacements_do_not_merge_sets() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;

    let status_path = format!(
        "/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let status = app
        .post_json_with_session(
            &status_path,
            serde_json::json!({
                "name": "Backlog",
                "color": "#336699",
                "position": 0,
                "is_default": true
            }),
        )
        .await;
    assert_eq!(status.status(), StatusCode::CREATED);
    let status_body: Value = status.json().await.expect("status json");
    let status_id = status_body["id"].as_str().expect("status id");

    let labels_path = format!(
        "/v1/tenants/{}/projects/{}/labels",
        tp.tenant_id, tp.project_id
    );
    let mut label_ids = Vec::new();
    for (name, color) in [("bug", "#e11d48"), ("feature", "#3b82f6")] {
        let response = app
            .post_json_with_session(
                &labels_path,
                serde_json::json!({ "name": name, "color": color }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: Value = response.json().await.expect("label json");
        label_ids.push(body["id"].as_str().expect("label id").to_string());
    }

    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );
    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({ "title": "並行置換", "status_id": status_id }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_body: Value = created.json().await.expect("created task json");
    let task_id = created_body["id"].as_str().expect("task id").to_string();
    let task_uuid: Uuid = task_id.parse().expect("task uuid");

    // NO KEY UPDATE は task_labels の外部キー検査を妨げず、親タスクの UPDATE と
    // SELECT FOR UPDATE だけを待機させる。旧実装なら両方の INSERT が先に完了して
    // 和集合となり、修正後は両方が DELETE 前にここで待機する。
    let blocker = app
        .state
        .db
        .begin()
        .await
        .expect("begin blocker transaction");
    blocker
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM tasks WHERE id = $1 FOR NO KEY UPDATE",
            [task_uuid.into()],
        ))
        .await
        .expect("lock task row")
        .expect("locked task row");
    let blocker_pid = blocker_pid(&blocker).await;

    let task_url = format!("{}{tasks_path}/{task_id}", app.base_url());
    let first_client = app.client().clone();
    let first_url = task_url.clone();
    let first_label_id = label_ids[0].clone();
    let first = tokio::spawn(async move {
        first_client
            .put(first_url)
            .json(&serde_json::json!({ "label_ids": [first_label_id] }))
            .send()
            .await
            .expect("first concurrent replacement")
    });
    let second_client = app.client().clone();
    let second_label_id = label_ids[1].clone();
    let second = tokio::spawn(async move {
        second_client
            .put(task_url)
            .json(&serde_json::json!({ "label_ids": [second_label_id] }))
            .send()
            .await
            .expect("second concurrent replacement")
    });

    wait_until_both_requests_are_blocked(&app, blocker_pid).await;
    blocker.commit().await.expect("release task row lock");

    let first_response = first.await.expect("join first replacement");
    let second_response = second.await.expect("join second replacement");
    assert_eq!(first_response.status(), StatusCode::OK);
    assert_eq!(second_response.status(), StatusCode::OK);

    let final_response = app
        .get_with_session(&format!("{tasks_path}/{task_id}"))
        .await;
    assert_eq!(final_response.status(), StatusCode::OK);
    let final_body: Value = final_response.json().await.expect("final task json");
    let final_labels = final_body["labels"].as_array().expect("final labels");
    assert_eq!(
        final_labels.len(),
        1,
        "concurrent replacements must not merge"
    );
    let final_id = final_labels[0]["id"].as_str().expect("final label id");
    assert!(label_ids.iter().any(|id| id == final_id));
}

/// タスクのラベルの置き換えと、残すラベルの削除が重なってもデッドロックしない（TASK-807）。
/// 置き換えを、足すラベル x の外部キーの検査で止め、その間にタスクに付いたままのラベル y を消す。
/// 全部消して入れ直す実装では、置き換えが (T, y) を消して持ち、削除が連鎖削除でそれを待ち、
/// 置き換えが (T, y) を入れ直す外部キーの検査で削除を待って、片方が 40P01 → 500 になる。
#[tokio::test]
async fn label_replacement_racing_a_kept_label_deletion_does_not_deadlock() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let project_path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);

    let status = app
        .post_json_with_session(
            &format!("{project_path}/statuses"),
            serde_json::json!({
                "name": "Backlog", "color": "#336699", "position": 0, "is_default": true,
            }),
        )
        .await;
    assert_eq!(status.status(), StatusCode::CREATED);
    let status: Value = status.json().await.expect("status json");

    let mut label_ids = Vec::new();
    for name in ["bug", "feature"] {
        let response = app
            .post_json_with_session(
                &format!("{project_path}/labels"),
                serde_json::json!({ "name": name, "color": "#e11d48" }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: Value = response.json().await.expect("label json");
        let id: Uuid = body["id"].as_str().expect("label id").parse().unwrap();
        label_ids.push(id);
    }
    // 置き換えは ID 順に入れるので、先に入れる方を x（止める側）にする
    label_ids.sort();
    let (x, y) = (label_ids[0], label_ids[1]);

    let created = app
        .post_json_with_session(
            &format!("{project_path}/tasks"),
            serde_json::json!({ "title": "置換と削除", "status_id": status["id"], "label_ids": [y] }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.expect("created task json");
    let task_path = format!("{project_path}/tasks/{}", created["id"].as_str().unwrap());

    // x の行を持って、置き換えの (T, x) の外部キーの検査（FOR KEY SHARE）を止める
    let blocker = app.state.db.begin().await.expect("begin blocker");
    blocker
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM labels WHERE id = $1 FOR UPDATE",
            [x.into()],
        ))
        .await
        .expect("lock label x")
        .expect("locked label x");
    let blocker_pid = blocker_pid(&blocker).await;

    let client = app.client().clone();
    let url = format!("{}{task_path}", app.base_url());
    let replacing = tokio::spawn(async move {
        client
            .put(url)
            .json(&serde_json::json!({ "label_ids": [x, y] }))
            .send()
            .await
            .expect("replace labels")
    });
    wait_until_blocked(&app, blocker_pid, 1, || false).await;

    let client = app.client().clone();
    let url = format!("{}{project_path}/labels/{y}", app.base_url());
    let deleting =
        tokio::spawn(async move { client.delete(url).send().await.expect("delete label") });
    // 全部消す実装では削除が置き換えを待つ。差分だけ消す実装では待たずに終わる
    wait_until_blocked(&app, blocker_pid, 2, || deleting.is_finished()).await;
    blocker.commit().await.expect("release label x");

    let join = |task: tokio::task::JoinHandle<reqwest::Response>| async move {
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("request finishes")
            .expect("join request")
    };
    let replaced = join(replacing).await;
    let deleted = join(deleting).await;
    assert_eq!(replaced.status(), StatusCode::OK);
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    let final_response = app.get_with_session(&task_path).await;
    assert_eq!(final_response.status(), StatusCode::OK);
    let final_body: Value = final_response.json().await.expect("final task json");
    let final_ids: Vec<&str> = final_body["labels"]
        .as_array()
        .expect("final labels")
        .iter()
        .map(|l| l["id"].as_str().unwrap())
        .collect();
    assert_eq!(final_ids, vec![x.to_string()]);
}

/// 付けるラベルが、存在の確認の後・挿入の前に削除されて確定しても、500 でなく 400 になる（TASK-808）。
/// 削除を確定させずに持ったまま要求を送ると、存在の確認（普通の SELECT）は消える前の行を見て通り、
/// 挿入の外部キーの検査が削除を待つ。削除を確定させると、挿入が外部キー違反（23503）になる。
#[tokio::test]
async fn adding_a_label_deleted_mid_request_is_bad_request() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let project_path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);

    let status = app
        .post_json_with_session(
            &format!("{project_path}/statuses"),
            serde_json::json!({
                "name": "Backlog", "color": "#336699", "position": 0, "is_default": true,
            }),
        )
        .await;
    assert_eq!(status.status(), StatusCode::CREATED);
    let status: Value = status.json().await.expect("status json");
    let created = app
        .post_json_with_session(
            &format!("{project_path}/tasks"),
            serde_json::json!({ "title": "消えるラベル", "status_id": status["id"] }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.expect("created task json");
    let task_id = created["id"].as_str().expect("task id").to_string();
    let task_path = format!("{project_path}/tasks/{task_id}");

    for (i, route) in ["update", "bulk", "create"].into_iter().enumerate() {
        let label = app
            .post_json_with_session(
                &format!("{project_path}/labels"),
                serde_json::json!({ "name": format!("gone-{i}"), "color": "#e11d48" }),
            )
            .await;
        assert_eq!(label.status(), StatusCode::CREATED);
        let label: Value = label.json().await.expect("label json");
        let label_id: Uuid = label["id"].as_str().unwrap().parse().unwrap();

        let blocker = app.state.db.begin().await.expect("begin blocker");
        blocker
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "DELETE FROM labels WHERE id = $1",
                [label_id.into()],
            ))
            .await
            .expect("delete label");
        let blocker_pid = blocker_pid(&blocker).await;

        let client = app.client().clone();
        let request = match route {
            "update" => client
                .put(format!("{}{task_path}", app.base_url()))
                .json(&serde_json::json!({ "label_ids": [label_id] })),
            "bulk" => client
                .post(format!("{}{project_path}/tasks/bulk", app.base_url()))
                .json(&serde_json::json!({
                    "task_ids": [task_id], "update": { "add_label_ids": [label_id] },
                })),
            _ => client
                .post(format!("{}{project_path}/tasks", app.base_url()))
                .json(&serde_json::json!({
                    "title": "作成", "status_id": status["id"], "label_ids": [label_id],
                })),
        };
        let sending = tokio::spawn(async move { request.send().await.expect("send request") });
        wait_until_blocked(&app, blocker_pid, 1, || false).await;
        blocker.commit().await.expect("commit label deletion");

        let response = tokio::time::timeout(Duration::from_secs(10), sending)
            .await
            .expect("request finishes")
            .expect("join request");
        if route == "bulk" {
            assert_eq!(response.status(), StatusCode::OK, "{route}");
            let body: Value = response.json().await.expect("bulk json");
            assert_eq!(body["updated"], 0, "{route}");
            assert_eq!(body["failed"][0]["task_id"], task_id, "{route}");
            assert_eq!(body["failed"][0]["reason"], "bad-request", "{route}");
        } else {
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{route}");
        }
    }

    let task = app.get_with_session(&task_path).await;
    let task: Value = task.json().await.expect("task json");
    assert_eq!(task["labels"].as_array().expect("labels").len(), 0);
}

/// ラベルの `icon_url` は `<img src>` に入るので、短い `https://` の URL だけを受け付ける（TASK-872）。
#[tokio::test]
async fn label_icon_url_accepts_only_short_https_urls() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let labels_path = format!(
        "/v1/tenants/{}/projects/{}/labels",
        tp.tenant_id, tp.project_id
    );
    let https_url = |len: usize| {
        let prefix = "https://example.com/";
        format!("{prefix}{}", "a".repeat(len - prefix.len()))
    };
    let at_limit = https_url(2048);
    let over_limit = https_url(2049);

    // 対照: https の URL は上限ちょうどまで通る
    let mut first_id = None;
    for (i, url) in [
        "https://example.com/a.png",
        "HTTPS://example.com/a.png",
        at_limit.as_str(),
    ]
    .iter()
    .enumerate()
    {
        let resp = app
            .post_json_with_session(
                &labels_path,
                serde_json::json!({ "name": format!("ok-{i}"), "color": "#000000", "icon_url": url }),
            )
            .await;
        assert_eq!(resp.status(), StatusCode::CREATED, "icon_url={url}");
        let label: Value = resp.json().await.expect("label json");
        assert_eq!(label["icon_url"], *url);
        first_id.get_or_insert_with(|| label["id"].as_str().expect("id").to_string());
    }

    let label_id = first_id.expect("first label");
    let label_path = format!("{labels_path}/{label_id}");
    for (i, url) in [
        "http://example.com/a.png",
        "data:image/png;base64,AAAA",
        "javascript:alert(1)",
        "/label.png",
        "",
        over_limit.as_str(),
    ]
    .iter()
    .enumerate()
    {
        let created = app
            .post_json_with_session(
                &labels_path,
                serde_json::json!({ "name": format!("bad-{i}"), "color": "#000000", "icon_url": url }),
            )
            .await;
        assert_eq!(
            created.status(),
            StatusCode::BAD_REQUEST,
            "create icon_url={url}"
        );
        let updated = app
            .put_json_with_session(&label_path, serde_json::json!({ "icon_url": url }))
            .await;
        assert_eq!(
            updated.status(),
            StatusCode::BAD_REQUEST,
            "update icon_url={url}"
        );
    }

    // 拒否した更新は保存されない
    let list: Value = app
        .get_with_session(&labels_path)
        .await
        .json()
        .await
        .expect("list json");
    let labels = list.as_array().expect("labels array");
    assert_eq!(labels.len(), 3);
    let kept = labels
        .iter()
        .find(|l| l["id"] == label_id.as_str())
        .expect("label in list");
    assert_eq!(kept["icon_url"], "https://example.com/a.png");

    let updated = app
        .put_json_with_session(
            &label_path,
            serde_json::json!({ "icon_url": "https://example.com/b.png" }),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated: Value = updated.json().await.expect("label json");
    assert_eq!(updated["icon_url"], "https://example.com/b.png");

    let cleared = app
        .put_json_with_session(&label_path, serde_json::json!({ "clear_icon_url": true }))
        .await;
    assert_eq!(cleared.status(), StatusCode::OK);
    let cleared: Value = cleared.json().await.expect("label json");
    assert!(cleared["icon_url"].is_null());
}

/// ラベルの説明は 1,000 文字まで（作成・更新・インポート）。修正前は上限が無く、超えても通る。
#[tokio::test]
async fn label_description_is_limited() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let base = format!(
        "/v1/tenants/{}/projects/{}/labels",
        tp.tenant_id, tp.project_id
    );
    let label = app
        .post_json_with_session(
            &base,
            serde_json::json!({ "name": "base", "color": "#e11d48" }),
        )
        .await;
    assert_eq!(label.status(), StatusCode::CREATED);
    let label: Value = label.json().await.expect("label json");
    let path = format!("{base}/{}", label["id"].as_str().expect("label id"));

    for (length, accepted) in [(1_001, false), (1_000, true)] {
        let description = "あ".repeat(length);
        let created = app
            .post_json_with_session(
                &base,
                serde_json::json!({
                    "name": "created", "color": "#e11d48", "description": description,
                }),
            )
            .await;
        let updated = app
            .put_json_with_session(&path, serde_json::json!({ "description": description }))
            .await;
        let imported = app
            .post_json_with_session(
                &format!("{base}/import"),
                serde_json::json!({
                    "version": 1,
                    "labels": [{
                        "name": "imported", "color": "#e11d48", "description": description,
                    }],
                }),
            )
            .await;
        for (operation, status) in [
            ("作成", created.status()),
            ("更新", updated.status()),
            ("インポート", imported.status()),
        ] {
            if accepted {
                assert!(status.is_success(), "{operation} {length}: {status}");
            } else {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{operation} {length}");
            }
        }
    }
}
