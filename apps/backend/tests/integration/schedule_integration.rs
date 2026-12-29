//! schedule API の統合テスト。
//!
//! 山積み（docs/dev/features/tasks/12.workload.md）のために次を確かめる。
//! - 2 人の作業記録を持つタスクの `logged_minutes` が合計になる
//! - 記録の無いタスクの `logged_minutes` が 0 である
//! - 担当者でない人の記録も `logged_minutes` に含む

use std::collections::HashSet;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::common::{
    TestApp, TestTenantProject, TestUser, ensure_tenant_member_for_project, execute_sql,
    insert_extra_project,
};
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use entity::{
    milestones, project_statuses, scopes::Scope, sprints, task_assignees, task_relations, tasks,
    time_logs,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serde_json::Value;
use uuid::Uuid;

static SEQ: AtomicI32 = AtomicI32::new(1);

const RANGE: &str = "from=2026-10-12&to=2026-10-25";

fn d(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
}
fn at(day: u32) -> DateTime<Utc> {
    d(day).and_hms_opt(0, 0, 0).unwrap().and_utc()
}
fn url(tenant: Uuid, query: &str) -> String {
    format!("/v1/tenants/{tenant}/schedule?{query}")
}

fn relations_url(tenant: Uuid, query: &str) -> String {
    format!("/v1/tenants/{tenant}/schedule/relations?{query}")
}
async fn get(app: &TestApp, tenant: Uuid, query: &str) -> Value {
    let res = app.get_with_session(&url(tenant, query)).await;
    if res.status() != StatusCode::OK {
        panic!("schedule: {} {}", res.status(), res.text().await.unwrap());
    }
    res.json().await.unwrap()
}

async fn get_relations(app: &TestApp, tenant: Uuid, query: &str) -> Value {
    let res = app.get_with_session(&relations_url(tenant, query)).await;
    if res.status() != StatusCode::OK {
        panic!(
            "schedule relations: {} {}",
            res.status(),
            res.text().await.unwrap()
        );
    }
    res.json().await.unwrap()
}
async fn code(app: &TestApp, tenant: Uuid, query: &str) -> StatusCode {
    app.get_with_session(&url(tenant, query)).await.status()
}
fn ids(body: &Value) -> Vec<String> {
    body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect()
}
fn set(ids: &[Uuid]) -> HashSet<String> {
    ids.iter().map(Uuid::to_string).collect()
}
fn got(body: &Value) -> HashSet<String> {
    ids(body).into_iter().collect()
}
async fn status(app: &TestApp, project: Uuid, done: bool) -> Uuid {
    let id = Uuid::new_v4();
    crate::common::insert_status(
        &app.state.db,
        id,
        project,
        if done { "Done" } else { "Todo" },
        "#123456",
        if done { 1 } else { 0 },
        if done {
            project_statuses::StatusCategory::Done
        } else {
            project_statuses::StatusCategory::Todo
        },
        !done,
        done,
    )
    .await
    .unwrap();
    id
}
#[allow(clippy::too_many_arguments)]
async fn task(
    app: &TestApp,
    project: Uuid,
    status: Uuid,
    creator: Uuid,
    planned: Option<NaiveDate>,
    soft: Option<DateTime<Utc>>,
    hard: Option<DateTime<Utc>>,
) -> Uuid {
    let id = Uuid::new_v4();
    let now = Utc::now();
    tasks::ActiveModel {
        id: Set(id),
        project_id: Set(project),
        seq_id: Set(SEQ.fetch_add(1, Ordering::Relaxed)),
        title: Set("task".into()),
        description: Set(None),
        status_id: Set(status),
        priority: Set(tasks::TaskPriority::Medium),
        progress_pct: Set(0),
        progress_before_done: Set(None),
        parent_task_id: Set(None),
        milestone_id: Set(None),
        soft_deadline: Set(soft.map(Into::into)),
        hard_deadline: Set(hard.map(Into::into)),
        planned_start_on: Set(planned),
        require_all_assignees_done: Set(false),
        task_type_id: Set(None),
        estimated_minutes: Set(None),
        is_archived: Set(false),
        created_by: Set(creator),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        deleted_at: Set(None),
        sprint_id: Set(None),
        completed_at: Set(None),
        members_only: Set(false),
        created_via: Set(None),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    id
}

async fn relation(app: &TestApp, blocker: Uuid, blocked: Uuid) {
    task_relations::ActiveModel {
        id: Set(Uuid::new_v4()),
        blocker_task_id: Set(blocker),
        blocked_task_id: Set(blocked),
        created_at: Set(Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}
async fn assign(app: &TestApp, task: Uuid, user: Uuid, role: &str) {
    task_assignees::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task),
        user_id: Set(user),
        role: Set(role.into()),
        assigned_at: Set(Utc::now().into()),
        completed_at: Set(None),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}
async fn log_time(app: &TestApp, task: Uuid, user: Uuid, minutes: i32) {
    time_logs::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task),
        user_id: Set(user),
        logged_minutes: Set(minutes),
        logged_at: Set(d(13)),
        note: Set(None),
        created_at: Set(Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}
async fn setup(app: &mut TestApp) -> (TestUser, TestTenantProject, Uuid, Uuid) {
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let todo = status(app, tp.project_id, false).await;
    let done = status(app, tp.project_id, true).await;
    (user, tp, todo, done)
}
/// members はそのページの担当者を重複なく集めたものになっている
fn assert_members_match_assignees(body: &Value) {
    let assignees: HashSet<&str> = body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["assignees"].as_array().unwrap())
        .map(|a| a["user_id"].as_str().unwrap())
        .collect();
    let members: Vec<&str> = body["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(members.len(), assignees.len(), "members に重複がある");
    assert_eq!(members.into_iter().collect::<HashSet<_>>(), assignees);
}

#[tokio::test]
async fn includes_tasks_whose_span_overlaps_the_range_inclusively() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, _) = setup(&mut app).await;
    let p = tp.project_id;
    let u = user.id;
    // 端に一致するものは入り、1 日外れたら入らない
    let planned_to = task(&app, p, todo, u, Some(d(25)), None, None).await;
    let planned_after = task(&app, p, todo, u, Some(d(26)), None, None).await;
    let soft_from = task(&app, p, todo, u, None, Some(at(12)), None).await;
    let soft_before = task(&app, p, todo, u, None, Some(at(11)), None).await;
    let hard_from = task(&app, p, todo, u, None, None, Some(at(12))).await;
    let hard_before = task(&app, p, todo, u, None, None, Some(at(11))).await;
    let _undated = task(&app, p, todo, u, None, None, None).await;
    // 期間をまたぐもの（始点が from より前、終点が from ちょうど）
    let spanning = task(&app, p, todo, u, Some(d(1)), Some(at(12)), None).await;
    let start_at_to = task(&app, p, todo, u, Some(d(25)), Some(at(30)), None).await;
    let start_after = task(&app, p, todo, u, Some(d(26)), Some(at(30)), None).await;
    let archived = task(&app, p, todo, u, Some(d(20)), None, None).await;
    let deleted = task(&app, p, todo, u, Some(d(20)), None, None).await;
    execute_sql(
        &app.state.db,
        "UPDATE tasks SET is_archived = true WHERE id = $1",
        vec![archived.into()],
    )
    .await;
    execute_sql(
        &app.state.db,
        "UPDATE tasks SET deleted_at = now() WHERE id = $1",
        vec![deleted.into()],
    )
    .await;

    let body = get(&app, tp.tenant_id, RANGE).await;
    assert_eq!(
        got(&body),
        set(&[planned_to, soft_from, hard_from, spanning, start_at_to])
    );
    for excluded in [planned_after, soft_before, hard_before, start_after] {
        assert!(!got(&body).contains(&excluded.to_string()));
    }
    // 並びは始点の昇順
    assert_eq!(ids(&body)[0], spanning.to_string());
    let starts: Vec<_> = body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            t["planned_start_on"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| "2026-10-12".into())
        })
        .collect();
    let mut sorted = starts.clone();
    sorted.sort();
    assert_eq!(starts, sorted);
    assert_eq!(body["range"]["from"], "2026-10-12");
    assert_eq!(body["range"]["to"], "2026-10-25");
    assert_eq!(body["range"]["timezone"], "UTC");
    assert!(body["next_cursor"].is_null());
}

