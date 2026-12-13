use std::collections::HashSet;
use std::time::Duration;

use crate::common::{TestApp, TestTenantProject};
use axum::http::StatusCode;
use entity::project_statuses::StatusCategory;
use entity::{project_statuses, projects, task_assignees, tasks};
use sea_orm::sea_query::LockType;
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, TransactionTrait,
};
use uuid::Uuid;

async fn create_status(
    app: &TestApp,
    tp: &TestTenantProject,
    name: &str,
    is_default: bool,
    is_done_state: bool,
) -> Uuid {
    let response = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({
                "name": name,
                "color": "#336699",
                "position": if is_done_state { 0 } else { 1 },
                "is_default": is_default,
                "category": if is_done_state { "done" } else { "todo" },
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn create_task(app: &TestApp, tp: &TestTenantProject, status_id: Uuid, title: &str) -> Uuid {
    let response = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/tasks",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({ "title": title, "status_id": status_id }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    response.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn setup() -> (TestApp, TestTenantProject, Uuid, Uuid, Uuid, Uuid) {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let old_done_id = create_status(&app, &tp, "Done", false, true).await;
    let next_done_id = create_status(&app, &tp, "Reviewed", true, false).await;
    let old_task_id = create_task(&app, &tp, old_done_id, "Already done").await;
    let next_task_id = create_task(&app, &tp, next_done_id, "Ready to finish").await;
    (
        app,
        tp,
        old_done_id,
        next_done_id,
        old_task_id,
        next_task_id,
    )
}

async fn switch_done(app: &TestApp, tp: &TestTenantProject, status_id: Uuid) -> StatusCode {
    app.put_json_with_session(
        &format!(
            "/v1/tenants/{}/projects/{}/statuses/{status_id}",
            tp.tenant_id, tp.project_id
        ),
        serde_json::json!({ "category": "done" }),
    )
    .await
    .status()
}

async fn update_status(
    app: &TestApp,
    tp: &TestTenantProject,
    status_id: Uuid,
    payload: serde_json::Value,
) -> StatusCode {
    app.put_json_with_session(
        &format!(
            "/v1/tenants/{}/projects/{}/statuses/{status_id}",
            tp.tenant_id, tp.project_id
        ),
        payload,
    )
    .await
    .status()
}

async fn delete_status(app: &TestApp, tp: &TestTenantProject, status_id: Uuid) -> StatusCode {
    app.delete_with_session(&format!(
        "/v1/tenants/{}/projects/{}/statuses/{status_id}",
        tp.tenant_id, tp.project_id
    ))
    .await
    .status()
}

/// DB の行から読んだステータス。既定の 2 つはプロジェクトの行の参照から引く
struct StatusRow {
    id: Uuid,
    position: i16,
    category: StatusCategory,
    is_default: bool,
    is_done_state: bool,
    is_default_done: bool,
}

async fn project_statuses(app: &TestApp, tp: &TestTenantProject) -> Vec<StatusRow> {
    status_rows(app, tp.project_id).await
}

async fn status_rows(app: &TestApp, project_id: Uuid) -> Vec<StatusRow> {
    let project = projects::Entity::find_by_id(project_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    project_statuses::Entity::find()
        .filter(project_statuses::Column::ProjectId.eq(project_id))
        .all(&app.state.db)
        .await
        .unwrap()
        .into_iter()
        .map(|status| StatusRow {
            id: status.id,
            position: status.position,
            category: status.category,
            is_default: project.default_status_id == Some(status.id),
            is_done_state: status.is_done(),
            is_default_done: project.default_done_status_id == Some(status.id),
        })
        .collect()
}

async fn status_row(app: &TestApp, id: Uuid) -> StatusRow {
    let project_id = project_statuses::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .project_id;
    status_rows(app, project_id)
        .await
        .into_iter()
        .find(|status| status.id == id)
        .unwrap()
}

async fn remove_done(
    app: &TestApp,
    tp: &TestTenantProject,
    id: Uuid,
    migrate_to: Uuid,
    delete: bool,
) -> StatusCode {
    if delete {
        app.delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}/statuses/{id}?migrate_to_status_id={migrate_to}",
            tp.tenant_id, tp.project_id
        ))
        .await
        .status()
    } else {
        update_status(app, tp, id, serde_json::json!({ "category": "todo" })).await
    }
}

async fn assert_default_done(app: &TestApp, tp: &TestTenantProject, expected: Uuid) {
    let statuses = project_statuses(app, tp).await;
    let marked: Vec<_> = statuses.iter().filter(|s| s.is_default_done).collect();
    assert_eq!(marked.len(), 1);
    assert_eq!(marked[0].id, expected);
    assert!(marked[0].is_done_state);
}

#[tokio::test]
async fn removing_default_done_persists_the_fallback_across_inserts_and_reorders() {
    for delete in [false, true] {
        let (app, tp, old_done, _default, _old_task, _next_task) = setup().await;
        let first = create_status(&app, &tp, "Released", false, true).await;
        let second = create_status(&app, &tp, "Archived", false, true).await;
        let later = create_status(&app, &tp, "Later", false, true).await;
        for (id, position) in [(first, 9), (second, 9), (later, 20)] {
            assert_eq!(
                update_status(&app, &tp, id, serde_json::json!({ "position": position })).await,
                StatusCode::OK
            );
        }
        let expected = first.min(second);
        assert_eq!(
            remove_done(&app, &tp, old_done, expected, delete).await,
            if delete {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::OK
            }
        );
        assert_default_done(&app, &tp, expected).await;

        // A newly inserted Done state sorts before the replacement, but must not take its mark.
        let inserted = create_status(&app, &tp, "No Planning", false, true).await;
        assert_default_done(&app, &tp, expected).await;
        let mut ids: Vec<_> = project_statuses(&app, &tp)
            .await
            .iter()
            .map(|s| s.id)
            .collect();
        ids.sort_by_key(|id| (*id != inserted, *id));
        assert_eq!(
            reorder(&app, &tp, &serde_json::json!(ids)).await,
            StatusCode::OK
        );
        assert_default_done(&app, &tp, expected).await;

        // Removing another Done state preserves the explicit choice even if it is no longer first.
        assert_eq!(
            remove_done(&app, &tp, later, expected, delete).await,
            if delete {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::OK
            }
        );
        assert_default_done(&app, &tp, expected).await;
    }
}

#[tokio::test]
async fn replacement_failure_rolls_back_status_removal_and_task_changes() {
    for delete in [false, true] {
        let (app, tp, old_done, _default, old_task, _next_task) = setup().await;
        let replacement = create_status(&app, &tp, "Released", false, true).await;
        let before = tasks::Entity::find_by_id(old_task)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap();
        let suffix = Uuid::new_v4().simple().to_string();
        let function = format!("fail_default_replacement_{suffix}");
        let trigger = format!("fail_default_replacement_trigger_{suffix}");
        app.state
            .db
            .execute_unprepared(&format!(
                "CREATE FUNCTION {function}() RETURNS trigger AS $$
             BEGIN RAISE EXCEPTION 'forced replacement failure'; END;
             $$ LANGUAGE plpgsql;
             CREATE TRIGGER {trigger} BEFORE UPDATE OF default_done_status_id ON projects
             FOR EACH ROW WHEN (NEW.default_done_status_id = '{replacement}'::uuid)
             EXECUTE FUNCTION {function}();"
            ))
            .await
            .unwrap();

        let result = remove_done(&app, &tp, old_done, replacement, delete).await;
        app.state
            .db
            .execute_unprepared(&format!(
                "DROP TRIGGER {trigger} ON projects; DROP FUNCTION {function}();"
            ))
            .await
            .unwrap();
        assert_eq!(result, StatusCode::INTERNAL_SERVER_ERROR);
        assert_default_done(&app, &tp, old_done).await;
        let after = tasks::Entity::find_by_id(old_task)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.status_id, before.status_id);
        assert_eq!(after.completed_at, before.completed_at);
    }
}

