use crate::common::{TestApp, TestTenantProject, TestUser};
use axum::http::StatusCode;
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use uuid::Uuid;

use entity::project_members;

fn tasks_base(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/tasks",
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

async fn create_status(app: &TestApp, tp: &TestTenantProject) -> Uuid {
    let path = format!(
        "/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let response = app
        .post_json_with_session(
            &path,
            serde_json::json!({
                "name": "Todo",
                "color": "#336699",
                "position": 1,
                "is_default": true,
                "category": "todo",
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED, "create status");
    let body: serde_json::Value = response.json().await.expect("status json");
    body["id"]
        .as_str()
        .expect("status id")
        .parse()
        .expect("uuid")
}

fn task_ids(body: &serde_json::Value) -> Vec<String> {
    body["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .map(|t| t["id"].as_str().expect("id").to_string())
        .collect()
}

/// 次のページの鍵。取り切っていれば `None`。
fn next_cursor(body: &serde_json::Value) -> Option<String> {
    body["next_cursor"].as_str().map(|s| s.to_string())
}

async fn create_sort_task(
    app: &TestApp,
    tp: &TestTenantProject,
    status_id: Uuid,
    title: &str,
    priority: Option<&str>,
    soft_deadline: Option<&str>,
    assignee_id: Option<Uuid>,
) {
    let mut payload = serde_json::json!({ "title": title, "status_id": status_id });
    if let Some(priority) = priority {
        payload["priority"] = priority.into();
    }
    if let Some(soft_deadline) = soft_deadline {
        payload["soft_deadline"] = soft_deadline.into();
    }
    if let Some(user_id) = assignee_id {
        payload["assignees"] = serde_json::json!([{ "user_id": user_id, "role": "assignee" }]);
    }

    let response = app.post_json_with_session(&tasks_base(tp), payload).await;
    assert_eq!(response.status(), StatusCode::CREATED, "create {title}");
}

async fn sorted_titles(app: &TestApp, base: &str, sort: &str, limit: usize) -> Vec<String> {
    let mut titles = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let url = match &cursor {
            Some(cursor) => format!("{base}?sort={sort}&limit={limit}&cursor={cursor}"),
            None => format!("{base}?sort={sort}&limit={limit}"),
        };
        let response = app.get_with_session(&url).await;
        assert_eq!(response.status(), StatusCode::OK, "list {sort}");
        let body: serde_json::Value = response.json().await.expect("list json");
        titles.extend(
            body["tasks"]
                .as_array()
                .expect("tasks array")
                .iter()
                .map(|task| task["title"].as_str().expect("title").to_string()),
        );
        cursor = next_cursor(&body);
        if cursor.is_none() {
            break;
        }
    }
    titles
}

async fn add_project_member(app: &TestApp, project_id: Uuid, user_id: Uuid) {
    crate::common::ensure_tenant_member_for_project(&app.state.db, project_id, user_id).await;
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(project_members::ProjectRole::Member),
    }
    .insert(&app.state.db)
    .await
    .expect("add project member");
}

fn assert_user_summary(value: &serde_json::Value, expected_id: Uuid) {
    assert_eq!(
        value["id"].as_str(),
        Some(expected_id.to_string()).as_deref()
    );
    assert!(!value["username"].as_str().expect("username").is_empty());
    assert!(value.get("email").is_none(), "email must not be embedded");
}

async fn create_task(
    app: &TestApp,
    base: &str,
    status_id: Uuid,
    title: &str,
    parent_task_id: Option<&str>,
) -> serde_json::Value {
    let mut body = serde_json::json!({ "title": title, "status_id": status_id });
    if let Some(parent_task_id) = parent_task_id {
        body["parent_task_id"] = serde_json::Value::String(parent_task_id.to_string());
    }
    let response = app.post_json_with_session(base, body).await;
    assert_eq!(response.status(), StatusCode::CREATED, "create {title}");
    response.json().await.expect("task json")
}

/// 同時刻のタスクがページ境界をまたいでも、重複も欠落もしない。
///
/// List 表示はステータスごとに `cursor` でページを継ぐ。既定の並びは `created_at DESC`
/// だけだったので、同じ `created_at` を持つタスクが境界に来ると、静的なデータへの
/// 連続リクエストでも同じタスクが複数ページに出たり、別のタスクがどのページにも
/// 出なかったりする。frontend の `toTaskGroup()` は重複 ID を落とすので重複は隠れるが、
/// 欠落は戻らない。カーソルの不等式も `ORDER BY` と同じ形でないと同じことが起きる。
#[tokio::test]
async fn task_list_paging_is_stable_when_created_at_ties() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);

    // ページサイズ（20）を越える件数を、すべて同じ created_at で作る。
    // 作成 API は now() を入れるので、作ってから DB 側で揃える
    let count = 47;
    let mut created = Vec::new();
    for i in 0..count {
        let response = app
            .post_json_with_session(
                &base,
                serde_json::json!({ "title": format!("同時刻 {i}"), "status_id": status_id }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: serde_json::Value = response.json().await.expect("task json");
        created.push(body["id"].as_str().expect("id").to_string());
    }
    crate::common::execute_sql(
        &app.state.db,
        "UPDATE tasks SET created_at = now() WHERE project_id = $1",
        vec![tp.project_id.into()],
    )
    .await;

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let url = match &cursor {
            Some(c) => format!("{base}?limit=20&cursor={c}"),
            None => format!("{base}?limit=20"),
        };
        let page = app.get_with_session(&url).await;
        assert_eq!(page.status(), StatusCode::OK);
        let body: serde_json::Value = page.json().await.expect("list json");
        seen.extend(task_ids(&body));
        match next_cursor(&body) {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    assert_eq!(
        seen.len(),
        count,
        "ページを跨いで欠落・重複している: {} 件しか取れていない",
        seen.len()
    );
    let unique: std::collections::HashSet<&String> = seen.iter().collect();
    assert_eq!(unique.len(), count, "同じタスクが複数ページに出ている");

    // **並びが全順序になっていることを直接見る。**
    // 「ページを継いで欠落しない」だけでは、たまたま安定した実行計画のときに
    // タイブレーカーが無くても通ってしまう（seq scan の物理順で返るため）。
    // created_at が全件同じなので、id の降順になっていれば
    // `created_at DESC, id DESC` が効いている。
    let mut expected = seen.clone();
    expected.sort_by(|a, b| b.cmp(a));
    assert_eq!(
        seen, expected,
        "created_at が同じ行が id 降順に並んでいない（タイブレーカーが効いていない）"
    );
}

#[tokio::test]
async fn task_responses_include_user_info() {
    let mut app = TestApp::new().await;
    let (user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;

    // 担当者あり / なしのタスクを1件ずつ作成
    let with_assignee = app
        .post_json_with_session(
            &tasks_base(&tp),
            serde_json::json!({
                "title": "Assigned task",
                "status_id": status_id,
                "assignees": [{ "user_id": user.id, "role": "reviewer" }],
            }),
        )
        .await;
    assert_eq!(with_assignee.status(), StatusCode::CREATED);
    let created: serde_json::Value = with_assignee.json().await.expect("create json");
    // 作成レスポンス(TaskDetailResponse)にもユーザー情報が埋まる
    assert_user_summary(&created["created_by"], user.id);
    let task_id = created["id"].as_str().expect("task id").to_string();

    let without_assignee = app
        .post_json_with_session(
            &tasks_base(&tp),
            serde_json::json!({
                "title": "Unassigned task",
                "status_id": status_id,
            }),
        )
        .await;
    assert_eq!(without_assignee.status(), StatusCode::CREATED);

    // 一覧
    let response = app.get_with_session(&tasks_base(&tp)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.expect("list json");

    assert_eq!(body["total"].as_u64(), Some(2));
    let tasks = body["tasks"].as_array().expect("tasks array");
    assert_eq!(tasks.len(), 2);

    for task in tasks {
        assert_user_summary(&task["created_by"], user.id);
    }

    let assigned = tasks
        .iter()
        .find(|t| t["title"] == "Assigned task")
        .expect("assigned task in list");
    let assignees = assigned["assignees"].as_array().expect("assignees array");
    assert_eq!(assignees.len(), 1);
    assert_eq!(assignees[0]["role"].as_str(), Some("reviewer"));
    assert_user_summary(&assignees[0]["user"], user.id);

    let unassigned = tasks
        .iter()
        .find(|t| t["title"] == "Unassigned task")
        .expect("unassigned task in list");
    assert_eq!(unassigned["assignees"].as_array().map(Vec::len), Some(0));

    // 詳細も同じスキーマでユーザー情報を返す
    let detail = app
        .get_with_session(&format!("{}/{}", tasks_base(&tp), task_id))
        .await;
    assert_eq!(detail.status(), StatusCode::OK);
    let detail_body: serde_json::Value = detail.json().await.expect("detail json");
    assert_user_summary(&detail_body["created_by"], user.id);
    let detail_assignees = detail_body["assignees"].as_array().expect("assignees");
    assert_eq!(detail_assignees.len(), 1);
    assert_user_summary(&detail_assignees[0]["user"], user.id);

    app.cleanup_user(user.id).await;
}

/// 一覧のページを 1 つ読み、その ID を返す。
async fn list_page_ids(
    app: &TestApp,
    tp: &TestTenantProject,
    sort: &str,
    limit: u64,
    offset: u64,
) -> Vec<String> {
    let path = format!(
        "{}?sort={sort}&limit={limit}&offset={offset}",
        tasks_base(tp)
    );
    let response = app.get_with_session(&path).await;
    assert_eq!(response.status(), StatusCode::OK, "list page");
    let body: serde_json::Value = response.json().await.expect("list json");
    body["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .map(|task| task["id"].as_str().expect("task id").to_string())
        .collect()
}

/// 検索のページを 1 つ読み、その ID を返す。
async fn search_page_ids(
    app: &TestApp,
    tp: &TestTenantProject,
    query: &str,
    limit: u64,
    offset: u64,
) -> Vec<String> {
    let path = format!(
        "{}/search?q={query}&limit={limit}&offset={offset}",
        tasks_base(tp)
    );
    let response = app.get_with_session(&path).await;
    assert_eq!(response.status(), StatusCode::OK, "search page");
    let body: serde_json::Value = response.json().await.expect("search json");
    body["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .map(|hit| hit["id"].as_str().expect("task id").to_string())
        .collect()
}

/// 優先度も検索スコアも同値が並ぶ。並びを 1 列だけで決めると同値行の順序が未定義になり、
/// offset で続きを読んだときにタスクが重複・欠落する。ID を足して一意に決める。
#[tokio::test]
async fn pages_tied_tasks_in_a_single_order_so_none_is_skipped() {
    let mut app = TestApp::new().await;
    let (user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;

    // 優先度・期限・検索スコアがどれも同値になる 7 件。
    // ページサイズ 3 の境界（3・6 件目）を越える件数にして、境界の欠落を隠さない
    let mut created = Vec::new();
    for index in 0..7 {
        let response = app
            .post_json_with_session(
                &tasks_base(&tp),
                serde_json::json!({
                    "title": format!("paging {index}"),
                    "description": "paging",
                    "status_id": status_id,
                }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED, "create task");
        let body: serde_json::Value = response.json().await.expect("create json");
        created.push(body["id"].as_str().expect("task id").to_string());
    }
    // ID は作成順と無関係（UUID v4）なので、作った順のまま返っていれば食い違う
    let mut by_id_asc = created.clone();
    by_id_asc.sort();
    assert_ne!(by_id_asc, created, "作成順と ID 順が偶然一致した");
    // 一覧のタイブレーカーは id DESC。カーソルの不等式（TaskCursor::keyset_after の
    // `id.lt(...)`）がその向きに合わせてあるので、揃えないとページ境界で行が飛ぶ
    let by_id_desc: Vec<String> = by_id_asc.iter().rev().cloned().collect();

    for sort in ["priority_asc", "deadline_asc"] {
        let mut read = Vec::new();
        for offset in [0, 3, 6] {
            read.extend(list_page_ids(&app, &tp, sort, 3, offset).await);
        }
        assert_eq!(read, by_id_desc, "sort={sort}");
    }

    // 検索側はカーソルを持たないので、タイブレーカーは id ASC のまま
    let mut read = Vec::new();
    for offset in [0, 3, 6] {
        read.extend(search_page_ids(&app, &tp, "paging", 3, offset).await);
    }
    assert_eq!(read, by_id_asc, "search");

    app.cleanup_user(user.id).await;
}

/// 読んでいる最中にタスクが一覧から外れても、続きのページが 1 件も飛ばさない。
///
/// これが offset ページングで欠落が出る筋。1 ページ目を読んだ後に、そのページより
/// 前（新しい側）のタスクが別のステータスへ移ると、後続のタスクが 1 件ぶん前へ詰まる。
/// `offset=20` は詰まった後の 21 件目を指すので、境界にいたタスクがどのページにも
/// 出てこない。しかも最後のページが埋まらずに終わるため、「もっと見る」も消える。
/// カーソルは並び順のキーそのものを持つので、前が減っても位置が動かない。
#[tokio::test]
async fn task_list_paging_keeps_rows_that_shift_when_earlier_ones_leave_the_filter() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let todo_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);

    // 「移動先」のステータス。1 ページ目のタスクをここへ逃がして一覧から外す
    let statuses_path = format!(
        "/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let done = app
        .post_json_with_session(
            &statuses_path,
            serde_json::json!({
                "name": "Done",
                "color": "#22aa66",
                "position": 2,
                "is_default": false,
                "category": "done",
            }),
        )
        .await;
    assert_eq!(done.status(), StatusCode::CREATED);
    let done_body: serde_json::Value = done.json().await.expect("status json");
    let done_id = done_body["id"].as_str().expect("status id").to_string();

    // ページサイズ（20）を越える件数。境界の前後に十分な行を置く
    let count = 45;
    let mut created = Vec::new();
    for i in 0..count {
        let response = app
            .post_json_with_session(
                &base,
                serde_json::json!({ "title": format!("Todo {i}"), "status_id": todo_id }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body: serde_json::Value = response.json().await.expect("task json");
        created.push(body["id"].as_str().expect("id").to_string());
    }

    let scoped = format!("{base}?status_id={todo_id}&limit=20");
    let first = app.get_with_session(&scoped).await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_body: serde_json::Value = first.json().await.expect("list json");
    let first_ids = task_ids(&first_body);
    assert_eq!(first_ids.len(), 20);
    let cursor = next_cursor(&first_body).expect("まだ残っている");

    // 1 ページ目にいたタスクを 3 件、別のステータスへ移す（Todo の一覧から外れる）。
    // offset ならここで後続が 3 件ぶん前へ詰まり、境界の 3 件が飛ぶ
    let moved = 3;
    for id in first_ids.iter().take(moved) {
        let response = app
            .put_json_with_session(
                &format!("{base}/{id}"),
                serde_json::json!({ "status_id": done_id }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "move task out of Todo");
    }

    // カーソルで残りを読み切る
    let mut seen = first_ids.clone();
    let mut cursor = Some(cursor);
    while let Some(c) = cursor {
        let page = app.get_with_session(&format!("{scoped}&cursor={c}")).await;
        assert_eq!(page.status(), StatusCode::OK);
        let body: serde_json::Value = page.json().await.expect("list json");
        seen.extend(task_ids(&body));
        cursor = next_cursor(&body);
    }

    let unique: std::collections::HashSet<&String> = seen.iter().collect();
    assert_eq!(unique.len(), seen.len(), "同じタスクが複数ページに出ている");
    assert_eq!(
        seen.len(),
        count,
        "読んでいる最中に前のタスクが外れたぶんだけ後続が飛んでいる"
    );
    // 移した 3 件も含め、作った全件がどこかのページに出ている
    let seen_set: std::collections::HashSet<&String> = seen.iter().collect();
    for id in &created {
        assert!(
            seen_set.contains(id),
            "タスク {id} がどのページにも出ていない"
        );
    }
}

/// カーソルは並びごとに別物なので、`sort` を変えたまま使い回せない。
///
/// 黙って先頭へ戻すと、並び替えのたびに一覧が巻き戻って原因が見えなくなる。
#[tokio::test]
async fn task_list_rejects_a_cursor_made_for_another_sort() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);

    for i in 0..3 {
        let response = app
            .post_json_with_session(
                &base,
                serde_json::json!({ "title": format!("並び替え {i}"), "status_id": status_id }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    // 既定（created_at_desc）の 1 ページ目からカーソルを取る
    let first = app.get_with_session(&format!("{base}?limit=1")).await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_body: serde_json::Value = first.json().await.expect("list json");
    let cursor = next_cursor(&first_body).expect("まだ残っている");

    // 同じ並びなら続きが取れる（過剰に拒否していないこと）
    let same = app
        .get_with_session(&format!("{base}?limit=1&cursor={cursor}"))
        .await;
    assert_eq!(same.status(), StatusCode::OK);
    assert_eq!(task_ids(&same.json().await.expect("list json")).len(), 1);

    // 別の並びへ持ち込むと 400
    let crossed = app
        .get_with_session(&format!("{base}?limit=1&sort=priority_asc&cursor={cursor}"))
        .await;
    assert_eq!(crossed.status(), StatusCode::BAD_REQUEST);

    // offset と併用も 400（起点が二重になる）
    let mixed = app
        .get_with_session(&format!("{base}?limit=1&offset=20&cursor={cursor}"))
        .await;
    assert_eq!(mixed.status(), StatusCode::BAD_REQUEST);
}

/// ソートは鍵ごとに要る fixtures が違うので、組ごとに並べて 1 本で見る。
/// 既定ページ（20 件）の境界跨ぎは title の組で 1 度だけ見る。
#[tokio::test]
async fn task_list_sorts_by_every_supported_key() {
    let mut app = TestApp::new().await;

    // --- title: 既定ページを跨ぐ 27 件
    {
        let (_user, tp) = setup_project(&mut app).await;
        let status_id = create_status(&app, &tp).await;
        let base = tasks_base(&tp);
        for i in (0..27).rev() {
            create_sort_task(
                &app,
                &tp,
                status_id,
                &format!("Task {i:02}"),
                None,
                None,
                None,
            )
            .await;
        }

        let asc: Vec<String> = (0..27).map(|i| format!("Task {i:02}")).collect();
        let desc: Vec<String> = asc.iter().rev().cloned().collect();
        for (sort, expected) in [("title_asc", asc), ("title_desc", desc)] {
            assert_eq!(
                sorted_titles(&app, &base, sort, 20).await,
                expected,
                "{sort}"
            );
        }
    }

    // --- priority / deadline
    {
        let (_user, tp) = setup_project(&mut app).await;
        let status_id = create_status(&app, &tp).await;
        let base = tasks_base(&tp);
        let fixtures = [
            ("Fire", "CriticalFire", None),
            ("Critical", "Critical", Some("2026-06-01T00:00:00Z")),
            ("High", "High", Some("2026-01-01T00:00:00Z")),
            ("Medium", "Medium", Some("2026-03-01T00:00:00Z")),
            ("Low", "Low", Some("2026-02-01T00:00:00Z")),
            ("Trivial", "Trivial", Some("2026-05-01T00:00:00Z")),
        ];
        for (title, priority, deadline) in fixtures {
            create_sort_task(&app, &tp, status_id, title, Some(priority), deadline, None).await;
        }

        for (sort, expected) in [
            (
                "priority_asc",
                ["Fire", "Critical", "High", "Medium", "Low", "Trivial"],
            ),
            (
                "priority_desc",
                ["Trivial", "Low", "Medium", "High", "Critical", "Fire"],
            ),
            (
                "deadline_asc",
                ["High", "Low", "Medium", "Trivial", "Critical", "Fire"],
            ),
            (
                "deadline_desc",
                ["Critical", "Trivial", "Medium", "Low", "High", "Fire"],
            ),
        ] {
            assert_eq!(
                sorted_titles(&app, &base, sort, 2).await,
                expected,
                "{sort}"
            );
        }
    }

    // --- assignee: 大文字小文字を無視し、未割り当ては末尾
    {
        let (owner, tp) = setup_project(&mut app).await;
        let status_id = create_status(&app, &tp).await;
        let base = tasks_base(&tp);
        let akira = app.insert_user_default().await;
        let zeta = app.insert_user_default().await;
        add_project_member(&app, tp.project_id, akira.id).await;
        add_project_member(&app, tp.project_id, zeta.id).await;
        for (name, id) in [("Mika", owner.id), ("akira", akira.id), ("Zeta", zeta.id)] {
            crate::common::execute_sql(
                &app.state.db,
                "UPDATE users SET username = $1 WHERE id = $2",
                vec![name.into(), id.into()],
            )
            .await;
        }

        create_sort_task(&app, &tp, status_id, "Unassigned", None, None, None).await;
        create_sort_task(
            &app,
            &tp,
            status_id,
            "Mika task",
            None,
            None,
            Some(owner.id),
        )
        .await;
        create_sort_task(
            &app,
            &tp,
            status_id,
            "Akira task",
            None,
            None,
            Some(akira.id),
        )
        .await;
        create_sort_task(&app, &tp, status_id, "Zeta task", None, None, Some(zeta.id)).await;

        for (sort, expected) in [
            (
                "assignee_asc",
                ["Akira task", "Mika task", "Zeta task", "Unassigned"],
            ),
            (
                "assignee_desc",
                ["Zeta task", "Mika task", "Akira task", "Unassigned"],
            ),
        ] {
            assert_eq!(
                sorted_titles(&app, &base, sort, 2).await,
                expected,
                "{sort}"
            );
        }
    }
}

#[tokio::test]
async fn root_only_list_pages_only_root_tasks_without_duplicates() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);

    let mut roots = Vec::new();
    for i in 0..24 {
        let task = create_task(&app, &base, status_id, &format!("Root {i}"), None).await;
        roots.push(task["id"].as_str().expect("root id").to_string());
    }
    for i in 0..5 {
        create_task(
            &app,
            &base,
            status_id,
            &format!("Child {i}"),
            Some(&roots[0]),
        )
        .await;
    }

    let all = app.get_with_session(&base).await;
    assert_eq!(all.status(), StatusCode::OK);
    let all_body: serde_json::Value = all.json().await.expect("all tasks json");
    assert_eq!(all_body["total"].as_u64(), Some(29));

    let scoped = format!("{base}?root_only=true&limit=10");
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let url = match &cursor {
            Some(cursor) => format!("{scoped}&cursor={cursor}"),
            None => scoped.clone(),
        };
        let response = app.get_with_session(&url).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.expect("root tasks json");
        assert_eq!(body["total"].as_u64(), Some(24));
        seen.extend(task_ids(&body));
        cursor = next_cursor(&body);
        if cursor.is_none() {
            break;
        }
    }

    let expected: std::collections::HashSet<_> = roots.iter().collect();
    let actual: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(seen.len(), 24, "page boundary lost or duplicated a root");
    assert_eq!(actual, expected, "a child leaked into the root list");
}

#[tokio::test]
async fn root_only_treats_children_of_hidden_parents_as_roots() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);

    let archived_parent = create_task(&app, &base, status_id, "Archived parent", None).await;
    let archived_parent_id = archived_parent["id"].as_str().expect("parent id");
    let archived_child = create_task(
        &app,
        &base,
        status_id,
        "Child of archived parent",
        Some(archived_parent_id),
    )
    .await;
    let archived_child_id = archived_child["id"].as_str().expect("child id");
    let archive = app
        .put_json_with_session(
            &format!("{base}/{archived_parent_id}"),
            serde_json::json!({ "is_archived": true }),
        )
        .await;
    assert_eq!(archive.status(), StatusCode::OK);

    let deleted_parent = create_task(&app, &base, status_id, "Deleted parent", None).await;
    let deleted_parent_id = deleted_parent["id"].as_str().expect("parent id");
    let deleted_child = create_task(
        &app,
        &base,
        status_id,
        "Child of deleted parent",
        Some(deleted_parent_id),
    )
    .await;
    let deleted_child_id = deleted_child["id"].as_str().expect("child id");
    let delete = app
        .delete_with_session(&format!("{base}/{deleted_parent_id}"))
        .await;
    assert_eq!(delete.status(), StatusCode::NO_CONTENT);

    let response = app
        .get_with_session(&format!("{base}?root_only=true"))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.expect("root tasks json");
    let ids: std::collections::HashSet<_> = task_ids(&body).into_iter().collect();
    assert!(ids.contains(archived_child_id));
    assert!(ids.contains(deleted_child_id));
    assert!(!ids.contains(archived_parent_id));
    assert!(!ids.contains(deleted_parent_id));
}

#[tokio::test]
async fn relations_include_parent_and_stably_order_subtasks() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);

    let parent = create_task(&app, &base, status_id, "Parent", None).await;
    let parent_id = parent["id"].as_str().expect("parent id");
    let first = create_task(&app, &base, status_id, "First child", Some(parent_id)).await;
    let second = create_task(&app, &base, status_id, "Second child", Some(parent_id)).await;

    let parent_relations = app
        .get_with_session(&format!("{base}/{parent_id}/relations"))
        .await;
    assert_eq!(parent_relations.status(), StatusCode::OK);
    let body: serde_json::Value = parent_relations.json().await.expect("relations json");
    assert!(body["parent"].is_null());
    let child_ids: Vec<_> = body["subtasks"]
        .as_array()
        .expect("subtasks")
        .iter()
        .map(|task| task["id"].as_str().expect("child id"))
        .collect();
    assert_eq!(
        child_ids,
        vec![
            first["id"].as_str().expect("first id"),
            second["id"].as_str().expect("second id")
        ]
    );

    let child_relations = app
        .get_with_session(&format!(
            "{base}/{}/relations",
            first["id"].as_str().expect("first id")
        ))
        .await;
    assert_eq!(child_relations.status(), StatusCode::OK);
    let child_body: serde_json::Value = child_relations.json().await.expect("relations json");
    assert_eq!(child_body["parent"]["id"].as_str(), Some(parent_id));

    let delete = app
        .delete_with_session(&format!("{base}/{parent_id}"))
        .await;
    assert_eq!(delete.status(), StatusCode::NO_CONTENT);
    let orphan_relations = app
        .get_with_session(&format!(
            "{base}/{}/relations",
            first["id"].as_str().expect("first id")
        ))
        .await;
    assert_eq!(orphan_relations.status(), StatusCode::OK);
    let orphan_body: serde_json::Value = orphan_relations.json().await.expect("relations json");
    assert!(orphan_body["parent"].is_null());
}

#[tokio::test]
async fn root_and_subtask_lists_apply_the_same_filters() {
    let mut app = TestApp::new().await;
    let (user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);
    let project_base = base.strip_suffix("/tasks").unwrap();
    let response = app
        .post_json_with_session(
            &format!("{project_base}/labels"),
            serde_json::json!({ "name": "X", "color": "#336699" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let label: serde_json::Value = response.json().await.unwrap();
    let label_id = label["id"].as_str().unwrap();
    let hidden_parent = create_task(&app, &base, status_id, "No label", None).await;
    let parent = create_task(&app, &base, status_id, "Labelled parent", None).await;
    let parent_id = parent["id"].as_str().unwrap();
    let child = create_task(&app, &base, status_id, "Labelled child", Some(parent_id)).await;
    let excluded = create_task(&app, &base, status_id, "Unlabelled child", Some(parent_id)).await;
    let archived = create_task(&app, &base, status_id, "Archived child", Some(parent_id)).await;
    let orphan = create_task(
        &app,
        &base,
        status_id,
        "Child of unlabelled parent",
        hidden_parent["id"].as_str(),
    )
    .await;
    for task in [&parent, &child, &archived, &orphan] {
        let response = app
            .put_json_with_session(
                &format!("{base}/{}", task["id"].as_str().unwrap()),
                serde_json::json!({ "label_ids": [label_id] }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let response = app
        .put_json_with_session(
            &format!("{base}/{}", archived["id"].as_str().unwrap()),
            serde_json::json!({ "is_archived": true }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    // 親が条件外の子をルートとして数え、ページをまたいでも欠落・重複しない。
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let mut url =
            format!("{base}?root_only=true&label_id={label_id}&status_id={status_id}&limit=1");
        if let Some(c) = &cursor {
            url.push_str(&format!("&cursor={c}"));
        }
        let response = app.get_with_session(&url).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["total"], 2);
        seen.extend(task_ids(&body));
        cursor = next_cursor(&body);
        if cursor.is_none() {
            break;
        }
    }
    seen.sort();
    let mut expected = vec![
        parent_id.to_string(),
        orphan["id"].as_str().unwrap().to_string(),
    ];
    expected.sort();
    assert_eq!(seen, expected);

    // 展開は同じ一覧 API に parent_task_id を付ける。条件外・アーカイブ済みの子は混ざらない。
    for (is_archived, expected) in [(false, &child), (true, &archived)] {
        let response = app.get_with_session(&format!(
            "{base}?parent_task_id={parent_id}&label_id={label_id}&status_id={status_id}&is_archived={is_archived}"
        )).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(
            task_ids(&body),
            vec![expected["id"].as_str().unwrap().to_string()]
        );
    }
    // ステータス・優先度・担当者も親の存在判定に含める。
    let response = app
        .post_json_with_session(
            &format!("{project_base}/statuses"),
            serde_json::json!({ "name": "Doing", "color": "#336699", "position": 2, "is_default": false, "category": "todo" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let other_status: serde_json::Value = response.json().await.unwrap();
    let other_status = other_status["id"].as_str().unwrap();
    let excluded_id = excluded["id"].as_str().unwrap();
    let response = app
        .put_json_with_session(
            &format!("{base}/{excluded_id}"),
            serde_json::json!({ "status_id": other_status, "priority": "High" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = app
        .post_json_with_session(
            &format!("{base}/{excluded_id}/assignees"),
            serde_json::json!({ "user_id": user.id, "role": "assignee" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    for filter in [
        format!("status_id={other_status}"),
        "priority=high".to_string(),
        format!("assignee_id={}", user.id),
    ] {
        let response = app
            .get_with_session(&format!("{base}?root_only=true&{filter}"))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(task_ids(&body), vec![excluded_id.to_string()]);
    }
}

/// `created_by` はその人が作ったタスクだけを返し、他の条件とは AND で効く。
/// 端末側で絞るとカーソルで読み足す前の分が漏れるので、ページをまたいでも欠落しないことを見る。
#[tokio::test]
async fn task_list_filters_by_creator() {
    let mut app = TestApp::new().await;
    let (owner, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);
    let member = app.insert_user_default().await;
    add_project_member(&app, tp.project_id, member.id).await;

    let mut owner_ids = Vec::new();
    for title in ["Owner A", "Owner B", "Owner C"] {
        let task = create_task(&app, &base, status_id, title, None).await;
        owner_ids.push(task["id"].as_str().unwrap().to_string());
    }
    app.login_session_no_content(&member.email, &member.password)
        .await;
    let member_task = create_task(&app, &base, status_id, "Member A", None).await;
    let member_task_id = member_task["id"].as_str().unwrap().to_string();
    create_task(&app, &base, status_id, "Member B", None).await;
    // 担当者だけでは絞り切れないよう、作成者の違う 2 件に同じ担当者を付ける。
    for id in [&owner_ids[0], &member_task_id] {
        let response = app
            .post_json_with_session(
                &format!("{base}/{id}/assignees"),
                serde_json::json!({ "user_id": owner.id, "role": "assignee" }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    // 1 件ずつカーソルで読み足しても、作成者のタスクだけが並び順どおりに揃う。
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let mut url = format!("{base}?created_by={}&sort=title_desc&limit=1", owner.id);
        if let Some(c) = &cursor {
            url.push_str(&format!("&cursor={c}"));
        }
        let response = app.get_with_session(&url).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["total"], 3);
        seen.extend(task_ids(&body));
        cursor = next_cursor(&body);
        if cursor.is_none() {
            break;
        }
    }
    owner_ids.reverse();
    assert_eq!(seen, owner_ids);

    // 担当者・ステータスとは AND。担当者は owner、作成者は member のタスクだけが残る。
    let response = app
        .get_with_session(&format!(
            "{base}?created_by={}&assignee_id={}&status_id={status_id}",
            member.id, owner.id
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(task_ids(&body), vec![member_task_id]);
}

/// `unassigned=true` は担当者が 1 人もいないタスクだけを返す（役割は問わない）。
#[tokio::test]
async fn task_list_filters_by_unassigned() {
    let mut app = TestApp::new().await;
    let (owner, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);
    let member = app.insert_user_default().await;
    add_project_member(&app, tp.project_id, member.id).await;

    let assigned_a = create_task(&app, &base, status_id, "Assigned A", None).await;
    let assigned_b = create_task(&app, &base, status_id, "Assigned B", None).await;
    let free_a = create_task(&app, &base, status_id, "Free A", None).await;
    let free_b = create_task(&app, &base, status_id, "Free B", None).await;
    let parent = create_task(&app, &base, status_id, "Parent", None).await;
    let parent_id = parent["id"].as_str().unwrap();
    create_task(&app, &base, status_id, "Child", Some(parent_id)).await;
    let assigned_a_id = assigned_a["id"].as_str().unwrap().to_string();
    for (id, user_id, role) in [
        (assigned_a_id.as_str(), owner.id, "assignee"),
        (assigned_b["id"].as_str().unwrap(), member.id, "primary"),
        (parent_id, owner.id, "assignee"),
    ] {
        let response = app
            .post_json_with_session(
                &format!("{base}/{id}/assignees"),
                serde_json::json!({ "user_id": user_id, "role": role }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    // 役割（primary / assignee）を問わず、担当者がいるタスクは出ない。
    let free = ["Child", "Free A", "Free B"];
    let url = format!("{base}?unassigned=true&sort=title_asc");
    assert_eq!(titles_for(&app, &url).await, free);
    let response = app.get_with_session(&url).await;
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["total"], 3);

    // 対照: false と未指定は絞らない。assignee_id は従来どおり。
    let all = [
        "Assigned A",
        "Assigned B",
        "Child",
        "Free A",
        "Free B",
        "Parent",
    ];
    for url in [
        format!("{base}?unassigned=false&sort=title_asc"),
        format!("{base}?sort=title_asc"),
    ] {
        assert_eq!(titles_for(&app, &url).await, all, "{url}");
    }
    let url = format!("{base}?assignee_id={}&sort=title_asc", owner.id);
    assert_eq!(titles_for(&app, &url).await, ["Assigned A", "Parent"]);

    // 他の条件とは AND。
    let url = format!(
        "{base}?unassigned=true&created_by={}&sort=title_asc",
        owner.id
    );
    assert_eq!(titles_for(&app, &url).await, free);
    let response = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/projects/{}/statuses", tp.tenant_id, tp.project_id),
            serde_json::json!({ "name": "Doing", "color": "#336699", "position": 2, "is_default": false, "category": "todo" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let other_status: serde_json::Value = response.json().await.unwrap();
    let other_status = other_status["id"].as_str().unwrap();
    let response = app
        .put_json_with_session(
            &format!("{base}/{}", free_b["id"].as_str().unwrap()),
            serde_json::json!({ "status_id": other_status }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let url = format!("{base}?unassigned=true&status_id={other_status}");
    assert_eq!(titles_for(&app, &url).await, ["Free B"]);

    // 担当者が付いている親は条件外なので、その子はルート扱いになる。
    let url = format!("{base}?unassigned=true&root_only=true&sort=title_asc");
    assert_eq!(titles_for(&app, &url).await, free);

    // 1 件ずつカーソルで読み足しても欠落しない。
    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let mut url = format!("{base}?unassigned=true&sort=title_asc&limit=1");
        if let Some(c) = &cursor {
            url.push_str(&format!("&cursor={c}"));
        }
        let response = app.get_with_session(&url).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.unwrap();
        seen.extend(
            body["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["title"].as_str().unwrap().to_string()),
        );
        cursor = next_cursor(&body);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen, free);

    // 担当を外すと戻る。
    let response = app
        .delete_with_session(&format!("{base}/{assigned_a_id}/assignees/{}", owner.id))
        .await;
    assert!(response.status().is_success(), "{}", response.status());
    let url = format!("{base}?unassigned=true&root_only=true&sort=title_asc");
    assert_eq!(
        titles_for(&app, &url).await,
        ["Assigned A", "Child", "Free A", "Free B"]
    );

    // assignee_id とは同時に指定できない。false なら併用できる。
    let response = app
        .get_with_session(&format!("{base}?unassigned=true&assignee_id={}", owner.id))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = app
        .get_with_session(&format!("{base}?unassigned=false&assignee_id={}", owner.id))
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    // 担当者なしの親の下にある担当者なしの子は、root_only を付けると隠れる。
    create_task(
        &app,
        &base,
        status_id,
        "Free A Child",
        Some(free_a["id"].as_str().unwrap()),
    )
    .await;
    let url = format!("{base}?unassigned=true&sort=title_asc");
    assert_eq!(
        titles_for(&app, &url).await,
        ["Assigned A", "Child", "Free A", "Free A Child", "Free B"]
    );
    let url = format!("{base}?unassigned=true&root_only=true&sort=title_asc");
    assert_eq!(
        titles_for(&app, &url).await,
        ["Assigned A", "Child", "Free A", "Free B"]
    );
}

async fn titles_for(app: &TestApp, url: &str) -> Vec<String> {
    let response = app.get_with_session(url).await;
    assert_eq!(response.status(), StatusCode::OK, "{url}");
    let body: serde_json::Value = response.json().await.unwrap();
    body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap().to_string())
        .collect()
}

/// 開始予定日は作成時に保存され、一覧で両端を含む範囲で絞り込める。
#[tokio::test]
async fn task_list_filters_by_planned_start_range() {
    let mut app = TestApp::new().await;
    let (owner, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);

    let mut task_a = String::new();
    for (title, planned) in [
        ("A", Some("2026-10-01")),
        ("B", Some("2026-10-05")),
        ("C", Some("2026-10-10")),
        ("D", None),
    ] {
        let response = app
            .post_json_with_session(
                &base,
                serde_json::json!({
                    "title": title,
                    "status_id": status_id,
                    "planned_start_on": planned,
                }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED, "create {title}");
        let task: serde_json::Value = response.json().await.unwrap();
        assert_eq!(
            task["planned_start_on"],
            serde_json::json!(planned),
            "{title}"
        );
        if title == "A" {
            task_a = task["id"].as_str().unwrap().to_string();
        }
    }

    // 両端を含む。範囲を指定すると開始予定日が未設定のタスクは外れる
    for (query, expected) in [
        (
            "planned_start_from=2026-10-05&planned_start_to=2026-10-10",
            vec!["B", "C"],
        ),
        ("planned_start_from=2026-10-06", vec!["C"]),
        ("planned_start_to=2026-10-01", vec!["A"]),
        (
            "planned_start_from=2026-10-10&planned_start_to=2026-10-10",
            vec!["C"],
        ),
        ("", vec!["A", "B", "C", "D"]),
    ] {
        assert_eq!(
            titles_for(&app, &format!("{base}?sort=title_asc&{query}")).await,
            expected,
            "{query}"
        );
    }

    // from > to は 400（1 日の逆転でも）
    let response = app
        .get_with_session(&format!(
            "{base}?planned_start_from=2026-10-11&planned_start_to=2026-10-10"
        ))
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // My Tasks にも開始予定日が載る
    let response = app
        .post_json_with_session(
            &format!("{base}/{task_a}/assignees"),
            serde_json::json!({ "user_id": owner.id, "role": "assignee" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let response = app
        .get_with_session(&format!(
            "/v1/tenants/{}/users/me/tasks?filter=all",
            tp.tenant_id
        ))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    let item = body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == task_a.as_str())
        .expect("assigned task in my tasks");
    assert_eq!(item["planned_start_on"], "2026-10-01");
}

/// TASK-646: ラベルも種別も無いタスクの一覧・詳細では、labels / project_task_types を
/// 空の IN で問い合わせない（修正前は `1 = 2` の条件で毎回発行していた — 赤）。
#[tokio::test]
async fn task_responses_skip_empty_in_queries() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);
    let task = create_task(&app, &base, status_id, "素のタスク", None).await;
    let task_id = task["id"].as_str().expect("id");

    for path in [base.clone(), format!("{base}/{task_id}")] {
        app.clear_sql_log();
        let res = app.get_with_session(&path).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        let sql = app.sql_since_clear();
        assert!(
            !sql.iter()
                .any(|s| s.contains(r#"FROM "labels""#)
                    || s.contains(r#"FROM "project_task_types""#)),
            "空の IN を出さない（{path}）: {sql:#?}"
        );
        assert!(
            sql.iter().any(|s| s.contains(r#"FROM "task_labels""#)),
            "ラベル付けの取得は残る（{path}）"
        );
    }
}

/// TASK-861: i64 を越える `offset` は 400 にする（修正前は DB へ渡すところで panic し、応答が返らない）。
#[tokio::test]
async fn task_list_rejects_offset_beyond_i64() {
    let mut app = TestApp::new().await;
    let (_user, tp) = setup_project(&mut app).await;
    let status_id = create_status(&app, &tp).await;
    let base = tasks_base(&tp);
    create_task(&app, &base, status_id, "飛ばされるタスク", None).await;

    // 対照: i64 の上限ちょうどは受け付け、空のページを返す
    let res = app
        .get_with_session(&format!("{base}?offset=9223372036854775807"))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("tasks json");
    assert!(task_ids(&body).is_empty());
    assert_eq!(body["total"], 1);

    let res = app
        .get_with_session(&format!("{base}?offset=9223372036854775808"))
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}
