use crate::common::{TestApp, json_body};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use entity::{projects, scopes::Scope, task_activities, tasks};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, PaginatorTrait,
    QueryFilter, Statement, TransactionTrait, prelude::Uuid,
};
use serde_json::Value;

// アクティビティ一覧のページングの統合テスト。
//
// 履歴は操作のたびに増えるので、全件返すと長く使われたタスクほど
// DB・レスポンス・描画のコストが上限なく伸びる。既定で先頭だけ返し、
// `limit` / `cursor` で段階的に取れることを固定する。
//
// 継ぎ目に offset を使わないのは、履歴が積まれている最中にページを継ぐと
// 境界がずれ、同じ行が 2 度出たり抜けたりするため。

/// 次のページの鍵。取り切っていれば `None`。
fn next_cursor(body: &Value) -> Option<String> {
    body["next_cursor"].as_str().map(|s| s.to_string())
}

fn ids(body: &Value) -> Vec<String> {
    body["activities"]
        .as_array()
        .expect("activities array")
        .iter()
        .map(|a| a["id"].as_str().expect("id").to_string())
        .collect()
}

/// タスク作成には既定ステータスが要る。作ってその id を返す。
async fn create_default_status(app: &TestApp, tenant_id: Uuid, project_id: Uuid) -> String {
    let status_path = format!("/v1/tenants/{tenant_id}/projects/{project_id}/statuses");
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
    json_body(status).await["id"]
        .as_str()
        .expect("status id")
        .to_string()
}

/// 履歴を `count` 件積む。API 経由だと 1 件ごとに操作が要るので直接入れる。
async fn seed_activities(
    app: &TestApp,
    task_id: Uuid,
    user_id: Uuid,
    count: usize,
    base: DateTime<Utc>,
) {
    let rows: Vec<task_activities::ActiveModel> = (0..count)
        .map(|i| task_activities::ActiveModel {
            id: Set(Uuid::new_v4()),
            task_id: Set(task_id),
            user_id: Set(Some(user_id)),
            event_type: Set("status_changed".into()),
            dedupe_key: Set(None),
            payload: Set(serde_json::json!({ "to": format!("状態 {i}") })),
            // 並びは created_at の降順なので、i が大きいほど新しくする
            created_at: Set((base + Duration::seconds(i as i64)).into()),
        })
        .collect();
    task_activities::Entity::insert_many(rows)
        .exec(&app.state.db)
        .await
        .expect("seed activities");
}

/// 履歴を `count` 件、**すべて同じ `created_at`** で積む。
///
/// 実際の履歴は同一トランザクションの連続操作で同時刻になりうる。並び順に
/// タイブレーカーが無いと、同時刻の行がページ境界に来た時点で重複・欠落が出る。
async fn seed_activities_at_same_instant(
    app: &TestApp,
    task_id: Uuid,
    user_id: Uuid,
    count: usize,
) {
    let at = Utc::now();
    let rows: Vec<task_activities::ActiveModel> = (0..count)
        .map(|i| task_activities::ActiveModel {
            id: Set(Uuid::new_v4()),
            task_id: Set(task_id),
            user_id: Set(Some(user_id)),
            event_type: Set("status_changed".into()),
            dedupe_key: Set(None),
            payload: Set(serde_json::json!({ "to": format!("同時刻 {i}") })),
            created_at: Set(at.into()),
        })
        .collect();
    task_activities::Entity::insert_many(rows)
        .exec(&app.state.db)
        .await
        .expect("seed activities");
}

