// POST /v1/tenants/{t}/projects/{p}/tasks/bulk-create の統合テスト（TASK-480）。
// 受け入れ条件:
// - 2 件作成 → 201、seq_id が連番、tasks が入力順、task_activities の task_created が 2 件、
//   Webhook 1 本で webhook_deliveries が 2 行
// - 他人を担当にした要素で notifications が作られる
// - プロジェクトメンバー → 201 / 非メンバー → 403
// - read:task だけの PAT → 403
// - 100 件 → 201、101 件 → 400、0 件 → 400
// - 2 件目の status_id が他プロジェクト → 400 で本文に tasks[1]、1 件目も作られない（全件ロールバック）
// - 2 件目で soft_deadline >= hard_deadline → 400
// - 同時実行: 一括作成中に単体作成を走らせて両方成功し seq_id が重複しない

use crate::common::{TestApp, TestTenantProject, TestUser};
use axum::http::StatusCode;
use entity::scopes::Scope;
use entity::{notifications, task_activities, tasks, webhook_deliveries};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::{Value, json};
use uuid::Uuid;

struct Fx {
    app: TestApp,
    tp: TestTenantProject,
    owner: TestUser,
    status_id: String,
    base: String,
}

async fn setup() -> Fx {
    let mut app = TestApp::new_with_webhook_loopback(true).await;
    let owner = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;
    let status_id = crate::common::create_status(&app, &tp, "Todo", false)
        .await
        .to_string();
    let base = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );
    Fx {
        app,
        tp,
        owner,
        status_id,
        base,
    }
}

fn items(status_id: &str, n: usize) -> Vec<Value> {
    (0..n)
        .map(|i| json!({"title": format!("bulk {i}"), "status_id": status_id}))
        .collect()
}