#[tokio::test]
async fn deleting_done_waits_for_the_project_lock_and_serializes_with_demotion() {
    let (app, tp, old_done, default, _old_task, _next_task) = setup().await;
    let second = create_status(&app, &tp, "Released", false, true).await;
    let last = create_status(&app, &tp, "Archived", false, true).await;
    let lock_txn = app.state.db.begin().await.unwrap();
    projects::Entity::find_by_id(tp.project_id)
        .lock(LockType::Update)
        .one(&lock_txn)
        .await
        .unwrap()
        .unwrap();
    let client = app.session_client();
    let url = format!(
        "{}/v1/tenants/{}/projects/{}/statuses/{old_done}?migrate_to_status_id={default}",
        app.base_url(),
        tp.tenant_id,
        tp.project_id
    );
    let deleting = tokio::spawn(async move { client.delete(url).send().await.unwrap() });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !deleting.is_finished(),
        "delete must wait for the project row lock"
    );
    let client = app.session_client();
    let url = format!(
        "{}/v1/tenants/{}/projects/{}/statuses/{second}",
        app.base_url(),
        tp.tenant_id,
        tp.project_id
    );
    let demoting = tokio::spawn(async move {
        client
            .put(url)
            .json(&serde_json::json!({ "category": "todo" }))
            .send()
            .await
            .unwrap()
    });
    lock_txn.commit().await.unwrap();
    let (deleted, demoted) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(deleting, demoting)
    })
    .await
    .unwrap();
    assert_eq!(deleted.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(demoted.unwrap().status(), StatusCode::OK);
    assert_default_done(&app, &tp, last).await;
}