/// 同時刻の履歴がページ境界をまたいでも、重複も欠落もしない。
#[tokio::test]
async fn activities_paging_is_stable_when_timestamps_tie() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;

    let status_id = create_default_status(&app, tp.tenant_id, tp.project_id).await;
    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({ "title": "同時刻の履歴", "status_id": status_id }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let task_id = json_body(created).await["id"]
        .as_str()
        .expect("task id")
        .to_string();
    let task_uuid = Uuid::parse_str(&task_id).expect("uuid");

    // 既定の 1 ページ（20 件）を越える件数を同一時刻で積み、境界に同時刻を必ず置く
    let seeded = 47;
    seed_activities_at_same_instant(&app, task_uuid, owner.id, seeded).await;

    let activities_path = format!("{tasks_path}/{task_id}/activities");
    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let url = match &cursor {
            Some(c) => format!("{activities_path}?limit=20&cursor={c}"),
            None => format!("{activities_path}?limit=20"),
        };
        let page = app.get_with_session(&url).await;
        assert_eq!(page.status(), StatusCode::OK);
        let body = json_body(page).await;
        seen.extend(ids(&body));
        match next_cursor(&body) {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }

    // タスク作成の 1 件を含む総数と一致し、同じ行を 2 回返していない
    let expected_total = seeded + 1;
    assert_eq!(
        seen.len(),
        expected_total,
        "ページを跨いで欠落・重複している: {} 件しか取れていない",
        seen.len()
    );
    let unique: std::collections::HashSet<&String> = seen.iter().collect();
    assert_eq!(unique.len(), expected_total, "同じ行が複数ページに出ている");
}

#[tokio::test]
async fn activities_are_paged_and_capped() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;

    let status_id = create_default_status(&app, tp.tenant_id, tp.project_id).await;
    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({ "title": "履歴の多いタスク", "status_id": status_id }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_body = json_body(created).await;
    let task_id = created_body["id"].as_str().expect("task id").to_string();
    let task_uuid = Uuid::parse_str(&task_id).expect("uuid");

    // 既定（20 件）と上限（100 件）の両方を越える件数にする。
    // 境界ちょうどだと「境界で切れるバグ」をテストが隠す
    let seeded = 137;
    seed_activities(&app, task_uuid, owner.id, seeded, Utc::now()).await;

    let activities_path = format!("{tasks_path}/{task_id}/activities");

    // 既定は先頭 20 件。total は絞り込み前の総数（タスク作成の 1 件を含む）
    let first = app.get_with_session(&activities_path).await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_body = json_body(first).await;
    let first_ids = ids(&first_body);
    assert_eq!(first_ids.len(), 20, "既定は先頭 20 件だけ返す");
    let total = first_body["total"].as_u64().expect("total");
    assert_eq!(
        total,
        seeded as u64 + 1,
        "total は返した件数ではなく総数（作成の 1 件を含む）"
    );

    // cursor で続きが取れて、先頭のページと重ならない
    let cursor = next_cursor(&first_body).expect("続きがあるので next_cursor が返る");
    let second = app
        .get_with_session(&format!("{activities_path}?cursor={cursor}"))
        .await;
    assert_eq!(second.status(), StatusCode::OK);
    let second_body = json_body(second).await;
    let second_ids = ids(&second_body);
    assert_eq!(second_ids.len(), 20);
    assert!(
        second_ids.iter().all(|id| !first_ids.contains(id)),
        "続きのページが先頭と重複しない"
    );
    assert_eq!(second_body["total"].as_u64().expect("total"), total);

    // limit は上限で切る。上限を越える指定でもエラーにはしない
    let over = app
        .get_with_session(&format!("{activities_path}?limit=500"))
        .await;
    assert_eq!(over.status(), StatusCode::OK);
    assert_eq!(
        ids(&json_body(over).await).len(),
        100,
        "limit は 100 で切る"
    );

    // 末尾は残り件数だけ返り、そこで next_cursor が消える
    let head = app
        .get_with_session(&format!("{activities_path}?limit=100"))
        .await;
    let head_body = json_body(head).await;
    let head_cursor = next_cursor(&head_body).expect("まだ残っている");
    let tail = app
        .get_with_session(&format!("{activities_path}?limit=100&cursor={head_cursor}"))
        .await;
    assert_eq!(tail.status(), StatusCode::OK);
    let tail_body = json_body(tail).await;
    assert_eq!(ids(&tail_body).len(), (total - 100) as usize);
    assert_eq!(
        next_cursor(&tail_body),
        None,
        "取り切ったら next_cursor は返さない"
    );
    assert_eq!(tail_body["total"].as_u64().expect("total"), total);
}

