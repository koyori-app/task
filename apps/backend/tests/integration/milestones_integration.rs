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

    // 更新: 名前の変更と説明の消去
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