#[tokio::test]
async fn hard_deadline_keeps_the_task_in_range_when_a_soft_deadline_exists() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, _) = setup(&mut app).await;
    let (p, u) = (tp.project_id, user.id);
    // Soft は期間より前で、Hard だけが期間の端に入る（開始予定日の有無を問わない）
    let hard_at_from = task(&app, p, todo, u, None, Some(at(5)), Some(at(12))).await;
    let planned_hard_at_to = task(&app, p, todo, u, Some(d(1)), Some(at(5)), Some(at(25))).await;
    // Soft〜Hard が期間をまたぐ
    let spanning = task(&app, p, todo, u, None, Some(at(5)), Some(at(30))).await;
    // 1 日外れたら入らない
    let hard_before = task(&app, p, todo, u, None, Some(at(5)), Some(at(11))).await;
    let soft_after = task(&app, p, todo, u, None, Some(at(26)), Some(at(30))).await;

    let body = get(&app, tp.tenant_id, RANGE).await;
    assert_eq!(
        got(&body),
        set(&[hard_at_from, planned_hard_at_to, spanning])
    );
    assert!(!got(&body).contains(&hard_before.to_string()));
    assert!(!got(&body).contains(&soft_after.to_string()));
    // 始点と並びは開始予定日・Soft のまま
    assert_eq!(ids(&body)[0], planned_hard_at_to.to_string());

    // Hard の日付もタイムゾーンで決まる（東京では 10/27、UTC では 10/26）
    let hard = "2026-10-26T15:30:00Z".parse::<DateTime<Utc>>().unwrap();
    let zoned = task(&app, p, todo, u, None, Some(at(5)), Some(hard)).await;
    let tokyo = get(
        &app,
        tp.tenant_id,
        "from=2026-10-27&to=2026-10-27&timezone=Asia%2FTokyo",
    )
    .await;
    assert!(got(&tokyo).contains(&zoned.to_string()));
    let utc = get(&app, tp.tenant_id, "from=2026-10-27&to=2026-10-27").await;
    assert!(!got(&utc).contains(&zoned.to_string()));
}