/// 読んでいる最中に履歴が積まれても、続きのページが重複も欠落もしない。
///
/// offset で継いでいたときは、1 ページ目を読んだ後に履歴が n 件積まれると
/// 2 ページ目の境界が n 件ぶん後ろへずれ、境界の行が二重に出ていた。
/// カーソルは並び順のキーそのものを持つので、前に積まれても位置が動かない。
#[tokio::test]
async fn activities_paging_is_not_shifted_by_rows_added_while_reading() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;

    let status_id = create_default_status(&app, tp.tenant_id, tp.project_id).await;
    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({ "title": "読んでいる最中に増える", "status_id": status_id }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let task_id = json_body(created).await["id"]
        .as_str()
        .expect("task id")
        .to_string();
    let task_uuid = Uuid::parse_str(&task_id).expect("uuid");

    // 1 ページ（20 件）では収まらない件数を積む。タスク作成の 1 件と合わせて 46 件
    let seeded = 45;
    let seed_base = Utc::now();
    seed_activities(&app, task_uuid, owner.id, seeded, seed_base).await;

    let activities_path = format!("{tasks_path}/{task_id}/activities");
    let first = app
        .get_with_session(&format!("{activities_path}?limit=20"))
        .await;
    assert_eq!(first.status(), StatusCode::OK);
    let first_body = json_body(first).await;
    let first_ids = ids(&first_body);
    assert_eq!(first_ids.len(), 20);
    let cursor = next_cursor(&first_body).expect("まだ残っている");

    // 1 ページ目を読んだ後に、別の操作で新しい履歴が積まれる。
    // 並びは新しい順なので、これは読み終えた側（先頭）に入る。
    // ページサイズ（20）より多く積んで、ずれが 1 ページぶんを越えても崩れないことを見る
    let added = 23;
    // 追加分は最初のページより確実に新しい側へ置く。helper 内で毎回 now() を
    // 取り直すと、初回 seed の未来方向の行より古い追加行が混ざってしまう。
    seed_activities(
        &app,
        task_uuid,
        owner.id,
        added,
        seed_base + Duration::seconds(seeded as i64 + 1),
    )
    .await;

    // カーソルで残りを読み切る
    let mut seen = first_ids.clone();
    let mut cursor = Some(cursor);
    while let Some(c) = cursor {
        let page = app
            .get_with_session(&format!("{activities_path}?limit=20&cursor={c}"))
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let body = json_body(page).await;
        seen.extend(ids(&body));
        cursor = next_cursor(&body);
    }

    let unique: std::collections::HashSet<&String> = seen.iter().collect();
    assert_eq!(
        unique.len(),
        seen.len(),
        "後から積まれた分だけ境界がずれて同じ行が 2 度出ている"
    );
    // 1 ページ目より古い行は 1 件も飛ばずに出る。後から積まれた分は
    // 読み終えた側に入るので、この読み方では出てこない
    assert_eq!(
        seen.len(),
        seeded + 1,
        "読み始めた時点の履歴を取りこぼしている"
    );
}

/// 型（`payload::task_activities::ActivityEvent`）に合わない行も、保存されたまま返る。
///
/// 古い版が積んだ行は欄が欠けていたり余分だったりし、新しい版の種別も知らない。
/// 1 行でも読み直しに失敗して 500 になると、そのタスクの履歴が丸ごと見えなくなる。
#[tokio::test]
async fn rows_outside_the_typed_shape_are_returned_as_stored() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;

    let status_id = create_default_status(&app, tp.tenant_id, tp.project_id).await;
    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({ "title": "型に合わない履歴", "status_id": status_id }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let task_id = json_body(created).await["id"]
        .as_str()
        .expect("task id")
        .to_string();
    let task_uuid = Uuid::parse_str(&task_id).expect("uuid");

    // 新しい順。未知の種別、欄の欠けた既知の種別、余分な欄を持つ既知の種別
    let stored = [
        ("brand_new", serde_json::json!({ "anything": [1, null] })),
        ("status_changed", serde_json::json!({})),
        (
            "priority_changed",
            serde_json::json!({ "from": "low", "to": "high", "legacy": true }),
        ),
    ];
    // タスク作成の履歴より新しくする（ダッシュボードは新しい 3 件だけを返す）
    let base = Utc::now() + Duration::minutes(1);
    task_activities::Entity::insert_many(stored.iter().enumerate().map(
        |(i, (event_type, payload))| task_activities::ActiveModel {
            id: Set(Uuid::new_v4()),
            task_id: Set(task_uuid),
            user_id: Set(Some(owner.id)),
            event_type: Set((*event_type).into()),
            dedupe_key: Set(None),
            payload: Set(payload.clone()),
            created_at: Set((base - Duration::seconds(i as i64)).into()),
        },
    ))
    .exec(&app.state.db)
    .await
    .expect("insert activities");

    let expected: Vec<(String, Value)> = stored
        .iter()
        .map(|(event_type, payload)| ((*event_type).into(), payload.clone()))
        .collect();
    for path in [
        format!("{tasks_path}/{task_id}/activities?limit=3"),
        format!("/v1/tenants/{}/users/me/dashboard", tp.tenant_id),
    ] {
        let response = app.get_with_session(&path).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = json_body(response).await;
        let actual: Vec<(String, Value)> = body["activities"]
            .as_array()
            .expect("activities array")
            .iter()
            .map(|item| {
                // ダッシュボードは 1 件を `activity` に包む
                let item = item.get("activity").unwrap_or(item);
                (
                    item["event_type"].as_str().expect("event_type").into(),
                    item["payload"].clone(),
                )
            })
            .collect();
        assert_eq!(actual, expected, "{path}");
    }
}