async fn count_tasks(fx: &Fx) -> u64 {
    tasks::Entity::find()
        .filter(tasks::Column::ProjectId.eq(fx.tp.project_id))
        .count(&fx.app.state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn creates_in_order_with_activities_and_webhooks() {
    let fx = setup().await;
    let hook = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/webhooks",
                fx.tp.tenant_id, fx.tp.project_id
            ),
            json!({"url": "https://203.0.113.10/api/webhooks/1/x", "secret": "0123456789abcdef-secret",
                   "events": ["task.created"], "format": "json"}),
        )
        .await;
    assert_eq!(hook.status(), StatusCode::CREATED);
    let hook: Value = hook.json().await.unwrap();
    let hook_id: Uuid = hook["id"].as_str().unwrap().parse().unwrap();

    let res = fx
        .app
        .post_json_with_session(
            &format!("{}/bulk-create", fx.base),
            json!({"tasks": items(&fx.status_id, 2)}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let body: Value = res.json().await.unwrap();
    let ts = body["tasks"].as_array().unwrap();
    assert_eq!(ts.len(), 2);
    assert_eq!(ts[0]["title"], "bulk 0");
    assert_eq!(ts[1]["title"], "bulk 1");
    assert_eq!(
        ts[1]["seq_id"].as_i64().unwrap(),
        ts[0]["seq_id"].as_i64().unwrap() + 1
    );

    let ids: Vec<Uuid> = ts
        .iter()
        .map(|t| t["id"].as_str().unwrap().parse().unwrap())
        .collect();
    let acts = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.is_in(ids))
        .filter(task_activities::Column::EventType.eq("task_created"))
        .count(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(acts, 2);
    let deliveries = webhook_deliveries::Entity::find()
        .filter(webhook_deliveries::Column::WebhookId.eq(hook_id))
        .filter(webhook_deliveries::Column::Event.eq("task.created"))
        .count(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(deliveries, 2);
}

#[tokio::test]
async fn assigning_someone_else_creates_notifications() {
    let fx = setup().await;
    let other = fx.app.insert_user_default().await;
    crate::common::ensure_tenant_member_for_project(&fx.app.state.db, fx.tp.project_id, other.id)
        .await;
    let added = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/members",
                fx.tp.tenant_id, fx.tp.project_id
            ),
            json!({"user_id": other.id, "role": "Member"}),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    let res = fx
        .app
        .post_json_with_session(
            &format!("{}/bulk-create", fx.base),
            json!({"tasks": [
                {"title": "a", "status_id": fx.status_id, "assignees": [{"user_id": other.id, "role": "assignee"}]},
                {"title": "b", "status_id": fx.status_id}
            ]}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let n = notifications::Entity::find()
        .filter(notifications::Column::UserId.eq(other.id))
        .count(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn member_allowed_outsider_forbidden_and_scope_enforced() {
    let mut fx = setup().await;
    let member = fx.app.insert_user_default().await;
    crate::common::ensure_tenant_member_for_project(&fx.app.state.db, fx.tp.project_id, member.id)
        .await;
    let added = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/members",
                fx.tp.tenant_id, fx.tp.project_id
            ),
            json!({"user_id": member.id, "role": "Member"}),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    let outsider = fx.app.insert_user_default().await;
    let url = format!("{}/bulk-create", fx.base);
    let body = json!({"tasks": items(&fx.status_id, 1)});

    fx.app.reset_session_client();
    fx.app
        .login_session_no_content(&member.email, &member.password)
        .await;
    assert_eq!(
        fx.app
            .post_json_with_session(&url, body.clone())
            .await
            .status(),
        StatusCode::CREATED
    );

    fx.app.reset_session_client();
    fx.app
        .login_session_no_content(&outsider.email, &outsider.password)
        .await;
    let before = count_tasks(&fx).await;
    assert_eq!(
        fx.app
            .post_json_with_session(&url, body.clone())
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(count_tasks(&fx).await, before);

    let read_only = fx
        .app
        .insert_pat(fx.owner.id, fx.tp.tenant_id, vec![Scope::ReadTask], None)
        .await;
    assert_eq!(
        fx.app
            .post_json_with_bearer(&url, body.clone(), &read_only)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let write = fx
        .app
        .insert_pat(fx.owner.id, fx.tp.tenant_id, vec![Scope::WriteTask], None)
        .await;
    assert_eq!(
        fx.app
            .post_json_with_bearer(&url, body, &write)
            .await
            .status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn size_limits() {
    let fx = setup().await;
    let url = format!("{}/bulk-create", fx.base);
    let started = std::time::Instant::now();
    let r = fx
        .app
        .post_json_with_session(&url, json!({"tasks": items(&fx.status_id, 100)}))
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["tasks"].as_array().unwrap().len(), 100);
    eprintln!("bulk-create 100 items took {:?}", started.elapsed());
    for n in [101, 0] {
        let before = count_tasks(&fx).await;
        let r = fx
            .app
            .post_json_with_session(&url, json!({"tasks": items(&fx.status_id, n)}))
            .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "n={n}");
        assert_eq!(count_tasks(&fx).await, before);
    }
}

#[tokio::test]
async fn failure_rolls_back_everything_and_names_the_index() {
    let fx = setup().await;
    let url = format!("{}/bulk-create", fx.base);
    let other_project = crate::common::insert_extra_project(&fx.app, fx.tp.tenant_id).await;
    let other_tp = TestTenantProject {
        tenant_id: fx.tp.tenant_id,
        project_id: other_project,
    };
    let foreign_status = crate::common::create_status(&fx.app, &other_tp, "Todo", false).await;

    let before = count_tasks(&fx).await;
    let r = fx
        .app
        .post_json_with_session(
            &url,
            json!({"tasks": [
                {"title": "ok", "status_id": fx.status_id},
                {"title": "bad", "status_id": foreign_status}
            ]}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let text = r.text().await.unwrap();
    assert!(text.contains("tasks[1]"), "body: {text}");
    assert_eq!(count_tasks(&fx).await, before, "1 件目も作られない");

    let r = fx
        .app
        .post_json_with_session(
            &url,
            json!({"tasks": [
                {"title": "ok", "status_id": fx.status_id},
                {"title": "bad", "status_id": fx.status_id,
                 "soft_deadline": "2026-12-02T00:00:00Z", "hard_deadline": "2026-12-01T00:00:00Z"}
            ]}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let text = r.text().await.unwrap();
    assert!(text.contains("tasks[1]"), "body: {text}");
    assert_eq!(count_tasks(&fx).await, before);
}

/// 一括作成（カウンター → sprint）と単体作成を sprint 付きで同時に流してもデッドロックせず、
/// seq_id が重複しない。
#[tokio::test]
async fn concurrent_with_single_create_has_unique_seq_ids() {
    let fx = setup().await;
    let path = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    );
    let r = fx
        .app
        .post_json_with_session(
            &format!("{path}/sprints"),
            json!({"name":"planning","goal":"test","start_date":"2026-09-01","end_date":"2026-09-14"}),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let sprint: Value = r.json().await.unwrap();
    let sprint_id = sprint["id"].as_str().unwrap().to_string();
    let r = fx
        .app
        .post_json_with_session(&format!("{path}/sprints/{sprint_id}/start"), json!({}))
        .await;
    assert_eq!(r.status(), StatusCode::OK);

    let mut handles = Vec::new();
    for round in 0..4 {
        let client = fx.app.session_client();
        let base = format!("{}{}", fx.app.base_url(), fx.base);
        let status_id = fx.status_id.clone();
        let sid = sprint_id.clone();
        handles.push(tokio::spawn(async move {
            let tasks: Vec<Value> = (0..5)
                .map(|i| json!({"title": format!("b{round}-{i}"), "status_id": status_id, "sprint_id": sid}))
                .collect();
            let r = client
                .post(format!("{base}/bulk-create"))
                .json(&json!({ "tasks": tasks }))
                .send()
                .await
                .unwrap();
            (r.status(), r.json::<Value>().await.unwrap())
        }));
        let client = fx.app.session_client();
        let base = format!("{}{}", fx.app.base_url(), fx.base);
        let status_id = fx.status_id.clone();
        let sid = sprint_id.clone();
        handles.push(tokio::spawn(async move {
            let r = client
                .post(&base)
                .json(&json!({"title": format!("s{round}"), "status_id": status_id, "sprint_id": sid}))
                .send()
                .await
                .unwrap();
            (r.status(), json!({"tasks": [r.json::<Value>().await.unwrap()]}))
        }));
    }
    let mut seqs = Vec::new();
    for h in handles {
        let (status, body) = tokio::time::timeout(std::time::Duration::from_secs(30), h)
            .await
            .expect("deadlock?")
            .unwrap();
        assert_eq!(status, StatusCode::CREATED, "{body}");
        for t in body["tasks"].as_array().unwrap() {
            seqs.push(t["seq_id"].as_i64().unwrap());
        }
    }
    let total = seqs.len();
    assert_eq!(total, 24);
    seqs.sort();
    seqs.dedup();
    assert_eq!(seqs.len(), total, "seq_id が重複した");
}

/// sprint を [B, A]（UUID は A < B）の順で含む一括作成と、A を完了して未完了を B へ移す
/// 処理を同時に流しても、どちらも 5xx（デッドロック）にならない。
#[tokio::test]
async fn bulk_create_does_not_deadlock_with_sprint_complete() {
    let fx = setup().await;
    let path = format!(
        "/v1/tenants/{}/projects/{}",
        fx.tp.tenant_id, fx.tp.project_id
    );

    for round in 0..8 {
        let mut ids = Vec::new();
        for n in 0..2 {
            let r = fx
                .app
                .post_json_with_session(
                    &format!("{path}/sprints"),
                    json!({"name": format!("r{round}-{n}"), "start_date": "2026-09-01", "end_date": "2026-09-14"}),
                )
                .await;
            assert_eq!(r.status(), StatusCode::CREATED);
            let v: Value = r.json().await.unwrap();
            ids.push(v["id"].as_str().unwrap().to_string());
        }
        ids.sort();
        let (a, b) = (ids[0].clone(), ids[1].clone());
        let r = fx
            .app
            .post_json_with_session(&format!("{path}/sprints/{a}/start"), json!({}))
            .await;
        assert_eq!(r.status(), StatusCode::OK);

        let bulk_client = fx.app.session_client();
        let bulk_url = format!("{}{}/bulk-create", fx.app.base_url(), fx.base);
        let tasks: Vec<Value> = [&b, &a]
            .iter()
            .map(|sid| json!({"title": "x", "status_id": fx.status_id, "sprint_id": sid}))
            .collect();
        let complete_client = fx.app.session_client();
        let complete_url = format!("{}{}/sprints/{a}/complete", fx.app.base_url(), path);
        let bulk = tokio::spawn(async move {
            bulk_client
                .post(bulk_url)
                .json(&json!({ "tasks": tasks }))
                .send()
                .await
                .unwrap()
                .status()
        });
        let complete = tokio::spawn(async move {
            complete_client
                .post(complete_url)
                .json(&json!({"move_incomplete_to_sprint_id": b}))
                .send()
                .await
                .unwrap()
                .status()
        });
        for h in [bulk, complete] {
            let status = tokio::time::timeout(std::time::Duration::from_secs(30), h)
                .await
                .expect("deadlock?")
                .unwrap();
            assert!(!status.is_server_error(), "round {round}: {status}");
        }
    }
}

/// 作った後に、各タスクの詳細を組み立てるための読み取りが、件数に比例して増えない（TASK-623）。
/// 説明文に利用者の印を入れ、メンション・カスタムフィールド・リアクション・添付・担当などの
/// 読み取りが全て走る形で、1 件と 20 件の SQL を比べる。
#[tokio::test]
async fn bulk_create_response_reads_do_not_grow_with_the_task_count() {
    let fx = setup().await;
    let url = format!("{}/bulk-create", fx.base);
    let mention = format!("<@{}>", fx.owner.id);
    let make = |n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| {
                json!({
                    "title": format!("bulk {i}"),
                    "status_id": fx.status_id,
                    "description": format!("{mention} 説明 {i}"),
                })
            })
            .collect()
    };
    let mut seen = Vec::new();
    for n in [1_usize, 20] {
        fx.app.clear_sql_log();
        let res = fx
            .app
            .post_json_with_session(&url, json!({"tasks": make(n)}))
            .await;
        assert_eq!(res.status(), StatusCode::CREATED, "n={n}");
        let body: Value = res.json().await.unwrap();
        let created = body["tasks"].as_array().unwrap();
        assert_eq!(created.len(), n);
        // 応答の形と並びは 1 件ずつ組んだ時と同じ: 入力順で、各タスクが自分の説明文の印だけを持つ
        for (i, task) in created.iter().enumerate() {
            assert_eq!(task["title"], format!("bulk {i}"), "n={n} i={i}");
            assert_eq!(
                task["description"],
                format!("{mention} 説明 {i}"),
                "n={n} i={i}"
            );
            let mentions = task["mentions"].as_object().unwrap();
            assert_eq!(mentions.len(), 1, "n={n} i={i}");
            assert!(
                mentions.contains_key(&fx.owner.id.to_string()),
                "n={n} i={i}"
            );
            assert_eq!(task["reactions"], json!([]), "n={n} i={i}");
            assert_eq!(task["attachments"], json!([]), "n={n} i={i}");
        }
        let sql = fx.app.sql_since_clear();
        let last_write = sql
            .iter()
            .rposition(|s| !s.trim_start().to_ascii_uppercase().starts_with("SELECT"))
            .map_or(0, |i| i + 1);
        let reads_after_write = sql.len() - last_write;
        let by_table = |table: &str| {
            sql.iter()
                .filter(|s| s.contains(&format!(r#"FROM "{table}""#)))
                .count()
        };
        eprintln!(
            "TASK-623 n={n}: total={} reads_after_last_write={reads_after_write} \
             custom_fields={} cf_values={} reactions={} attachments={} users={}",
            sql.len(),
            by_table("project_custom_fields"),
            by_table("task_custom_field_values"),
            by_table("reactions"),
            by_table("task_attachments"),
            by_table("users"),
        );
        seen.push((
            reads_after_write,
            by_table("project_custom_fields"),
            by_table("task_custom_field_values"),
            by_table("reactions"),
            by_table("task_attachments"),
        ));
    }
    assert_eq!(
        seen[0], seen[1],
        "作成後の詳細の読み取りが件数で増えている (1 件, 20 件): {seen:?}"
    );
}

/// 単体・一括作成の assignees で空の role を入口で 400 にし、重複はタスクごとに初出を採用する（TASK-815）。
#[tokio::test]
async fn create_and_bulk_create_validate_assignee_roles_and_deduplicate_per_task() {
    let fx = setup().await;
    let bulk_url = format!("{}/bulk-create", fx.base);
    let before = count_tasks(&fx).await;

    // 単体作成: 空の role は 400 で作成されない
    let single_empty = fx
        .app
        .post_json_with_session(
            &fx.base,
            json!({
                "title": "single empty role",
                "status_id": fx.status_id,
                "assignees": [{ "user_id": fx.owner.id, "role": "" }],
            }),
        )
        .await;
    assert_eq!(single_empty.status(), StatusCode::BAD_REQUEST);
    let single_text = single_empty.text().await.unwrap();
    assert!(
        single_text.contains("assignees[0]") && single_text.contains("role"),
        "single body: {single_text}"
    );
    assert_eq!(count_tasks(&fx).await, before);

    // 一括作成: 先頭タスクは正常、次のタスクで同一利用者の後続重複だけ空の role → 全件 400 で作成されない
    let bulk_empty = fx
        .app
        .post_json_with_session(
            &bulk_url,
            json!({
                "tasks": [
                    items(&fx.status_id, 1)[0].clone(),
                    {
                        "title": "second with empty duplicate role",
                        "status_id": fx.status_id,
                        "assignees": [
                            { "user_id": fx.owner.id, "role": "a" },
                            { "user_id": fx.owner.id, "role": "" },
                        ],
                    },
                ],
            }),
        )
        .await;
    assert_eq!(bulk_empty.status(), StatusCode::BAD_REQUEST);
    let bulk_text = bulk_empty.text().await.unwrap();
    assert!(
        bulk_text.contains("tasks[1]")
            && bulk_text.contains("assignees[1]")
            && bulk_text.contains("role"),
        "bulk body: {bulk_text}"
    );
    assert_eq!(count_tasks(&fx).await, before);

    // 一括作成: 同じ利用者が 2 タスクに登場し、それぞれ別の先頭 role（1 文字含む）と重複を持つ → 201、各タスクで初出のみ採用
    let ok = fx
        .app
        .post_json_with_session(
            &bulk_url,
            json!({
                "tasks": [
                    {
                        "title": "first",
                        "status_id": fx.status_id,
                        "assignees": [
                            { "user_id": fx.owner.id, "role": "a" },
                            { "user_id": fx.owner.id, "role": "reviewer" },
                        ],
                    },
                    {
                        "title": "second",
                        "status_id": fx.status_id,
                        "assignees": [
                            { "user_id": fx.owner.id, "role": "reviewer" },
                            { "user_id": fx.owner.id, "role": "primary" },
                        ],
                    },
                ],
            }),
        )
        .await;
    assert_eq!(ok.status(), StatusCode::CREATED);
    let body: Value = ok.json().await.unwrap();
    let created = body["tasks"].as_array().unwrap();
    assert_eq!(created.len(), 2);
    for (i, expected_role) in [(0, "a"), (1, "reviewer")] {
        let assignees = created[i]["assignees"].as_array().unwrap();
        assert_eq!(assignees.len(), 1, "task {i}");
        assert_eq!(
            assignees[0]["user"]["id"],
            fx.owner.id.to_string(),
            "task {i}"
        );
        assert_eq!(assignees[0]["role"], expected_role, "task {i}");
    }
}