#[tokio::test]
async fn logged_minutes_sums_every_time_log_of_the_task() {
    let mut app = TestApp::new().await;
    let (owner, tp, todo, _) = setup(&mut app).await;
    let alice = app.insert_user_default().await;
    let bob = app.insert_user_default().await;
    let logged = task(&app, tp.project_id, todo, owner.id, Some(d(13)), None, None).await;
    let unlogged = task(&app, tp.project_id, todo, owner.id, Some(d(14)), None, None).await;
    assign(&app, logged, alice.id, "primary").await;
    assign(&app, logged, bob.id, "assignee").await;
    log_time(&app, logged, alice.id, 30).await;
    log_time(&app, logged, alice.id, 45).await;
    log_time(&app, logged, bob.id, 60).await;
    // 担当者でない人（作成者）の記録も含める
    log_time(&app, logged, owner.id, 15).await;

    let body = get(&app, tp.tenant_id, RANGE).await;
    assert_eq!(ids(&body), vec![logged.to_string(), unlogged.to_string()]);
    assert_eq!(body["tasks"][0]["logged_minutes"], 150);
    assert_eq!(body["tasks"][1]["logged_minutes"], 0);
    // ページを分けても同じ値になる
    let first = get(&app, tp.tenant_id, &format!("{RANGE}&limit=1")).await;
    assert_eq!(first["tasks"][0]["logged_minutes"], 150);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = get(
        &app,
        tp.tenant_id,
        &format!("{RANGE}&limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(second["tasks"][0]["logged_minutes"], 0);
}

/// 合計が int4 を超えても、schedule・unscheduled・サマリーは同じ値で頭打ちにして返す。
/// 二人に分けて入れ、一人ずつは収まる（`by_user` は実の値）が、足すと超える場合を見る。
#[tokio::test]
async fn logged_minutes_saturates_when_the_sum_exceeds_int4() {
    let mut app = TestApp::new().await;
    let (owner, tp, todo, _) = setup(&mut app).await;
    let alice = app.insert_user_default().await;
    let id = task(&app, tp.project_id, todo, owner.id, Some(d(13)), None, None).await;
    // 1 件は 1440 分までなので、int4 を超えるには ⌈2147483648 / 1440⌉ = 1,491,309 件要る。
    // owner に 1,491,308 件（2,147,483,520 分）、alice に 1 件入れると、一人ぶんは収まり、二人の合計だけが超える
    const OWNER_LOGS: i64 = 1_491_308;
    for (user, count) in [(owner.id, OWNER_LOGS), (alice.id, 1)] {
        execute_sql(
            &app.state.db,
            "INSERT INTO time_logs (id, task_id, user_id, logged_minutes, logged_at)
             SELECT gen_random_uuid(), $1, $2, 1440, $3 FROM generate_series(1, $4)",
            vec![id.into(), user.into(), d(13).into(), count.into()],
        )
        .await;
    }

    let body = get(&app, tp.tenant_id, RANGE).await;
    assert_eq!(body["tasks"][0]["logged_minutes"], i32::MAX);

    let res = app
        .get_with_session(&format!(
            "/v1/tenants/{}/projects/{}/tasks/{id}/time-logs/summary",
            tp.tenant_id, tp.project_id
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let summary: Value = res.json().await.unwrap();
    assert_eq!(summary["actual_minutes"], i32::MAX);
    let mut by_user: Vec<(String, i64)> = summary["by_user"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["user_id"].as_str().unwrap().to_owned(),
                u["minutes"].as_i64().unwrap(),
            )
        })
        .collect();
    by_user.sort();
    let mut expected = vec![
        (owner.id.to_string(), OWNER_LOGS * 1440),
        (alice.id.to_string(), 1440),
    ];
    expected.sort();
    assert_eq!(by_user, expected);
    assert_eq!(summary["is_over"], false);

    // 一人の合計が int4 を超えたら、by_user の値も頭打ちにする（alice の 1 件だけを owner へ移す）
    execute_sql(
        &app.state.db,
        "UPDATE time_logs SET user_id = $2 WHERE task_id = $1 AND user_id = $3",
        vec![id.into(), owner.id.into(), alice.id.into()],
    )
    .await;
    let res = app
        .get_with_session(&format!(
            "/v1/tenants/{}/projects/{}/tasks/{id}/time-logs/summary",
            tp.tenant_id, tp.project_id
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let summary: Value = res.json().await.unwrap();
    let by_user = summary["by_user"].as_array().unwrap();
    assert_eq!(by_user.len(), 1);
    assert_eq!(by_user[0]["user_id"], owner.id.to_string());
    assert_eq!(by_user[0]["minutes"], i32::MAX);

    // 予定日を外すと unscheduled の側に出て、同じ値で頭打ちになる
    execute_sql(
        &app.state.db,
        "UPDATE tasks SET planned_start_on = NULL WHERE id = $1",
        vec![id.into()],
    )
    .await;
    let unscheduled = get_unscheduled(&app, tp.tenant_id, "").await;
    assert_eq!(ids(&unscheduled), vec![id.to_string()]);
    assert_eq!(unscheduled["tasks"][0]["logged_minutes"], i32::MAX);
}

#[tokio::test]
async fn include_overdue_adds_unfinished_tasks_whose_soft_deadline_has_passed() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, done) = setup(&mut app).await;
    let (p, u) = (tp.project_id, user.id);
    let in_range = task(&app, p, todo, u, Some(d(13)), Some(at(14)), None).await;
    let overdue = task(&app, p, todo, u, Some(d(1)), Some(at(5)), None).await;
    // Soft 締切・開始予定日・見積のどれかが無い（山に積めない）・完了済み・期間より後のものは足さない
    let hard_only = task(&app, p, todo, u, Some(d(1)), None, Some(at(5))).await;
    let planned_only = task(&app, p, todo, u, Some(d(1)), None, None).await;
    let soft_only = task(&app, p, todo, u, None, Some(at(5)), None).await;
    let _no_estimate = task(&app, p, todo, u, Some(d(1)), Some(at(5)), None).await;
    let finished = task(&app, p, done, u, Some(d(1)), Some(at(5)), None).await;
    let later = task(&app, p, todo, u, Some(d(26)), Some(at(30)), None).await;
    execute_sql(
        &app.state.db,
        "UPDATE tasks SET estimated_minutes = 60 WHERE id = ANY($1)",
        vec![
            vec![
                in_range,
                overdue,
                hard_only,
                planned_only,
                soft_only,
                finished,
                later,
            ]
            .into(),
        ],
    )
    .await;
    let t = tp.tenant_id;

    assert_eq!(got(&get(&app, t, RANGE).await), set(&[in_range]));
    let with = get(&app, t, &format!("{RANGE}&include_overdue=true")).await;
    assert_eq!(ids(&with), vec![overdue.to_string(), in_range.to_string()]);
    let without = get(&app, t, &format!("{RANGE}&include_overdue=false")).await;
    assert_eq!(got(&without), set(&[in_range]));
    // ページングしても漏れない
    let first = get(&app, t, &format!("{RANGE}&include_overdue=true&limit=1")).await;
    assert_eq!(ids(&first), vec![overdue.to_string()]);
    let cursor = first["next_cursor"].as_str().unwrap();
    let second = get(
        &app,
        t,
        &format!("{RANGE}&include_overdue=true&limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(ids(&second), vec![in_range.to_string()]);
    assert!(second["next_cursor"].is_null());
}

#[tokio::test]
async fn timezone_moves_the_deadline_date() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, _) = setup(&mut app).await;
    let soft = "2026-10-20T15:30:00Z".parse::<DateTime<Utc>>().unwrap();
    let id = task(&app, tp.project_id, todo, user.id, None, Some(soft), None).await;
    let tokyo21 = get(
        &app,
        tp.tenant_id,
        "from=2026-10-21&to=2026-10-21&timezone=Asia%2FTokyo",
    )
    .await;
    assert_eq!(got(&tokyo21), set(&[id]));
    assert_eq!(tokyo21["range"]["timezone"], "Asia/Tokyo");
    let utc21 = get(&app, tp.tenant_id, "from=2026-10-21&to=2026-10-21").await;
    assert!(ids(&utc21).is_empty());
    let utc20 = get(&app, tp.tenant_id, "from=2026-10-20&to=2026-10-20").await;
    assert_eq!(got(&utc20), set(&[id]));
    let tokyo20 = get(
        &app,
        tp.tenant_id,
        "from=2026-10-20&to=2026-10-20&timezone=Asia%2FTokyo",
    )
    .await;
    assert!(ids(&tokyo20).is_empty());
}

#[tokio::test]
async fn task_starting_after_its_deadline_spans_deadline_to_start() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, _) = setup(&mut app).await;
    // 開始予定日 10/20・締切 10/10 の逆転したタスクは 10/10〜10/20 として扱う
    let inverted = task(
        &app,
        tp.project_id,
        todo,
        user.id,
        Some(d(20)),
        Some(at(10)),
        None,
    )
    .await;
    for day in [10, 15, 20] {
        let body = get(
            &app,
            tp.tenant_id,
            &format!("from=2026-10-{day}&to=2026-10-{day}"),
        )
        .await;
        assert_eq!(got(&body), set(&[inverted]), "10/{day}");
    }
    for day in ["09", "21"] {
        let body = get(
            &app,
            tp.tenant_id,
            &format!("from=2026-10-{day}&to=2026-10-{day}"),
        )
        .await;
        assert!(ids(&body).is_empty(), "10/{day}");
    }
    // 並びも早い方（締切の 10/10）を始点として扱う
    let later = task(&app, tp.project_id, todo, user.id, Some(d(12)), None, None).await;
    let body = get(&app, tp.tenant_id, "from=2026-10-01&to=2026-10-31").await;
    assert_eq!(ids(&body), vec![inverted.to_string(), later.to_string()]);
}