/// 試験用のタスクを 1 件作り、タスクの API のパスとタスク ID を返す。
async fn setup_archive_task() -> (TestApp, String, Uuid) {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let status_id = create_default_status(&app, tp.tenant_id, tp.project_id).await;
    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );
    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({ "title": "アーカイブ", "status_id": status_id }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let task_id = json_body(created).await["id"]
        .as_str()
        .expect("task id")
        .parse()
        .expect("uuid");
    (app, format!("{tasks_path}/{task_id}"), task_id)
}

/// 指定した種別の履歴の行数。
async fn count_activities(app: &TestApp, task_id: Uuid, event_type: &str) -> u64 {
    task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(task_id))
        .filter(task_activities::Column::EventType.eq(event_type))
        .count(&app.state.db)
        .await
        .expect("count activities")
}

async fn post_status(app: &TestApp, path: &str) -> (StatusCode, Value) {
    let res = app
        .post_json_with_session(path, serde_json::json!({}))
        .await;
    let status = res.status();
    (status, res.json().await.unwrap_or(Value::Null))
}

/// タスク行を `FOR UPDATE` で持つトランザクションと、その接続の pid。
async fn hold_task_row(app: &TestApp, task_id: Uuid) -> (sea_orm::DatabaseTransaction, i32) {
    let blocker = app.state.db.begin().await.unwrap();
    blocker
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT id FROM tasks WHERE id = $1 FOR UPDATE",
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
    (blocker, pid)
}

/// `pid` の接続を待っている要求が `n` 本になるまで待つ。
async fn wait_blocked(app: &TestApp, pid: i32, n: i64) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let row = app
                .state
                .db
                .query_one_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    // 2 本目は 1 本目の後ろに並ぶので、間接に待つ接続も数える
                    "WITH RECURSIVE blocked(pid) AS ( \
                         SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) \
                         UNION \
                         SELECT a.pid FROM pg_stat_activity a \
                         JOIN blocked b ON b.pid = ANY(pg_blocking_pids(a.pid)) \
                     ) SELECT count(*)::bigint AS n FROM blocked",
                    [pid.into()],
                ))
                .await
                .unwrap()
                .unwrap();
            if row.try_get::<i64>("", "n").unwrap() >= n {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("requests blocked on task row");
}

fn spawn_post(app: &TestApp, path: &str) -> tokio::task::JoinHandle<reqwest::Response> {
    let client = app.session_client();
    let url = format!("{}{path}", app.base_url());
    tokio::spawn(async move {
        client
            .post(url)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap()
    })
}

/// 同じ状態へのアーカイブ・解除は 200 で、履歴も `updated_at` も変えない。
#[tokio::test]
async fn archiving_to_the_same_state_writes_nothing() {
    let (app, task_path, task_id) = setup_archive_task().await;
    let archive = format!("{task_path}/archive");
    let unarchive = format!("{task_path}/unarchive");

    let (status, first) = post_status(&app, &archive).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["is_archived"], true);
    let (status, second) = post_status(&app, &archive).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["is_archived"], true);
    assert_eq!(second["updated_at"], first["updated_at"]);
    assert_eq!(count_activities(&app, task_id, "archived").await, 1);

    let (status, first) = post_status(&app, &unarchive).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["is_archived"], false);
    let (status, second) = post_status(&app, &unarchive).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["is_archived"], false);
    assert_eq!(second["updated_at"], first["updated_at"]);
    assert_eq!(count_activities(&app, task_id, "unarchived").await, 1);
}