#[tokio::test]
async fn creating_another_done_status_keeps_the_existing_one() {
    let (app, tp, old_done_id, _default_id, old_task_id, _next_task_id) = setup().await;

    let new_done_id = create_status(&app, &tp, "Released", false, true).await;
    let statuses = project_statuses(&app, &tp).await;
    let done_ids: HashSet<Uuid> = statuses
        .iter()
        .filter(|status| status.is_done_state)
        .map(|status| status.id)
        .collect();

    assert_eq!(done_ids, HashSet::from([old_done_id, new_done_id]));
    // 既定の完了は明示しない限り移らない。
    let default_done: Vec<_> = statuses
        .iter()
        .filter(|status| status.is_default_done)
        .collect();
    assert_eq!(default_done.len(), 1);
    assert_eq!(default_done[0].id, old_done_id);

    // 先に完了していたタスクは完了のまま。
    let old_task = tasks::Entity::find_by_id(old_task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old_task.status_id, old_done_id);
    assert!(old_task.completed_at.is_some());
}

#[tokio::test]
async fn creating_a_default_done_status_moves_the_mark_from_the_previous_one() {
    let (app, tp, old_done_id, _default_id, _old_task_id, _next_task_id) = setup().await;

    let response = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({
                "name": "Released",
                "color": "#336699",
                "position": 2,
                "category": "done",
                "is_default_done": true,
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let new_done_id: Uuid = response.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let statuses = project_statuses(&app, &tp).await;
    let default_done: Vec<_> = statuses
        .iter()
        .filter(|status| status.is_default_done)
        .collect();
    assert_eq!(default_done.len(), 1);
    assert_eq!(default_done[0].id, new_done_id);
    // 印が移っただけで、元の完了ステータスは完了のまま。
    assert!(
        statuses
            .iter()
            .find(|status| status.id == old_done_id)
            .unwrap()
            .is_done_state
    );
}

#[tokio::test]
async fn updating_a_done_status_moves_the_default_done_mark_from_the_previous_one() {
    let (app, tp, first_done_id, _default_id, _old_task_id, _next_task_id) = setup().await;
    let second_done_id = create_status(&app, &tp, "No Planning", false, true).await;

    assert_eq!(
        update_status(
            &app,
            &tp,
            second_done_id,
            serde_json::json!({ "is_default_done": true }),
        )
        .await,
        StatusCode::OK
    );

    assert_default_done(&app, &tp, second_done_id).await;
    // 印が移っただけで、元の完了ステータスは完了のまま。
    let first_done = status_row(&app, first_done_id).await;
    assert!(first_done.is_done_state);
    assert!(!first_done.is_default_done);
}

#[tokio::test]
async fn default_done_cannot_be_given_to_a_status_that_is_not_done() {
    let (app, tp, _old_done_id, default_id, _old_task_id, _next_task_id) = setup().await;

    let response = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({
                "name": "Released",
                "color": "#336699",
                "position": 2,
                "category": "todo",
                "is_default_done": true,
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    assert_eq!(
        update_status(
            &app,
            &tp,
            default_id,
            serde_json::json!({ "is_default_done": true }),
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    assert!(!status_row(&app, default_id).await.is_default_done);
}

#[tokio::test]
async fn concurrent_create_status_api_calls_cannot_create_multiple_default_done_statuses() {
    let (app, tp, _old_done_id, _default_id, _old_task_id, _next_task_id) = setup().await;

    let base = app.base_url();
    let client = app.client().clone();
    let path = format!(
        "{base}/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let released = serde_json::json!({
        "name": "Released",
        "color": "#336699",
        "position": 2,
        "is_default": false,
        "category": "done",
        "is_default_done": true,
    });
    let archived = serde_json::json!({
        "name": "Archived",
        "color": "#336699",
        "position": 3,
        "is_default": false,
        "category": "done",
        "is_default_done": true,
    });
    let (first, second) = tokio::join!(
        client.post(&path).json(&released).send(),
        client.post(&path).json(&archived).send(),
    );
    let first = first.expect("create Released concurrently");
    let second = second.expect("create Archived concurrently");
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(second.status(), StatusCode::CREATED);
    let first_created_id: Uuid = first.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let second_created_id: Uuid = second.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let statuses = project_statuses(&app, &tp).await;
    let default_done: Vec<_> = statuses
        .iter()
        .filter(|status| status.is_default_done)
        .collect();

    // 完了ステータスは 3 つ並ぶが、既定の完了は 1 つだけ。
    assert_eq!(
        statuses
            .iter()
            .filter(|status| status.is_done_state)
            .count(),
        3
    );
    assert_eq!(default_done.len(), 1);
    assert!([first_created_id, second_created_id].contains(&default_done[0].id));
    assert_ne!(first_created_id, second_created_id);
}

#[tokio::test]
async fn creating_default_status_still_replaces_the_existing_default() {
    let (app, tp, _old_done_id, old_default_id, _old_task_id, _next_task_id) = setup().await;

    let new_default_id = create_status(&app, &tp, "Backlog", true, false).await;
    let statuses = project_statuses(&app, &tp).await;
    let default_statuses: Vec<_> = statuses.iter().filter(|status| status.is_default).collect();

    assert_eq!(default_statuses.len(), 1);
    assert_eq!(default_statuses[0].id, new_default_id);
    assert!(
        !statuses
            .iter()
            .find(|status| status.id == old_default_id)
            .unwrap()
            .is_default
    );
}

/// 既定の印は「別のものへ移す」ことしかできない。外せると印の無い状態になる。
#[tokio::test]
async fn the_current_default_marks_cannot_be_explicitly_unset() {
    let (app, tp, done_id, default_id, _old_task_id, _next_task_id) = setup().await;

    for (status_id, field) in [(default_id, "is_default"), (done_id, "is_default_done")] {
        assert_eq!(
            update_status(&app, &tp, status_id, serde_json::json!({ field: false })).await,
            StatusCode::BAD_REQUEST,
            "{field}"
        );
        let status = status_row(&app, status_id).await;
        let still_marked = if field == "is_default" {
            status.is_default
        } else {
            status.is_default_done
        };
        assert!(still_marked, "{field}");
    }
}

#[tokio::test]
async fn the_last_done_status_cannot_be_unset_and_completion_is_preserved() {
    let (app, tp, done_id, _next_done_id, done_task_id, _next_task_id) = setup().await;
    let completed_at_before = tasks::Entity::find_by_id(done_task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .completed_at;
    assert!(completed_at_before.is_some());

    assert_eq!(
        update_status(
            &app,
            &tp,
            done_id,
            serde_json::json!({ "category": "todo" }),
        )
        .await,
        StatusCode::BAD_REQUEST
    );

    let done = status_row(&app, done_id).await;
    let done_task = tasks::Entity::find_by_id(done_task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert!(done.is_done_state);
    assert_eq!(done_task.completed_at, completed_at_before);
}

#[tokio::test]
async fn unsetting_one_of_several_done_statuses_clears_its_task_completion() {
    let (app, tp, first_done_id, _default_id, first_task_id, _next_task_id) = setup().await;
    let second_done_id = create_status(&app, &tp, "No Planning", false, true).await;
    let second_task_id = create_task(&app, &tp, second_done_id, "Not going to happen").await;
    assert!(
        tasks::Entity::find_by_id(second_task_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .completed_at
            .is_some()
    );

    assert_eq!(
        update_status(
            &app,
            &tp,
            second_done_id,
            serde_json::json!({ "category": "todo" }),
        )
        .await,
        StatusCode::OK
    );

    let second_done = status_row(&app, second_done_id).await;
    assert!(!second_done.is_done_state);
    assert!(!second_done.is_default_done);
    // 完了でなくなったステータスのタスクだけ完了が外れる。
    assert!(
        tasks::Entity::find_by_id(second_task_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .completed_at
            .is_none()
    );
    assert!(
        tasks::Entity::find_by_id(first_task_id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .completed_at
            .is_some()
    );
    assert!(status_row(&app, first_done_id).await.is_done_state);
}

/// 唯一の完了ステータスも既定ステータスも消せない。消せると、完了にできない /
/// 新規タスクの置き場が無いプロジェクトが作れてしまう。
#[tokio::test]
async fn the_only_done_status_and_the_default_status_cannot_be_deleted() {
    let (app, tp, done_id, default_id, _old_task_id, _next_task_id) = setup().await;

    for status_id in [done_id, default_id] {
        assert_eq!(
            delete_status(&app, &tp, status_id).await,
            StatusCode::BAD_REQUEST,
            "{status_id}"
        );
        assert!(
            project_statuses::Entity::find_by_id(status_id)
                .one(&app.state.db)
                .await
                .unwrap()
                .is_some(),
            "{status_id}"
        );
    }
}

#[tokio::test]
async fn promoting_a_second_done_status_completes_its_tasks_and_keeps_the_first() {
    let (app, tp, old_done_id, next_done_id, old_task_id, next_task_id) = setup().await;

    assert_eq!(switch_done(&app, &tp, next_done_id).await, StatusCode::OK);

    let done_statuses: Vec<StatusRow> = project_statuses(&app, &tp)
        .await
        .into_iter()
        .filter(|status| status.is_done_state)
        .collect();
    let done_ids: HashSet<Uuid> = done_statuses.iter().map(|status| status.id).collect();
    assert_eq!(done_ids, HashSet::from([old_done_id, next_done_id]));
    // 既定の完了は元のまま。
    let default_done: Vec<_> = done_statuses
        .iter()
        .filter(|status| status.is_default_done)
        .collect();
    assert_eq!(default_done.len(), 1);
    assert_eq!(default_done[0].id, old_done_id);

    let old_task = tasks::Entity::find_by_id(old_task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let next_task = tasks::Entity::find_by_id(next_task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(old_task.status_id, old_done_id);
    assert!(old_task.completed_at.is_some());
    assert!(next_task.completed_at.is_some());
}

#[tokio::test]
async fn promoting_a_done_status_rolls_back_flags_and_task_timestamps_on_partial_failure() {
    let (app, tp, old_done_id, next_done_id, old_task_id, next_task_id) = setup().await;
    let suffix = Uuid::new_v4().simple().to_string();
    let function_name = format!("fail_done_switch_{suffix}");
    let trigger_name = format!("fail_done_switch_trigger_{suffix}");
    app.state
        .db
        .execute_unprepared(&format!(
            r#"
            CREATE FUNCTION {function_name}() RETURNS trigger AS $$
            BEGIN
                RAISE EXCEPTION 'forced done switch failure';
            END;
            $$ LANGUAGE plpgsql;
            CREATE TRIGGER {trigger_name}
            BEFORE UPDATE OF category ON project_statuses
            FOR EACH ROW
            WHEN (NEW.id = '{next_done_id}'::uuid AND NEW.category = 'done')
            EXECUTE FUNCTION {function_name}();
            "#
        ))
        .await
        .unwrap();

    let status = switch_done(&app, &tp, next_done_id).await;

    app.state
        .db
        .execute_unprepared(&format!(
            "DROP TRIGGER {trigger_name} ON project_statuses; DROP FUNCTION {function_name}();"
        ))
        .await
        .unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);

    let old_done = status_row(&app, old_done_id).await;
    let next_done = status_row(&app, next_done_id).await;
    assert!(old_done.is_done_state);
    assert!(!next_done.is_done_state);

    let old_task = tasks::Entity::find_by_id(old_task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let next_task = tasks::Entity::find_by_id(next_task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert!(old_task.completed_at.is_some());
    assert!(next_task.completed_at.is_none());
}

async fn reorder(app: &TestApp, tp: &TestTenantProject, ids: &serde_json::Value) -> StatusCode {
    app.put_json_with_session(
        &format!(
            "/v1/tenants/{}/projects/{}/statuses/reorder",
            tp.tenant_id, tp.project_id
        ),
        serde_json::json!({ "ids": ids }),
    )
    .await
    .status()
}

#[tokio::test]
async fn reorder_reassigns_positions_for_the_whole_set() {
    let (app, tp, _old_done_id, _default_id, _old_task_id, _next_task_id) = setup().await;
    create_status(&app, &tp, "Backlog", false, false).await;
    create_status(&app, &tp, "In Progress", false, false).await;

    // Request a genuinely different order (reverse of the current one).
    let mut ids: Vec<Uuid> = project_statuses(&app, &tp)
        .await
        .iter()
        .map(|status| status.id)
        .collect();
    ids.reverse();
    assert!(ids.len() >= 2);

    let response = app
        .put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses/reorder",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({ "ids": ids }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    // The response is ordered by the requested sequence with 0-based positions.
    let body: Vec<serde_json::Value> = response.json().await.unwrap();
    let returned_ids: Vec<Uuid> = body
        .iter()
        .map(|status| status["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(returned_ids, ids);
    for (pos, status) in body.iter().enumerate() {
        assert_eq!(status["position"].as_i64().unwrap(), pos as i64);
    }

    // The database reflects the same reassignment.
    let after = project_statuses(&app, &tp).await;
    assert_eq!(after.len(), ids.len());
    for (pos, id) in ids.iter().enumerate() {
        let status = after.iter().find(|status| status.id == *id).unwrap();
        assert_eq!(status.position, pos as i16);
    }
}

#[tokio::test]
async fn reorder_rejects_wrong_length() {
    let (app, tp, old_done_id, _default_id, _old_task_id, _next_task_id) = setup().await;

    // Fewer ids than the project owns must be rejected without touching positions.
    let before = project_statuses(&app, &tp).await;
    assert_eq!(
        reorder(&app, &tp, &serde_json::json!([old_done_id])).await,
        StatusCode::BAD_REQUEST
    );
    let after = project_statuses(&app, &tp).await;
    for old in &before {
        let now = after.iter().find(|status| status.id == old.id).unwrap();
        assert_eq!(now.position, old.position);
    }
}

#[tokio::test]
async fn reorder_rejects_duplicate_or_unknown_ids() {
    let (app, tp, old_done_id, default_id, _old_task_id, _next_task_id) = setup().await;

    // Right length, but a duplicated id (and thus a missing one).
    assert_eq!(
        reorder(&app, &tp, &serde_json::json!([old_done_id, old_done_id])).await,
        StatusCode::BAD_REQUEST
    );

    // Right length, but one id does not belong to this project.
    let foreign = Uuid::new_v4();
    assert_eq!(
        reorder(&app, &tp, &serde_json::json!([default_id, foreign])).await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn reorder_rejects_an_empty_list() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    // insert_tenant_project はステータスを作らない。0 件同士で件数の検査を通り、
    // WHEN の無い CASE が構文エラーになって 500 だった。
    let tp = app.insert_tenant_project(user.id).await;
    assert!(project_statuses(&app, &tp).await.is_empty());

    let response = app
        .put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses/reorder",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({ "ids": [] }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        serde_json::json!({ "message": "bad-request" })
    );

    // 対照: ステータスがあっても空の入力は 400 のまま、全件を渡す並べ替えは通る。
    let backlog = create_status(&app, &tp, "Backlog", false, false).await;
    let in_progress = create_status(&app, &tp, "In Progress", false, false).await;
    assert_eq!(
        reorder(&app, &tp, &serde_json::json!([])).await,
        StatusCode::BAD_REQUEST
    );

    let ids = vec![in_progress, backlog];
    let response = app
        .put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses/reorder",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({ "ids": ids }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Vec<serde_json::Value> = response.json().await.unwrap();
    let returned_ids: Vec<Uuid> = body
        .iter()
        .map(|status| status["id"].as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(returned_ids, ids);
    for (pos, status) in body.iter().enumerate() {
        assert_eq!(status["position"].as_i64().unwrap(), pos as i64);
    }
}

#[tokio::test]
async fn reorder_waits_for_the_project_row_lock() {
    let (app, tp, _old_done_id, _next_done_id, _old_task_id, _next_task_id) = setup().await;
    create_status(&app, &tp, "Backlog", false, false).await;
    create_status(&app, &tp, "In Progress", false, false).await;

    // Request the reverse of the current order so positions genuinely move.
    let mut ids: Vec<Uuid> = project_statuses(&app, &tp)
        .await
        .iter()
        .map(|status| status.id)
        .collect();
    ids.reverse();
    assert!(ids.len() >= 2);

    // Hold the project row that reorder_statuses locks first (FOR UPDATE) in a
    // separate test transaction, so the handler must wait on that same row.
    let lock_txn = app.state.db.begin().await.expect("begin lock txn");
    projects::Entity::find_by_id(tp.project_id)
        .lock(LockType::Update)
        .one(&lock_txn)
        .await
        .expect("lock query")
        .expect("project row exists");

    // Fire reorder on a cookie-sharing clone of the session client from another task.
    let client = app.session_client();
    let url = format!(
        "{}/v1/tenants/{}/projects/{}/statuses/reorder",
        app.base_url(),
        tp.tenant_id,
        tp.project_id
    );
    let body = serde_json::json!({ "ids": ids });
    let reorder_task =
        tokio::spawn(async move { client.put(url).json(&body).send().await.expect("reorder") });

    // While the lock is held, reorder cannot complete: FOR UPDATE blocks
    // deterministically until the row is released, so this wait is not racy.
    // If the FOR UPDATE lock were removed, reorder would finish here and this
    // assertion would fail — that is exactly the regression this test guards.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !reorder_task.is_finished(),
        "reorder must block while the project row is locked"
    );

    // Releasing the lock lets reorder proceed to completion.
    lock_txn.commit().await.expect("release lock");

    let response = tokio::time::timeout(Duration::from_secs(10), reorder_task)
        .await
        .expect("reorder must finish after the lock is released")
        .expect("reorder task join");
    assert_eq!(response.status(), StatusCode::OK);

    // The serialized result matches the requested order and positions stay a
    // gap-free bijection over 0..n.
    let after = project_statuses(&app, &tp).await;
    assert_eq!(after.len(), ids.len());
    for (pos, id) in ids.iter().enumerate() {
        let status = after.iter().find(|status| status.id == *id).unwrap();
        assert_eq!(status.position, pos as i16);
    }
    let positions: HashSet<i16> = after.iter().map(|status| status.position).collect();
    assert_eq!(
        positions.len(),
        after.len(),
        "positions must remain a bijection with no gaps or duplicates"
    );
}

/// 担当者全員の完了が必要なタスクに、完了済みの担当者を 1 人付ける。
async fn give_completed_assignee(app: &TestApp, task_id: Uuid) {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    let owner = tasks::Entity::find_by_id(task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .created_by;
    let mut active: tasks::ActiveModel = tasks::Entity::find_by_id(task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    active.require_all_assignees_done = Set(true);
    active.update(&app.state.db).await.unwrap();
    task_assignees::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task_id),
        user_id: Set(owner),
        role: Set("assignee".into()),
        assigned_at: Set(chrono::Utc::now().into()),
        completed_at: Set(Some(chrono::Utc::now().into())),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

async fn completed_assignees(app: &TestApp, task_id: Uuid) -> u64 {
    use sea_orm::PaginatorTrait;
    task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task_id))
        .filter(task_assignees::Column::CompletedAt.is_not_null())
        .count(&app.state.db)
        .await
        .unwrap()
}

/// 完了ステータスでなくなる（フラグを外す・削除して未完了へ移す）と、そこに居たタスクの
/// 担当者の完了が消える。別の完了ステータスに居るタスクは触らない。
#[tokio::test]
async fn leaving_done_state_clears_assignee_completions() {
    for delete in [false, true] {
        let (app, tp, old_done, default, old_task, _next_task) = setup().await;
        let other_done = create_status(&app, &tp, "Released", false, true).await;
        let other_task = create_task(&app, &tp, other_done, "Stays done").await;
        give_completed_assignee(&app, old_task).await;
        give_completed_assignee(&app, other_task).await;

        let result = remove_done(&app, &tp, old_done, default, delete).await;
        assert!(result.is_success(), "delete={delete}: {result}");
        assert_eq!(
            completed_assignees(&app, old_task).await,
            0,
            "delete={delete}"
        );
        assert_eq!(
            completed_assignees(&app, other_task).await,
            1,
            "delete={delete}"
        );
    }
}

async fn post_status(
    app: &TestApp,
    tp: &TestTenantProject,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            body,
        )
        .await;
    let status = response.status();
    (status, response.json().await.unwrap_or_default())
}

fn id_of(body: &serde_json::Value) -> Uuid {
    body["id"].as_str().unwrap().parse().unwrap()
}

async fn new_project() -> (TestApp, TestTenantProject) {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    (app, tp)
}

#[tokio::test]
async fn category_defaults_to_todo_and_the_first_done_becomes_the_default_done() {
    let (app, tp) = new_project().await;

    let (status, todo) = post_status(
        &app,
        &tp,
        serde_json::json!({ "name": "Todo", "color": "#123456", "position": 0 }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(todo["category"], "todo");
    assert_eq!(todo["is_done_state"], false);
    assert_eq!(todo["is_default_done"], false);

    // 既定の完了は完了ステータスにしか付けられない
    for category in ["todo", "in_progress", "review"] {
        let (status, _) = post_status(
            &app,
            &tp,
            serde_json::json!({
                "name": "Invalid", "color": "#123456", "position": 1,
                "category": category, "is_default_done": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{category}");
    }
    let (status, _) = post_status(
        &app,
        &tp,
        serde_json::json!({ "name": "Invalid", "color": "#123456", "position": 1, "category": "blocked" }),
    )
    .await;
    assert!(status.is_client_error(), "{status}");
    assert_eq!(project_statuses(&app, &tp).await.len(), 1);

    // 対照: 1 つ目の完了は、頼まなくても既定の完了になる
    let (status, done) = post_status(
        &app,
        &tp,
        serde_json::json!({ "name": "Done", "color": "#123456", "position": 1, "category": "done" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(done["category"], "done");
    assert_eq!(done["is_done_state"], true);
    assert_eq!(done["is_default_done"], true);
    assert_default_done(&app, &tp, id_of(&done)).await;

    // 2 つ目の完了は、明示したときだけ既定の完了を取る
    let (status, closed) = post_status(
        &app,
        &tp,
        serde_json::json!({
            "name": "Closed", "color": "#123456", "position": 2,
            "category": "done", "is_default_done": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(closed["is_default_done"], true);
    assert_default_done(&app, &tp, id_of(&closed)).await;
}

/// 修正前は作業中・レビュー待ちがプロジェクトに 1 つまでで、2 つ目を付けると 1 つ目から外れた。
#[tokio::test]
async fn a_project_can_hold_several_statuses_of_the_same_category() {
    let (app, tp, _done, first, _, _) = setup().await;
    let second = create_status(&app, &tp, "QA", false, false).await;

    for category in ["review", "in_progress"] {
        for id in [first, second] {
            let response = app
                .put_json_with_session(
                    &format!(
                        "/v1/tenants/{}/projects/{}/statuses/{id}",
                        tp.tenant_id, tp.project_id
                    ),
                    serde_json::json!({ "category": category }),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.json::<serde_json::Value>().await.unwrap()["category"],
                category
            );
        }
        let (status, created) = post_status(
            &app,
            &tp,
            serde_json::json!({
                "name": format!("More {category}"), "color": "#123456", "position": 4,
                "category": category
            }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        let expected: StatusCategory = serde_json::from_value(serde_json::json!(category)).unwrap();
        let rows = project_statuses(&app, &tp).await;
        for id in [first, second, id_of(&created)] {
            let row = rows.iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.category, expected, "{category}");
        }
        // 2 つ目・3 つ目を足しても、ほかの行の区分は動かない
        assert_eq!(
            rows.iter().filter(|row| row.category == expected).count(),
            3,
            "{category}"
        );
    }
    // 既定は区分を変えても first のまま
    assert!(status_row(&app, first).await.is_default);
}

#[tokio::test]
async fn giving_the_default_to_another_status_takes_it_from_the_previous_one() {
    let (app, tp, _done, old_default, _, _) = setup().await;
    let other = create_status(&app, &tp, "Backlog", false, false).await;

    let response = app
        .put_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses/{other}",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({ "is_default": true }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["is_default"], true);
    assert_eq!(body["category"], "todo");

    // 一覧の応答も、プロジェクトの参照から導いた値を返す
    let listed: Vec<serde_json::Value> = app
        .get_with_session(&format!(
            "/v1/tenants/{}/projects/{}/statuses",
            tp.tenant_id, tp.project_id
        ))
        .await
        .json()
        .await
        .unwrap();
    let defaults: Vec<Uuid> = listed
        .iter()
        .filter(|status| status["is_default"] == true)
        .map(id_of)
        .collect();
    assert_eq!(defaults, [other]);
    assert!(!status_row(&app, old_default).await.is_default);

    // 対照: 既定でなくなった行は消せる。新しい既定は消せない
    assert_eq!(
        delete_status(&app, &tp, other).await,
        StatusCode::BAD_REQUEST
    );
}

/// 旧い名前（`is_done_state` など）は読まない。区分は `category` だけで決まる。
#[tokio::test]
async fn the_removed_flag_names_are_ignored() {
    let (app, tp) = new_project().await;

    let (status, created) = post_status(
        &app,
        &tp,
        serde_json::json!({
            "name": "Legacy", "color": "#123456", "position": 0,
            "is_done_state": true, "is_review_state": true, "is_in_progress_state": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["category"], "todo");
    assert_eq!(created["is_done_state"], false);
    assert!(created.get("is_review_state").is_none());
    assert!(created.get("is_in_progress_state").is_none());

    assert_eq!(
        update_status(
            &app,
            &tp,
            id_of(&created),
            serde_json::json!({ "is_done_state": true })
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        status_row(&app, id_of(&created)).await.category,
        StatusCategory::Todo
    );
}

// 一覧は既定の参照とステータスを同じ時点で読む。2 文で読むと、既定の完了の付け替えの COMMIT を
// またいだ一覧に「完了でない行が既定の完了」の組が出る（窓は 2 文の間だけなので、書き込みを繰り返して当てる）
#[tokio::test]
async fn listing_reads_the_default_pointers_and_the_statuses_at_one_point_in_time() {
    let (app, tp, _old_done, toggled, _old_task, _next_task) = setup().await;
    let url = format!(
        "{}/v1/tenants/{}/projects/{}/statuses",
        app.base_url(),
        tp.tenant_id,
        tp.project_id
    );
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let (client, url) = (app.session_client(), url.clone());
            tokio::spawn(async move {
                loop {
                    let rows: Vec<serde_json::Value> =
                        client.get(&url).send().await.unwrap().json().await.unwrap();
                    let default_done: Vec<_> = rows
                        .iter()
                        .filter(|row| row["is_default_done"] == true)
                        .collect();
                    assert_eq!(default_done.len(), 1, "{rows:?}");
                    assert_eq!(default_done[0]["is_done_state"], true, "{rows:?}");
                }
            })
        })
        .collect();
    for _ in 0..150 {
        let taken = serde_json::json!({ "category": "done", "is_default_done": true });
        assert_eq!(
            update_status(&app, &tp, toggled, taken).await,
            StatusCode::OK
        );
        let back = serde_json::json!({ "category": "todo" });
        assert_eq!(
            update_status(&app, &tp, toggled, back).await,
            StatusCode::OK
        );
    }
    for reader in readers {
        assert!(!reader.is_finished(), "a reader saw a mixed list");
        reader.abort();
    }
}