#[tokio::test]
async fn rejects_invalid_ranges_and_parameters() {
    let mut app = TestApp::new().await;
    let (_, tp, _, _) = setup(&mut app).await;
    let t = tp.tenant_id;
    for query in [
        "from=2026-10-25&to=2026-10-12",
        // 2026-01-01 + 93 日
        "from=2026-01-01&to=2026-04-04",
        "from=2026-10-12&to=2026-10-25&timezone=Mars%2FOlympus",
        "from=2026-10-12&to=2026-10-25&limit=501",
        "from=2026-10-12&to=2026-10-25&limit=0",
        "from=2026-10-12&to=2026-10-25&cursor=!!!",
        "to=2026-10-25",
        "from=2026-10-12&to=2026-10-25&project_id=not-a-uuid",
    ] {
        assert_eq!(
            code(&app, t, query).await,
            StatusCode::BAD_REQUEST,
            "{query}"
        );
    }
    // 対照: 92 日ちょうど・上限ちょうどの limit は通る
    for query in [
        "from=2026-01-01&to=2026-04-03",
        "from=2026-10-12&to=2026-10-25&limit=500",
        "from=2026-10-12&to=2026-10-12",
    ] {
        assert_eq!(code(&app, t, query).await, StatusCode::OK, "{query}");
    }
    app.reset_session_client();
    assert_eq!(
        app.get(&url(t, RANGE)).await.status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn filters_by_done_state_project_and_assignee() {
    let mut app = TestApp::new().await;
    let (owner, tp, todo, done) = setup(&mut app).await;
    let other_project = insert_extra_project(&app, tp.tenant_id).await;
    let other_todo = status(&app, other_project, false).await;
    let alice = app.insert_user_default().await;
    let bob = app.insert_user_default().await;
    let open = task(&app, tp.project_id, todo, owner.id, Some(d(15)), None, None).await;
    let finished = task(&app, tp.project_id, done, owner.id, Some(d(16)), None, None).await;
    let elsewhere = task(
        &app,
        other_project,
        other_todo,
        owner.id,
        Some(d(17)),
        None,
        None,
    )
    .await;
    assign(&app, open, alice.id, "primary").await;
    assign(&app, finished, bob.id, "assignee").await;
    assign(&app, elsewhere, bob.id, "primary").await;
    assign(&app, elsewhere, alice.id, "assignee").await;
    let t = tp.tenant_id;

    let all = get(&app, t, RANGE).await;
    assert_eq!(got(&all), set(&[open, finished, elsewhere]));
    assert_members_match_assignees(&all);
    assert_eq!(all["members"].as_array().unwrap().len(), 2);
    let finished_item = &all["tasks"][1];
    assert_eq!(finished_item["id"], finished.to_string());
    assert_eq!(finished_item["status"]["is_done_state"], true);
    assert_eq!(finished_item["assignees"][0]["role"], "assignee");
    assert_eq!(finished_item["assignees"][0]["user_id"], bob.id.to_string());
    assert_eq!(all["tasks"][0]["status"]["is_done_state"], false);

    let not_done = get(&app, t, &format!("{RANGE}&include_done=false")).await;
    assert_eq!(got(&not_done), set(&[open, elsewhere]));
    let with_done = get(&app, t, &format!("{RANGE}&include_done=true")).await;
    assert_eq!(got(&with_done), set(&[open, finished, elsewhere]));

    let only_other = get(&app, t, &format!("{RANGE}&project_id={other_project}")).await;
    assert_eq!(got(&only_other), set(&[elsewhere]));
    let both = get(
        &app,
        t,
        &format!(
            "{RANGE}&project_id={other_project}&project_id={}",
            tp.project_id
        ),
    )
    .await;
    assert_eq!(got(&both), set(&[open, finished, elsewhere]));
    // 見えない（別テナントの）プロジェクト ID は黙って落とす
    let foreign = app.insert_tenant_project(owner.id).await;
    let dropped = get(
        &app,
        t,
        &format!(
            "{RANGE}&project_id={}&project_id={other_project}",
            foreign.project_id
        ),
    )
    .await;
    assert_eq!(got(&dropped), set(&[elsewhere]));

    let bobs = get(&app, t, &format!("{RANGE}&user_id={}", bob.id)).await;
    assert_eq!(got(&bobs), set(&[finished, elsewhere]));
    let alices = get(&app, t, &format!("{RANGE}&user_id={}", alice.id)).await;
    assert_eq!(got(&alices), set(&[open, elsewhere]));
    let either = get(
        &app,
        t,
        &format!("{RANGE}&user_id={}&user_id={}", alice.id, bob.id),
    )
    .await;
    assert_eq!(got(&either), set(&[open, finished, elsewhere]));
    let nobody = get(&app, t, &format!("{RANGE}&user_id={}", owner.id)).await;
    assert!(ids(&nobody).is_empty());
    assert!(nobody["members"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn follows_project_visibility_guest_scope_and_tokens() {
    let mut app = TestApp::new().await;
    let (owner, tp, todo, _) = setup(&mut app).await;
    let t = tp.tenant_id;
    let viewer = app.insert_user_default().await;
    let insider = app.insert_user_default().await;
    let guest = app.insert_user_default().await;
    let outsider = app.insert_user_default().await;
    app.insert_tenant_project(outsider.id).await;
    execute_sql(
        &app.state.db,
        "INSERT INTO tenant_members (id,tenant_id,user_id,role) VALUES ($1,$2,$3,'Member')",
        vec![Uuid::new_v4().into(), t.into(), viewer.id.into()],
    )
    .await;
    // メンバー指定のあるプロジェクト（viewer は非メンバー）
    let restricted = insert_extra_project(&app, t).await;
    let restricted_todo = status(&app, restricted, false).await;
    ensure_tenant_member_for_project(&app.state.db, restricted, insider.id).await;
    for user in [insider.id, guest.id] {
        execute_sql(
            &app.state.db,
            "INSERT INTO project_members (id,project_id,user_id,role) VALUES ($1,$2,$3,'Member')",
            vec![Uuid::new_v4().into(), restricted.into(), user.into()],
        )
        .await;
    }
    // TASK-501 より前と同じく、載せた人だけが入れる形にする
    crate::common::stop_inheriting(&app.state.db, restricted).await;
    // viewer 自身の個人プロジェクト
    let personal = insert_extra_project(&app, t).await;
    let personal_todo = status(&app, personal, false).await;
    execute_sql(
        &app.state.db,
        "UPDATE projects SET personal_owner_id = $1 WHERE id = $2",
        vec![viewer.id.into(), personal.into()],
    )
    .await;
    let public_task = task(&app, tp.project_id, todo, owner.id, Some(d(15)), None, None).await;
    let restricted_task = task(
        &app,
        restricted,
        restricted_todo,
        owner.id,
        Some(d(15)),
        None,
        None,
    )
    .await;
    let personal_task = task(
        &app,
        personal,
        personal_todo,
        viewer.id,
        Some(d(15)),
        None,
        None,
    )
    .await;
    relation(&app, public_task, restricted_task).await;
    // 期間に重なるスプリント・マイルストーンも同じ可視範囲に従う
    for project in [tp.project_id, restricted] {
        sprints::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(project),
            name: Set("Sprint".into()),
            goal: Set(None),
            start_date: Set(d(10)),
            end_date: Set(d(20)),
            status: Set(sprints::SprintStatus::Active),
            created_by: Set(owner.id),
            created_at: Set(Utc::now().into()),
            updated_at: Set(Utc::now().into()),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }

    // オーナーは全プロジェクト（個人プロジェクトは除く）
    let by_owner = get(&app, t, RANGE).await;
    assert_eq!(got(&by_owner), set(&[public_task, restricted_task]));
    assert_eq!(by_owner["sprints"].as_array().unwrap().len(), 2);

    // テナントメンバー: 公開プロジェクトだけ。個人プロジェクト（自分のものでも）は返らない
    app.login_session_no_content(&viewer.email, &viewer.password)
        .await;
    let by_viewer = get(&app, t, RANGE).await;
    assert_eq!(got(&by_viewer), set(&[public_task]));
    assert!(!got(&by_viewer).contains(&personal_task.to_string()));
    assert_eq!(by_viewer["sprints"].as_array().unwrap().len(), 1);
    assert_eq!(
        by_viewer["sprints"][0]["project_id"],
        tp.project_id.to_string()
    );
    let viewer_relations = get_relations(&app, t, RANGE).await;
    assert_eq!(viewer_relations["relations"], serde_json::json!([]));
    // 見えないプロジェクトを指名しても返らない
    let named = get(&app, t, &format!("{RANGE}&project_id={restricted}")).await;
    assert!(ids(&named).is_empty());
    assert!(named["sprints"].as_array().unwrap().is_empty());

    // メンバー指定のあるプロジェクトのメンバーには見える（対照）
    app.login_session_no_content(&insider.email, &insider.password)
        .await;
    assert_eq!(
        got(&get(&app, t, RANGE).await),
        set(&[public_task, restricted_task])
    );

    // 客分: 明示メンバーのプロジェクトだけ
    app.login_session_no_content(&guest.email, &guest.password)
        .await;
    assert_eq!(got(&get(&app, t, RANGE).await), set(&[restricted_task]));

    // 別テナントのユーザーは 403
    app.login_session_no_content(&outsider.email, &outsider.password)
        .await;
    assert_eq!(code(&app, t, RANGE).await, StatusCode::FORBIDDEN);

    // PAT: read:task が要る。プロジェクト束縛付きは My Tasks と同じく 403
    let no_task = app
        .insert_pat(viewer.id, t, vec![Scope::ReadProject], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&url(t, RANGE), &no_task).await.status(),
        StatusCode::FORBIDDEN
    );
    let read_task = app
        .insert_pat(viewer.id, t, vec![Scope::ReadTask], None)
        .await;
    let res = app.get_with_bearer(&url(t, RANGE), &read_task).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        got(&res.json::<Value>().await.unwrap()),
        set(&[public_task])
    );
    let bound = app
        .insert_pat(
            viewer.id,
            t,
            vec![Scope::ReadTask],
            Some(vec![tp.project_id]),
        )
        .await;
    assert_eq!(
        app.get_with_bearer(&url(t, RANGE), &bound).await.status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn cursor_pages_without_gaps_and_repeats_sprints_and_milestones() {
    let mut app = TestApp::new().await;
    let (owner, tp, todo, _) = setup(&mut app).await;
    let t = tp.tenant_id;
    let p = tp.project_id;
    let alice = app.insert_user_default().await;
    // 2 件が同じ始点（id で順が決まる）
    let first = task(&app, p, todo, owner.id, Some(d(13)), None, None).await;
    let tie_a = task(&app, p, todo, owner.id, Some(d(14)), None, None).await;
    let tie_b = task(&app, p, todo, owner.id, None, Some(at(14)), None).await;
    assign(&app, first, alice.id, "primary").await;
    assign(&app, tie_a, owner.id, "primary").await;
    assign(&app, tie_b, owner.id, "primary").await;
    let sprint = |start: u32, end: u32| sprints::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(p),
        name: Set(format!("Sprint {start}-{end}")),
        goal: Set(None),
        start_date: Set(d(start)),
        end_date: Set(d(end)),
        status: Set(sprints::SprintStatus::Planning),
        created_by: Set(owner.id),
        created_at: Set(Utc::now().into()),
        updated_at: Set(Utc::now().into()),
    };
    let mut sprints_in = Vec::new();
    for (start, end, inside) in [
        (1, 12, true),
        (1, 11, false),
        (25, 31, true),
        (26, 31, false),
    ] {
        let model = sprint(start, end).insert(&app.state.db).await.unwrap();
        if inside {
            sprints_in.push(model.id);
        }
    }
    let mut milestones_in = Vec::new();
    for (day, inside) in [(12, true), (25, true), (11, false), (26, false)] {
        let model = milestones::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(p),
            name: Set(format!("M{day}")),
            description: Set(None),
            due_date: Set(d(day)),
            created_by: Set(owner.id),
            created_at: Set(Utc::now().into()),
            updated_at: Set(Utc::now().into()),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
        if inside {
            milestones_in.push(model.id);
        }
    }
    let ids_of = |body: &Value, key: &str| -> HashSet<String> {
        body[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_str().unwrap().to_owned())
            .collect()
    };

    let page1 = get(&app, t, &format!("{RANGE}&limit=2")).await;
    assert_eq!(ids(&page1).len(), 2);
    assert_eq!(ids(&page1)[0], first.to_string());
    assert_members_match_assignees(&page1);
    let cursor = page1["next_cursor"]
        .as_str()
        .expect("next_cursor")
        .to_owned();
    let page2 = get(&app, t, &format!("{RANGE}&limit=2&cursor={cursor}")).await;
    assert_eq!(ids(&page2).len(), 1);
    assert!(page2["next_cursor"].is_null());
    assert_members_match_assignees(&page2);
    assert_eq!(page2["members"][0]["id"], owner.id.to_string());

    let mut all: Vec<_> = ids(&page1).into_iter().chain(ids(&page2)).collect();
    let mut ties = [tie_a.to_string(), tie_b.to_string()];
    ties.sort();
    assert_eq!(all[1..], ties[..]);
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 3);

    for page in [&page1, &page2] {
        assert_eq!(ids_of(page, "sprints"), set(&sprints_in));
        assert_eq!(ids_of(page, "milestones"), set(&milestones_in));
    }
    // ちょうど limit 件なら次ページは無い
    let exact = get(&app, t, &format!("{RANGE}&limit=3")).await;
    assert_eq!(ids(&exact).len(), 3);
    assert!(exact["next_cursor"].is_null());
}

fn unscheduled_url(tenant: Uuid, query: &str) -> String {
    format!("/v1/tenants/{tenant}/schedule/unscheduled?{query}")
}
async fn get_unscheduled(app: &TestApp, tenant: Uuid, query: &str) -> Value {
    let res = app.get_with_session(&unscheduled_url(tenant, query)).await;
    if res.status() != StatusCode::OK {
        panic!(
            "unscheduled: {} {}",
            res.status(),
            res.text().await.unwrap()
        );
    }
    res.json().await.unwrap()
}

#[tokio::test]
async fn unscheduled_returns_only_tasks_without_any_date() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, done) = setup(&mut app).await;
    let t = tp.tenant_id;
    let p = tp.project_id;
    let bare = task(&app, p, todo, user.id, None, None, None).await;
    let bare2 = task(&app, p, todo, user.id, None, None, None).await;
    task(&app, p, todo, user.id, Some(d(15)), None, None).await;
    task(&app, p, todo, user.id, None, Some(at(15)), None).await;
    task(&app, p, todo, user.id, None, None, Some(at(15))).await;
    let bare_done = task(&app, p, done, user.id, None, None, None).await;
    let archived = task(&app, p, todo, user.id, None, None, None).await;
    execute_sql(
        &app.state.db,
        "UPDATE tasks SET is_archived = true WHERE id = $1",
        vec![archived.into()],
    )
    .await;
    let deleted = task(&app, p, todo, user.id, None, None, None).await;
    execute_sql(
        &app.state.db,
        "UPDATE tasks SET deleted_at = now() WHERE id = $1",
        vec![deleted.into()],
    )
    .await;
    assign(&app, bare, user.id, "assignee").await;

    // 既定では完了を除く
    let body = get_unscheduled(&app, t, "").await;
    assert_eq!(got(&body), set(&[bare, bare2]));
    assert_eq!(body["total"], 2);
    assert_members_match_assignees(&body);
    // include_done=true で完了も入る
    let with_done = get_unscheduled(&app, t, "include_done=true").await;
    assert_eq!(got(&with_done), set(&[bare, bare2, bare_done]));
    assert_eq!(with_done["total"], 3);
    // 担当者で絞る
    let mine = get_unscheduled(&app, t, &format!("user_id={}", user.id)).await;
    assert_eq!(got(&mine), set(&[bare]));
    assert_eq!(mine["total"], 1);
    // 期間を持つものは予定の側に出る（対照）
    assert!(!got(&get(&app, t, RANGE).await).contains(&bare.to_string()));
}

#[tokio::test]
async fn unscheduled_follows_project_visibility_and_project_filter() {
    let mut app = TestApp::new().await;
    let (owner, tp, todo, _) = setup(&mut app).await;
    let t = tp.tenant_id;
    let viewer = app.insert_user_default().await;
    let guest = app.insert_user_default().await;
    let outsider = app.insert_user_default().await;
    app.insert_tenant_project(outsider.id).await;
    execute_sql(
        &app.state.db,
        "INSERT INTO tenant_members (id,tenant_id,user_id,role) VALUES ($1,$2,$3,'Member')",
        vec![Uuid::new_v4().into(), t.into(), viewer.id.into()],
    )
    .await;
    // 公開のもう一つのプロジェクト（プロジェクトの絞りで混ざらぬことを見る）
    let other = insert_extra_project(&app, t).await;
    let other_todo = status(&app, other, false).await;
    // テナントのメンバーを継承しないプロジェクト（viewer は非メンバー、guest は明示メンバー）。
    // 継承する既定のプロジェクトは、載せていないテナントのメンバーも入れる（TASK-501）
    let restricted = insert_extra_project(&app, t).await;
    let restricted_todo = status(&app, restricted, false).await;
    execute_sql(
        &app.state.db,
        "UPDATE projects SET inherit_tenant_members = false WHERE id = $1",
        vec![restricted.into()],
    )
    .await;
    // guest はテナントのメンバーでなく、このプロジェクトの明示メンバーだけ（客分）
    execute_sql(
        &app.state.db,
        "INSERT INTO project_members (id,project_id,user_id,role) VALUES ($1,$2,$3,'Member')",
        vec![Uuid::new_v4().into(), restricted.into(), guest.id.into()],
    )
    .await;
    // viewer の個人プロジェクト
    let personal = insert_extra_project(&app, t).await;
    let personal_todo = status(&app, personal, false).await;
    execute_sql(
        &app.state.db,
        "UPDATE projects SET personal_owner_id = $1 WHERE id = $2",
        vec![viewer.id.into(), personal.into()],
    )
    .await;
    let public_task = task(&app, tp.project_id, todo, owner.id, None, None, None).await;
    let other_task = task(&app, other, other_todo, owner.id, None, None, None).await;
    let restricted_task = task(
        &app,
        restricted,
        restricted_todo,
        owner.id,
        None,
        None,
        None,
    )
    .await;
    let personal_task = task(&app, personal, personal_todo, viewer.id, None, None, None).await;

    // オーナー: 個人でないプロジェクトの全部
    let by_owner = get_unscheduled(&app, t, "").await;
    assert_eq!(
        got(&by_owner),
        set(&[public_task, other_task, restricted_task])
    );
    assert_eq!(by_owner["total"], 3);
    // プロジェクトのガント: 指名したプロジェクトの課題だけ。他のプロジェクトは混ざらぬ
    let scoped = get_unscheduled(&app, t, &format!("project_id={}", tp.project_id)).await;
    assert_eq!(got(&scoped), set(&[public_task]));
    assert_eq!(scoped["total"], 1);

    // テナントメンバー: 公開プロジェクトだけ。自分の個人プロジェクトも返らない
    app.login_session_no_content(&viewer.email, &viewer.password)
        .await;
    let by_viewer = get_unscheduled(&app, t, "").await;
    assert_eq!(got(&by_viewer), set(&[public_task, other_task]));
    assert!(!got(&by_viewer).contains(&personal_task.to_string()));
    // 見えないプロジェクトを指名しても返らない（件数も 0）
    let named = get_unscheduled(&app, t, &format!("project_id={restricted}")).await;
    assert!(ids(&named).is_empty());
    assert_eq!(named["total"], 0);

    // 客分: 明示メンバーのプロジェクトだけ
    app.login_session_no_content(&guest.email, &guest.password)
        .await;
    assert_eq!(
        got(&get_unscheduled(&app, t, "").await),
        set(&[restricted_task])
    );

    // 別テナントのユーザーは 403
    app.login_session_no_content(&outsider.email, &outsider.password)
        .await;
    assert_eq!(
        app.get_with_session(&unscheduled_url(t, "")).await.status(),
        StatusCode::FORBIDDEN
    );

    // PAT: read:task が要る。プロジェクト束縛付きは予定と同じく 403
    let no_task = app
        .insert_pat(viewer.id, t, vec![Scope::ReadProject], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&unscheduled_url(t, ""), &no_task)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let read_task = app
        .insert_pat(viewer.id, t, vec![Scope::ReadTask], None)
        .await;
    let res = app
        .get_with_bearer(&unscheduled_url(t, ""), &read_task)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        got(&res.json::<Value>().await.unwrap()),
        set(&[public_task, other_task])
    );
    let bound = app
        .insert_pat(
            viewer.id,
            t,
            vec![Scope::ReadTask],
            Some(vec![tp.project_id]),
        )
        .await;
    assert_eq!(
        app.get_with_bearer(&unscheduled_url(t, ""), &bound)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn unscheduled_cursor_pages_without_gaps() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, _) = setup(&mut app).await;
    let t = tp.tenant_id;
    let mut all = Vec::new();
    for _ in 0..5 {
        all.push(task(&app, tp.project_id, todo, user.id, None, None, None).await);
    }
    let mut seen = Vec::new();
    let mut query = "limit=2".to_owned();
    loop {
        let page = get_unscheduled(&app, t, &query).await;
        assert_eq!(page["total"], 5);
        assert!(page["tasks"].as_array().unwrap().len() <= 2);
        seen.extend(ids(&page));
        match page["next_cursor"].as_str() {
            Some(c) => query = format!("limit=2&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(seen.len(), 5, "重複か欠けがある");
    assert_eq!(seen.into_iter().collect::<HashSet<_>>(), set(&all));
    // 範囲外の limit は 400
    assert_eq!(
        app.get_with_session(&unscheduled_url(t, "limit=0"))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn relations_are_canonical_and_only_include_endpoints_in_the_response() {
    let mut app = TestApp::new().await;
    let (owner, tp, open, _) = setup(&mut app).await;
    let other_project = insert_extra_project(&app, tp.tenant_id).await;

    let from = task(
        &app,
        tp.project_id,
        open,
        owner.id,
        Some(d(14)),
        Some(at(15)),
        None,
    )
    .await;
    let to = task(
        &app,
        tp.project_id,
        open,
        owner.id,
        Some(d(16)),
        Some(at(17)),
        None,
    )
    .await;
    let range_hidden = task(
        &app,
        tp.project_id,
        open,
        owner.id,
        Some(d(1)),
        Some(at(2)),
        None,
    )
    .await;
    let filter_hidden = task(
        &app,
        other_project,
        open,
        owner.id,
        Some(d(14)),
        Some(at(15)),
        None,
    )
    .await;

    relation(&app, from, to).await;
    relation(&app, from, range_hidden).await;
    relation(&app, from, filter_hidden).await;

    let page1 = get(
        &app,
        tp.tenant_id,
        &format!("{RANGE}&project_id={}&limit=1", tp.project_id),
    )
    .await;
    let cursor = page1["next_cursor"].as_str().expect("next cursor");
    let page2 = get(
        &app,
        tp.tenant_id,
        &format!(
            "{RANGE}&project_id={}&limit=1&cursor={cursor}",
            tp.project_id
        ),
    )
    .await;
    assert_ne!(ids(&page1), ids(&page2));

    let body = get_relations(
        &app,
        tp.tenant_id,
        &format!("{RANGE}&project_id={}&limit=1", tp.project_id),
    )
    .await;
    assert_eq!(
        body["relations"],
        serde_json::json!([{
            "from_task_id": from,
            "to_task_id": to,
            "type": "blocks"
        }])
    );
    assert_eq!(body["truncated"], false);

    let empty = get_relations(
        &app,
        tp.tenant_id,
        &format!("{RANGE}&project_id={other_project}"),
    )
    .await;
    assert_eq!(empty["relations"], serde_json::json!([]));
    assert_eq!(empty["truncated"], false);
}

fn unscheduled_count_url(tenant: Uuid, query: &str) -> String {
    format!("/v1/tenants/{tenant}/schedule/unscheduled/count?{query}")
}
async fn get_unscheduled_count(app: &TestApp, tenant: Uuid, query: &str) -> u64 {
    let res = app
        .get_with_session(&unscheduled_count_url(tenant, query))
        .await;
    if res.status() != StatusCode::OK {
        panic!(
            "unscheduled count: {} {}",
            res.status(),
            res.text().await.unwrap()
        );
    }
    let body: Value = res.json().await.unwrap();
    body["total"].as_u64().unwrap()
}

/// 旧い数え方の写し: クライアントの `matchesMembers`（lib/calendar/filters.ts）を、
/// 担当者のいない課題の印 `unassigned` を渡して呼んだ時と同じ規則
fn matches_members(assignees: &[String], member_ids: &[&str]) -> bool {
    if member_ids.is_empty() {
        return true;
    }
    if assignees.is_empty() {
        return member_ids.contains(&"unassigned");
    }
    assignees.iter().any(|a| member_ids.contains(&a.as_str()))
}

/// 選んだ者を期間なしの口の問いに写す（クライアントの `memberScope` と同じ）
fn member_query(member_ids: &[&str]) -> String {
    let mut q: Vec<String> = member_ids
        .iter()
        .filter(|m| **m != "unassigned")
        .map(|m| format!("user_id={m}"))
        .collect();
    if member_ids.contains(&"unassigned") {
        q.push("include_unassigned=true".to_owned());
    }
    q.join("&")
}

/// 期間なしの一覧を next_cursor を辿って全部（旧いクライアントの fetchAllUnscheduled と同じ）
async fn all_unscheduled(app: &TestApp, tenant: Uuid, query: &str) -> Vec<Value> {
    let mut tasks = Vec::new();
    let mut q = format!("limit=2&{query}");
    loop {
        let page = get_unscheduled(app, tenant, &q).await;
        tasks.extend(page["tasks"].as_array().unwrap().iter().cloned());
        match page["next_cursor"].as_str() {
            Some(c) => q = format!("limit=2&{query}&cursor={c}"),
            None => break,
        }
    }
    tasks
}

#[tokio::test]
async fn unscheduled_count_matches_client_member_filter() {
    let mut app = TestApp::new().await;
    let (a, tp, todo, done) = setup(&mut app).await;
    let t = tp.tenant_id;
    let p = tp.project_id;
    let b = app.insert_user_default().await;
    let c = app.insert_user_default().await;
    // 担当なし 2・A だけ・B だけ・A と B・B と C。完了と日付ありは数えない（対照）
    let mut assigned = Vec::new();
    for who in [
        vec![],
        vec![],
        vec![a.id],
        vec![b.id],
        vec![a.id, b.id],
        vec![b.id, c.id],
    ] {
        let id = task(&app, p, todo, a.id, None, None, None).await;
        for (i, user) in who.iter().enumerate() {
            assign(&app, id, *user, if i == 0 { "primary" } else { "assignee" }).await;
        }
        assigned.push(id);
    }
    let done_task = task(&app, p, done, a.id, None, None, None).await;
    assign(&app, done_task, a.id, "primary").await;
    let dated = task(&app, p, todo, a.id, Some(d(15)), None, None).await;
    assign(&app, dated, a.id, "primary").await;

    let (sa, sb, sc) = (a.id.to_string(), b.id.to_string(), c.id.to_string());
    let selections: Vec<Vec<&str>> = vec![
        vec![],
        vec![&sa],
        vec![&sb],
        vec![&sc],
        vec!["unassigned"],
        vec![&sa, "unassigned"],
        vec![&sb, &sc],
        vec![&sc, "unassigned"],
    ];
    for include_done in ["", "include_done=true"] {
        // 旧い数え方: 担当者で絞らずに全部を引き、クライアントの規則で絞る
        let everything = all_unscheduled(&app, t, include_done).await;
        for members in &selections {
            let old: HashSet<String> = everything
                .iter()
                .filter(|task| {
                    let assignees: Vec<String> = task["assignees"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|x| x["user_id"].as_str().unwrap().to_owned())
                        .collect();
                    matches_members(&assignees, members)
                })
                .map(|task| task["id"].as_str().unwrap().to_owned())
                .collect();
            let query = [member_query(members), include_done.to_owned()]
                .into_iter()
                .filter(|q| !q.is_empty())
                .collect::<Vec<_>>()
                .join("&");
            let count = get_unscheduled_count(&app, t, &query).await;
            assert_eq!(count, old.len() as u64, "{members:?} {include_done}");
            // 一覧も同じ絞りで、全ページの中身と total が旧い数え方と同じ
            let listed: HashSet<String> = all_unscheduled(&app, t, &query)
                .await
                .iter()
                .map(|task| task["id"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(listed, old, "{members:?} {include_done}");
            let first = get_unscheduled(&app, t, &query).await;
            assert_eq!(first["total"], old.len() as u64, "{members:?}");
        }
    }
    // 対照: 混在の fixture で各選び方の数が違うこと（絞りが効いていなければ揃ってしまう）
    assert_eq!(get_unscheduled_count(&app, t, "").await, 6);
    assert_eq!(
        get_unscheduled_count(&app, t, "include_unassigned=true").await,
        2
    );
    assert_eq!(
        get_unscheduled_count(&app, t, &format!("user_id={}", c.id)).await,
        1
    );
    assert_eq!(assigned.len(), 6);
}

#[tokio::test]
async fn unscheduled_count_follows_project_visibility() {
    let mut app = TestApp::new().await;
    let (owner, tp, todo, _) = setup(&mut app).await;
    let t = tp.tenant_id;
    let viewer = app.insert_user_default().await;
    execute_sql(
        &app.state.db,
        "INSERT INTO tenant_members (id,tenant_id,user_id,role) VALUES ($1,$2,$3,'Member')",
        vec![Uuid::new_v4().into(), t.into(), viewer.id.into()],
    )
    .await;
    let restricted = insert_extra_project(&app, t).await;
    let restricted_todo = status(&app, restricted, false).await;
    execute_sql(
        &app.state.db,
        "UPDATE projects SET inherit_tenant_members = false WHERE id = $1",
        vec![restricted.into()],
    )
    .await;
    task(&app, tp.project_id, todo, owner.id, None, None, None).await;
    task(
        &app,
        restricted,
        restricted_todo,
        owner.id,
        None,
        None,
        None,
    )
    .await;

    // オーナーは両方、テナントのメンバーは見えるプロジェクトの分だけ。一覧の total と同じ数
    assert_eq!(get_unscheduled_count(&app, t, "").await, 2);
    assert_eq!(get_unscheduled(&app, t, "").await["total"], 2);
    assert_eq!(
        get_unscheduled_count(&app, t, &format!("project_id={restricted}")).await,
        1
    );
    app.login_session_no_content(&viewer.email, &viewer.password)
        .await;
    assert_eq!(get_unscheduled_count(&app, t, "").await, 1);
    assert_eq!(get_unscheduled(&app, t, "").await["total"], 1);
    // 見えないプロジェクトを指名しても 0
    assert_eq!(
        get_unscheduled_count(&app, t, &format!("project_id={restricted}")).await,
        0
    );

    // PAT: read:task が要る（一覧と同じ）。プロジェクト束縛付きは 403
    let no_task = app
        .insert_pat(viewer.id, t, vec![Scope::ReadProject], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&unscheduled_count_url(t, ""), &no_task)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let read_task = app
        .insert_pat(viewer.id, t, vec![Scope::ReadTask], None)
        .await;
    let res = app
        .get_with_bearer(&unscheduled_count_url(t, ""), &read_task)
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.json::<Value>().await.unwrap()["total"], 1);
    let bound = app
        .insert_pat(
            viewer.id,
            t,
            vec![Scope::ReadTask],
            Some(vec![tp.project_id]),
        )
        .await;
    assert_eq!(
        app.get_with_bearer(&unscheduled_count_url(t, ""), &bound)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn unscheduled_count_of_1001_is_one_count_and_the_last_page_has_the_last_task() {
    let mut app = TestApp::new().await;
    let (user, tp, todo, _) = setup(&mut app).await;
    let t = tp.tenant_id;
    let mut all = Vec::new();
    for _ in 0..1001 {
        all.push(task(&app, tp.project_id, todo, user.id, None, None, None).await);
    }
    let last = *all.iter().max().unwrap();

    // 件数の口: 件数を数える文は一つで、タスクの行・担当者・利用者は引かない
    app.clear_sql_log();
    let started = std::time::Instant::now();
    let res = app.get_with_session(&unscheduled_count_url(t, "")).await;
    assert_eq!(res.status(), StatusCode::OK);
    let count_body = res.bytes().await.unwrap();
    let count_ms = started.elapsed().as_millis();
    let sql = app.sql_since_clear();
    let count = |needle: &str| sql.iter().filter(|s| s.contains(needle)).count();
    assert_eq!(count("num_items"), 1, "{sql:#?}");
    assert_eq!(count(r#"FROM "task_assignees""#), 0, "{sql:#?}");
    // 本人の確かめで users を一度引くのは別（担当者の一覧は id の IN で引く）
    assert_eq!(
        count(r#"FROM "users" WHERE "users"."id" IN"#),
        0,
        "{sql:#?}"
    );
    let total = serde_json::from_slice::<Value>(&count_body).unwrap()["total"].clone();
    assert_eq!(total, 1001);

    // 一覧: 200 件ずつ 6 ページ。最後のページは 1 件で、最大の id のタスク
    let mut pages = Vec::new();
    let mut query = "limit=200".to_owned();
    let mut list_bytes = 0usize;
    let mut seen = Vec::new();
    let mut page_ms = Vec::new();
    loop {
        app.clear_sql_log();
        let started = std::time::Instant::now();
        let res = app.get_with_session(&unscheduled_url(t, &query)).await;
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.bytes().await.unwrap();
        page_ms.push(started.elapsed().as_millis());
        list_bytes += bytes.len();
        // 一覧はページごとに件数も数え直す（既存の答えのまま）
        assert_eq!(
            app.sql_since_clear()
                .iter()
                .filter(|s| s.contains("num_items"))
                .count(),
            1
        );
        let page: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page["total"], 1001);
        pages.push(page["tasks"].as_array().unwrap().len());
        seen.extend(ids(&page));
        match page["next_cursor"].as_str() {
            Some(c) => query = format!("limit=200&cursor={c}"),
            None => break,
        }
    }
    assert_eq!(pages, vec![200, 200, 200, 200, 200, 1]);
    assert_eq!(seen.last().unwrap(), &last.to_string());
    assert_eq!(seen.len(), 1001);
    eprintln!(
        "MEASURE unscheduled 1001: count_bytes={} count_ms={} list_pages={} list_bytes={} page_ms={:?}",
        count_body.len(),
        count_ms,
        pages.len(),
        list_bytes,
        page_ms
    );
}