/// 対照: 状態が変わるたびに履歴が 1 行ずつ増える。
#[tokio::test]
async fn archiving_back_and_forth_records_each_change() {
    let (app, task_path, task_id) = setup_archive_task().await;
    for action in ["archive", "unarchive", "archive"] {
        let (status, _) = post_status(&app, &format!("{task_path}/{action}")).await;
        assert_eq!(status, StatusCode::OK);
    }
    assert_eq!(count_activities(&app, task_id, "archived").await, 2);
    assert_eq!(count_activities(&app, task_id, "unarchived").await, 1);
}

/// 同時に 2 本のアーカイブが来ても、どちらも 200 で履歴は 1 行。
#[tokio::test]
async fn concurrent_archives_record_once() {
    let (app, task_path, task_id) = setup_archive_task().await;
    let archive = format!("{task_path}/archive");
    let (blocker, pid) = hold_task_row(&app, task_id).await;
    let first = spawn_post(&app, &archive);
    let second = spawn_post(&app, &archive);
    wait_blocked(&app, pid, 2).await;
    blocker.commit().await.unwrap();
    let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        (first.await.unwrap(), second.await.unwrap())
    })
    .await
    .unwrap();
    assert_eq!(a.status(), StatusCode::OK);
    assert_eq!(b.status(), StatusCode::OK);
    assert_eq!(count_activities(&app, task_id, "archived").await, 1);
}

/// 存在しないタスク・削除済みのタスク・待っている間に削除されたタスクは 404。
#[tokio::test]
async fn archiving_a_missing_or_deleted_task_is_not_found() {
    let (app, task_path, task_id) = setup_archive_task().await;
    let missing = task_path.replace(&task_id.to_string(), &Uuid::new_v4().to_string());
    let (status, _) = post_status(&app, &format!("{missing}/archive")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 読んだ後に削除される: 待っている間に削除を確定させる
    let (blocker, pid) = hold_task_row(&app, task_id).await;
    let pending = spawn_post(&app, &format!("{task_path}/archive"));
    wait_blocked(&app, pid, 1).await;
    blocker
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE tasks SET deleted_at = now() WHERE id = $1",
            [task_id.into()],
        ))
        .await
        .unwrap();
    blocker.commit().await.unwrap();
    let res = tokio::time::timeout(std::time::Duration::from_secs(10), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(count_activities(&app, task_id, "archived").await, 0);

    for action in ["archive", "unarchive"] {
        let (status, _) = post_status(&app, &format!("{task_path}/{action}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

/// 書き込みスコープの無い PAT はアーカイブも解除もできず、履歴も残らない。
#[tokio::test]
async fn archiving_requires_write_scope() {
    let (app, task_path, task_id) = setup_archive_task().await;
    let task = tasks::Entity::find_by_id(task_id)
        .one(&app.state.db)
        .await
        .expect("load task")
        .expect("task");
    let project = projects::Entity::find_by_id(task.project_id)
        .one(&app.state.db)
        .await
        .expect("load project")
        .expect("project");
    let reader = app
        .insert_pat(
            task.created_by,
            project.tenant_id,
            vec![Scope::ReadTask],
            None,
        )
        .await;
    for action in ["archive", "unarchive"] {
        let res = app
            .post_json_with_bearer(
                &format!("{task_path}/{action}"),
                serde_json::json!({}),
                &reader,
            )
            .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{action}");
    }
    assert_eq!(count_activities(&app, task_id, "archived").await, 0);
    assert_eq!(count_activities(&app, task_id, "unarchived").await, 0);

    // 対照: 書き込みスコープがあれば通る
    let writer = app
        .insert_pat(
            task.created_by,
            project.tenant_id,
            vec![Scope::WriteTask],
            None,
        )
        .await;
    let res = app
        .post_json_with_bearer(
            &format!("{task_path}/archive"),
            serde_json::json!({}),
            &writer,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(count_activities(&app, task_id, "archived").await, 1);
}
