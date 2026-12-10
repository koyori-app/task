// テストケースの一覧（docs/dev/features/drive/index.md から移した）
// - Markdown 本文からのタスク参照
//
//! Drive の Markdown 本文の `KEY-N` を task_attachments（source = body）へ結び付ける
//! （TASK-277、docs/dev/features/drive/files.md の「本文からのタスク参照」）。
//!
//! Drive の行を作るので、他の Drive テストと同じ鍵で直列化する
//! （drive_file_content_integration.rs 冒頭のコメント参照）。

use std::collections::HashMap;

use crate::common::{
    TestApp, TestUser, file_id_of, insert_extra_project, upload_drive_file as upload_file,
};
use axum::http::StatusCode;
use chrono::Utc;
use entity::{
    drive_folders, project_members, project_statuses, projects, scopes::Scope, task_attachments,
    tasks,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

struct Project {
    id: Uuid,
    key: String,
    status_id: Uuid,
}

async fn project(app: &TestApp, project_id: Uuid) -> Project {
    let key = projects::Entity::find_by_id(project_id)
        .one(&app.state.db)
        .await
        .expect("load project")
        .expect("project exists")
        .key;
    let status_id = Uuid::new_v4();
    project_statuses::ActiveModel {
        id: Set(status_id),
        project_id: Set(project_id),
        name: Set("Todo".into()),
        color: Set("#336699".into()),
        position: Set(1),
        is_default: Set(true),
        is_done_state: Set(false),
        is_default_done: Set(false),
        is_review_state: Set(false),
        is_in_progress_state: Set(false),
        created_at: Set(Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert status");
    Project {
        id: project_id,
        key,
        status_id,
    }
}

async fn insert_task(app: &TestApp, project: &Project, created_by: Uuid, seq_id: i32) -> Uuid {
    let now = Utc::now();
    tasks::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project.id),
        seq_id: Set(seq_id),
        title: Set(format!("task {seq_id}")),
        description: Set(None),
        status_id: Set(project.status_id),
        priority: Set(tasks::TaskPriority::Medium),
        progress_pct: Set(0),
        parent_task_id: Set(None),
        milestone_id: Set(None),
        sprint_id: Set(None),
        soft_deadline: Set(None),
        hard_deadline: Set(None),
        planned_start_on: Set(None),
        require_all_assignees_done: Set(false),
        task_type_id: Set(None),
        estimated_minutes: Set(None),
        is_archived: Set(false),
        created_by: Set(created_by),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        completed_at: Set(None),
        deleted_at: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert task")
    .id
}

/// 指定ユーザーだけをメンバーにして、プロジェクトをテナント全体から閉じる。
async fn restrict_to(app: &TestApp, project_id: Uuid, user_id: Uuid) {
    crate::common::ensure_tenant_member_for_project(&app.state.db, project_id, user_id).await;
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(project_members::ProjectRole::Member),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project member");
    // TASK-501 より前と同じく、載せた人だけが入れる形にする
    crate::common::stop_inheriting(&app.state.db, project_id).await;
}

async fn login(app: &mut TestApp, user: &TestUser) {
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
}

/// ファイルに結び付いた行（task_id → source）
async fn links(app: &TestApp, file_id: Uuid) -> HashMap<Uuid, String> {
    task_attachments::Entity::find()
        .filter(task_attachments::Column::DriveFileId.eq(file_id))
        .all(&app.state.db)
        .await
        .expect("load attachments")
        .into_iter()
        .map(|row| (row.task_id, row.source))
        .collect()
}

async fn attachment_id(app: &TestApp, task_id: Uuid, file_id: Uuid) -> Uuid {
    task_attachments::Entity::find()
        .filter(task_attachments::Column::TaskId.eq(task_id))
        .filter(task_attachments::Column::DriveFileId.eq(file_id))
        .one(&app.state.db)
        .await
        .expect("load attachment")
        .expect("attachment exists")
        .id
}

async fn put_content(app: &TestApp, tenant_id: Uuid, file_id: Uuid, content: &str) {
    let response = app
        .put_json_with_session(
            &format!("/v1/tenants/{tenant_id}/drive/files/{file_id}/content"),
            serde_json::json!({ "content": content }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "本文更新は成功するはず");
}

fn attachments_path(tenant_id: Uuid, project_id: Uuid, task_id: Uuid) -> String {
    format!("/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{task_id}/attachments")
}

fn tasks_path(tenant_id: Uuid, file_id: Uuid) -> String {
    format!("/v1/tenants/{tenant_id}/drive/files/{file_id}/tasks")
}

fn task_ids_of(body: &serde_json::Value) -> Vec<Uuid> {
    body["tasks"]
        .as_array()
        .expect("tasks array")
        .iter()
        .map(|t| {
            t["task_id"]
                .as_str()
                .expect("task_id")
                .parse()
                .expect("uuid")
        })
        .collect()
}

/// アップロードで body が付き、本文更新で付け直される。manual は本文に負けず、
/// 手動添付で body が manual に昇格する。
#[tokio::test]
#[serial_test::serial(drive)]
async fn body_links_follow_content_and_never_override_manual() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let p = project(&app, tp.project_id).await;
    let t1 = insert_task(&app, &p, owner.id, 1).await;
    let t2 = insert_task(&app, &p, owner.id, 2).await;
    let t3 = insert_task(&app, &p, owner.id, 3).await;
    login(&mut app, &owner).await;
    let key = &p.key;

    let uploaded = upload_file(
        &app,
        tp.tenant_id,
        None,
        "spec.md",
        "text/markdown",
        format!("# 設計\n{key}-1 と {key}-2 を参照").as_bytes(),
    )
    .await;
    let file_id = file_id_of(&uploaded);
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(t1, "body".into()), (t2, "body".into())]),
        "アップロードで本文の参照が body で付く"
    );

    // 手動添付: 新規は 201 manual、body の行は 200 で manual へ昇格
    let attach = app
        .post_json_with_session(
            &attachments_path(tp.tenant_id, p.id, t3),
            serde_json::json!({ "drive_file_id": file_id }),
        )
        .await;
    assert_eq!(attach.status(), StatusCode::CREATED);
    let attach: serde_json::Value = attach.json().await.expect("attach json");
    assert_eq!(attach["source"], "manual");
    let promote = app
        .post_json_with_session(
            &attachments_path(tp.tenant_id, p.id, t1),
            serde_json::json!({ "drive_file_id": file_id }),
        )
        .await;
    assert_eq!(promote.status(), StatusCode::OK, "body の行は昇格する");
    let promote: serde_json::Value = promote.json().await.expect("promote json");
    assert_eq!(promote["source"], "manual");
    let again = app
        .post_json_with_session(
            &attachments_path(tp.tenant_id, p.id, t1),
            serde_json::json!({ "drive_file_id": file_id }),
        )
        .await;
    assert_eq!(
        again.status(),
        StatusCode::CONFLICT,
        "manual の二重添付は 409"
    );

    // t3 を本文に書いても manual のまま。t1・t2 を消すと body の t2 だけ消える
    put_content(&app, tp.tenant_id, file_id, &format!("{key}-3 だけ")).await;
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(t1, "manual".into()), (t3, "manual".into())]),
        "body は消え、manual は残り、manual を body に書き換えない"
    );

    // 一覧 API にも source が載る
    let list = app
        .get_with_session(&attachments_path(tp.tenant_id, p.id, t1))
        .await;
    assert_eq!(list.status(), StatusCode::OK);
    let list: serde_json::Value = list.json().await.expect("list json");
    assert_eq!(list["attachments"][0]["source"], "manual");

    put_content(&app, tp.tenant_id, file_id, "").await;
    assert_eq!(
        links(&app, file_id).await.len(),
        2,
        "manual は本文に依らない"
    );

    // 消えた body の参照は、本文に書き戻せば付き直す
    put_content(&app, tp.tenant_id, file_id, &format!("{key}-2")).await;
    assert_eq!(
        links(&app, file_id).await.get(&t2).map(String::as_str),
        Some("body")
    );

    app.cleanup_user(owner.id).await;
}

/// body の解除は 409、manual は 204。
#[tokio::test]
#[serial_test::serial(drive)]
async fn detach_rejects_body_links() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let p = project(&app, tp.project_id).await;
    let t1 = insert_task(&app, &p, owner.id, 1).await;
    let t2 = insert_task(&app, &p, owner.id, 2).await;
    login(&mut app, &owner).await;

    let uploaded = upload_file(
        &app,
        tp.tenant_id,
        None,
        "spec.md",
        "text/markdown",
        format!("{}-1", p.key).as_bytes(),
    )
    .await;
    let file_id = file_id_of(&uploaded);
    let attach = app
        .post_json_with_session(
            &attachments_path(tp.tenant_id, p.id, t2),
            serde_json::json!({ "drive_file_id": file_id }),
        )
        .await;
    assert_eq!(attach.status(), StatusCode::CREATED);

    let body_id = attachment_id(&app, t1, file_id).await;
    let rejected = app
        .delete_with_session(&format!(
            "{}/{body_id}",
            attachments_path(tp.tenant_id, p.id, t1)
        ))
        .await;
    assert_eq!(rejected.status(), StatusCode::CONFLICT);
    let error: serde_json::Value = rejected.json().await.expect("error json");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|d| d.contains("本文を編集")),
        "本文を直すよう案内する: {error}"
    );

    let manual_id = attachment_id(&app, t2, file_id).await;
    let detached = app
        .delete_with_session(&format!(
            "{}/{manual_id}",
            attachments_path(tp.tenant_id, p.id, t2)
        ))
        .await;
    assert_eq!(detached.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(t1, "body".into())])
    );

    app.cleanup_user(owner.id).await;
}

/// コードブロック・インラインコードの中の参照、text/plain のファイルは結び付かない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn code_and_non_markdown_are_ignored() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let p = project(&app, tp.project_id).await;
    let t1 = insert_task(&app, &p, owner.id, 1).await;
    insert_task(&app, &p, owner.id, 2).await;
    insert_task(&app, &p, owner.id, 3).await;
    login(&mut app, &owner).await;
    let key = &p.key;

    let md = upload_file(
        &app,
        tp.tenant_id,
        None,
        "code.md",
        "text/markdown",
        format!("```\n{key}-2\n```\n`{key}-3` は例、{key}-1 は本物").as_bytes(),
    )
    .await;
    assert_eq!(
        links(&app, file_id_of(&md)).await,
        HashMap::from([(t1, "body".into())]),
        "コードの中は拾わない"
    );

    let text = upload_file(
        &app,
        tp.tenant_id,
        None,
        "notes.txt",
        "text/plain",
        format!("{key}-1").as_bytes(),
    )
    .await;
    let text_id = file_id_of(&text);
    assert!(
        links(&app, text_id).await.is_empty(),
        "アップロードでは走らない"
    );
    put_content(&app, tp.tenant_id, text_id, &format!("{key}-2")).await;
    assert!(
        links(&app, text_id).await.is_empty(),
        "本文更新でも走らない"
    );

    app.cleanup_user(owner.id).await;
}

/// 保存した利用者が入れないプロジェクトのタスクと、別テナントのタスクは結び付かない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn only_tasks_visible_to_the_saver_are_linked() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    let open = project(&app, tp.project_id).await;
    let closed = project(&app, insert_extra_project(&app, tp.tenant_id).await).await;
    restrict_to(&app, closed.id, outsider.id).await;
    let open_task = insert_task(&app, &open, owner.id, 1).await;
    let closed_task = insert_task(&app, &closed, owner.id, 1).await;

    let other_owner = app.insert_user(false, false).await;
    let other_tp = app.insert_tenant_project(other_owner.id).await;
    let other = project(&app, other_tp.project_id).await;
    let other_task = insert_task(&app, &other, other_owner.id, 1).await;

    let body = format!("{}-1 {}-1 {}-1", open.key, closed.key, other.key);
    login(&mut app, &member).await;
    let by_member = upload_file(
        &app,
        tp.tenant_id,
        None,
        "member.md",
        "text/markdown",
        body.as_bytes(),
    )
    .await;
    assert_eq!(
        links(&app, file_id_of(&by_member)).await,
        HashMap::from([(open_task, "body".into())]),
        "入れないプロジェクトと別テナントのタスクは結ばない"
    );

    // 対照: オーナーは閉じたプロジェクトにも入れる（別テナントは結ばない）
    login(&mut app, &owner).await;
    let by_owner = upload_file(
        &app,
        tp.tenant_id,
        None,
        "owner.md",
        "text/markdown",
        body.as_bytes(),
    )
    .await;
    let owner_links = links(&app, file_id_of(&by_owner)).await;
    assert_eq!(
        owner_links,
        HashMap::from([(open_task, "body".into()), (closed_task, "body".into())])
    );
    assert!(!owner_links.contains_key(&other_task));

    for user in [owner, member, outsider, other_owner] {
        app.cleanup_user(user.id).await;
    }
}

/// GET /drive/files/{id}/tasks はファイルの閲覧権限を確かめ、入れないプロジェクトのタスクを隠す。
#[tokio::test]
#[serial_test::serial(drive)]
async fn body_links_to_projects_the_saver_cannot_see_are_kept() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    let open = project(&app, tp.project_id).await;
    let closed = project(&app, insert_extra_project(&app, tp.tenant_id).await).await;
    restrict_to(&app, closed.id, outsider.id).await;
    let open_task = insert_task(&app, &open, owner.id, 1).await;
    let open_task2 = insert_task(&app, &open, owner.id, 2).await;
    let closed_task = insert_task(&app, &closed, owner.id, 1).await;

    // オーナーが両方のプロジェクトのタスクを結ぶ
    login(&mut app, &owner).await;
    let body = format!("{}-1 {}-1", open.key, closed.key);
    let file_id = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            None,
            "shared.md",
            "text/markdown",
            body.as_bytes(),
        )
        .await,
    );
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(open_task, "body".into()), (closed_task, "body".into())])
    );

    // 閉じたプロジェクトに入れないメンバーが保存しても、その行は残る。
    // 入れるプロジェクトの行は本文どおりに作り直す
    login(&mut app, &member).await;
    let body = format!("{}-2 {}-1", open.key, closed.key);
    put_content(&app, tp.tenant_id, file_id, &body).await;
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(open_task2, "body".into()), (closed_task, "body".into())]),
        "入れないプロジェクトへの body 行は保存者で消えない"
    );

    // 対照: オーナーが本文から外せば消える
    login(&mut app, &owner).await;
    put_content(&app, tp.tenant_id, file_id, &format!("{}-2", open.key)).await;
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(open_task2, "body".into())])
    );

    for user in [owner, member, outsider] {
        app.cleanup_user(user.id).await;
    }
}

#[tokio::test]
#[serial_test::serial(drive)]
async fn file_tasks_respects_file_and_project_access() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    let open = project(&app, tp.project_id).await;
    let closed = project(&app, insert_extra_project(&app, tp.tenant_id).await).await;
    restrict_to(&app, closed.id, outsider.id).await;
    let open_task = insert_task(&app, &open, owner.id, 1).await;
    insert_task(&app, &closed, owner.id, 1).await;

    let closed_folder = Uuid::new_v4();
    drive_folders::ActiveModel {
        id: Set(closed_folder),
        name: Set("closed".into()),
        parent_id: Set(None),
        tenant_id: Set(tp.tenant_id),
        project_id: Set(Some(closed.id)),
        created_by: Set(owner.id),
        created_at: Set(Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert folder");

    login(&mut app, &owner).await;
    let body = format!("{}-1 {}-1", open.key, closed.key);
    let shared = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            None,
            "shared.md",
            "text/markdown",
            body.as_bytes(),
        )
        .await,
    );
    let hidden = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            Some(closed_folder),
            "hidden.md",
            "text/markdown",
            body.as_bytes(),
        )
        .await,
    );

    let as_owner = app
        .get_with_session(&tasks_path(tp.tenant_id, shared))
        .await;
    assert_eq!(as_owner.status(), StatusCode::OK);
    let as_owner: serde_json::Value = as_owner.json().await.expect("owner json");
    assert_eq!(
        task_ids_of(&as_owner).len(),
        2,
        "対照: オーナーには両方見える"
    );
    let first = &as_owner["tasks"][0];
    assert_eq!(first["source"], "body");
    assert_eq!(first["status"]["name"], "Todo");
    assert!(first["seq_key"].as_str().is_some_and(|k| k.ends_with("-1")));
    assert!(first["project"]["key"].is_string());
    assert_eq!(
        app.get_with_session(&tasks_path(tp.tenant_id, hidden))
            .await
            .status(),
        StatusCode::OK,
        "対照: オーナーは閉じたプロジェクトのファイルも読める"
    );

    // PAT は read:drive と read:task の両方が要る（タスクの題・状態を返すため）
    for scopes in [
        vec![Scope::ReadProject],
        vec![Scope::ReadDrive],
        vec![Scope::ReadTask],
    ] {
        let token = app
            .insert_pat(owner.id, tp.tenant_id, scopes.clone(), None)
            .await;
        assert_eq!(
            app.get_with_bearer(&tasks_path(tp.tenant_id, shared), &token)
                .await
                .status(),
            StatusCode::FORBIDDEN,
            "{scopes:?}"
        );
    }
    let with = app
        .insert_pat(
            owner.id,
            tp.tenant_id,
            vec![Scope::ReadDrive, Scope::ReadTask],
            None,
        )
        .await;
    assert_eq!(
        app.get_with_bearer(&tasks_path(tp.tenant_id, shared), &with)
            .await
            .status(),
        StatusCode::OK
    );

    login(&mut app, &member).await;
    let as_member = app
        .get_with_session(&tasks_path(tp.tenant_id, shared))
        .await;
    assert_eq!(as_member.status(), StatusCode::OK);
    let as_member: serde_json::Value = as_member.json().await.expect("member json");
    assert_eq!(
        task_ids_of(&as_member),
        vec![open_task],
        "入れないプロジェクトのタスクは出ない"
    );
    assert_eq!(
        app.get_with_session(&tasks_path(tp.tenant_id, hidden))
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "閲覧できないファイルは本文取得と同じく拒否"
    );

    for user in [owner, member, outsider] {
        app.cleanup_user(user.id).await;
    }
}

async fn upload_with_bearer(app: &TestApp, tenant_id: Uuid, token: &str, content: &str) -> Uuid {
    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(content.as_bytes().to_vec())
            .file_name("pat.md")
            .mime_str("text/markdown")
            .expect("mime"),
    );
    let response = app
        .client()
        .post(format!(
            "{}/v1/tenants/{tenant_id}/drive/files",
            app.base_url()
        ))
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
        .expect("upload request");
    assert_eq!(response.status(), StatusCode::CREATED);
    file_id_of(&response.json().await.expect("upload response json"))
}

async fn put_content_with_bearer(
    app: &TestApp,
    tenant_id: Uuid,
    file_id: Uuid,
    token: &str,
    content: &str,
) {
    let response = app
        .client()
        .put(format!(
            "{}/v1/tenants/{tenant_id}/drive/files/{file_id}/content",
            app.base_url()
        ))
        .bearer_auth(token)
        .json(&serde_json::json!({ "content": content }))
        .send()
        .await
        .expect("put request");
    assert_eq!(response.status(), StatusCode::OK, "保存そのものは通る");
}

/// write:task の無い PAT は保存できても body 行を作りも消しもしない（手動添付は write:task が要る）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn saving_without_write_task_leaves_body_links_untouched() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let p = project(&app, tp.project_id).await;
    let t1 = insert_task(&app, &p, owner.id, 1).await;
    let t2 = insert_task(&app, &p, owner.id, 2).await;
    let key = &p.key;

    login(&mut app, &owner).await;
    let file_id = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            None,
            "spec.md",
            "text/markdown",
            format!("{key}-1").as_bytes(),
        )
        .await,
    );
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(t1, "body".into())])
    );

    let drive_only = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::WriteDrive], None)
        .await;
    put_content_with_bearer(
        &app,
        tp.tenant_id,
        file_id,
        &drive_only,
        &format!("{key}-2"),
    )
    .await;
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(t1, "body".into())]),
        "外れた参照の行は消えず、新しい参照の行も付かない"
    );
    let uploaded =
        upload_with_bearer(&app, tp.tenant_id, &drive_only, &format!("{key}-1 {key}-2")).await;
    assert!(
        links(&app, uploaded).await.is_empty(),
        "アップロードでも行は付かない"
    );

    // 対照: write:task も持てば従来どおり同期される
    let with_task = app
        .insert_pat(
            owner.id,
            tp.tenant_id,
            vec![Scope::WriteDrive, Scope::WriteTask],
            None,
        )
        .await;
    put_content_with_bearer(&app, tp.tenant_id, file_id, &with_task, &format!("{key}-2")).await;
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(t2, "body".into())])
    );
    let uploaded =
        upload_with_bearer(&app, tp.tenant_id, &with_task, &format!("{key}-1 {key}-2")).await;
    assert_eq!(
        links(&app, uploaded).await,
        HashMap::from([(t1, "body".into()), (t2, "body".into())])
    );

    app.cleanup_user(owner.id).await;
}

/// 1 ファイルの参照は 200 件で止まる（201 件目は捨てる）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn links_are_capped_at_200_per_file() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let p = project(&app, tp.project_id).await;
    let mut last = Uuid::nil();
    for seq in 1..=201 {
        last = insert_task(&app, &p, owner.id, seq).await;
    }
    login(&mut app, &owner).await;

    let body = (1..=201)
        .map(|n| format!("{}-{n}", p.key))
        .collect::<Vec<_>>()
        .join("\n");
    let file_id = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            None,
            "many.md",
            "text/markdown",
            body.as_bytes(),
        )
        .await,
    );
    let rows = links(&app, file_id).await;
    assert_eq!(rows.len(), 200);
    assert!(!rows.contains_key(&last), "201 件目は捨てる");

    app.cleanup_user(owner.id).await;
}

/// プロジェクトファイルは同じプロジェクトのタスクにだけ結ぶ（手動添付と同じ範囲）。
/// 対照: テナント一般ファイルはどのプロジェクトのタスクにも結ぶ。
#[tokio::test]
#[serial_test::serial(drive)]
async fn project_file_links_only_its_own_project() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let a = project(&app, tp.project_id).await;
    let b = project(&app, insert_extra_project(&app, tp.tenant_id).await).await;
    let a_task = insert_task(&app, &a, owner.id, 1).await;
    let b_task = insert_task(&app, &b, owner.id, 1).await;

    let a_folder = Uuid::new_v4();
    drive_folders::ActiveModel {
        id: Set(a_folder),
        name: Set("a".into()),
        parent_id: Set(None),
        tenant_id: Set(tp.tenant_id),
        project_id: Set(Some(a.id)),
        created_by: Set(owner.id),
        created_at: Set(Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert folder");

    login(&mut app, &owner).await;
    let body = format!("{}-1 {}-1", a.key, b.key);
    let in_a = upload_file(
        &app,
        tp.tenant_id,
        Some(a_folder),
        "a.md",
        "text/markdown",
        body.as_bytes(),
    )
    .await;
    assert_eq!(
        links(&app, file_id_of(&in_a)).await,
        HashMap::from([(a_task, "body".into())]),
        "別プロジェクトのタスクへの参照はリンクにならない"
    );

    let general = upload_file(
        &app,
        tp.tenant_id,
        None,
        "general.md",
        "text/markdown",
        body.as_bytes(),
    )
    .await;
    assert_eq!(
        links(&app, file_id_of(&general)).await,
        HashMap::from([(a_task, "body".into()), (b_task, "body".into())]),
        "テナント一般ファイルは両方に結ぶ"
    );

    app.cleanup_user(owner.id).await;
}

async fn insert_folder(
    app: &TestApp,
    tenant_id: Uuid,
    parent_id: Option<Uuid>,
    project_id: Option<Uuid>,
    created_by: Uuid,
) -> Uuid {
    drive_folders::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("folder".into()),
        parent_id: Set(parent_id),
        tenant_id: Set(tenant_id),
        project_id: Set(project_id),
        created_by: Set(created_by),
        created_at: Set(Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert folder")
    .id
}

/// ファイル・フォルダをプロジェクトへ移すと、移動先の外のタスクへの body 行が外れる。
/// 対照: 移動先のプロジェクトのタスクへの行は残る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_into_a_project_drops_body_links_to_other_projects() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let a = project(&app, tp.project_id).await;
    let b = project(&app, insert_extra_project(&app, tp.tenant_id).await).await;
    let a_task = insert_task(&app, &a, owner.id, 1).await;
    let b_task = insert_task(&app, &b, owner.id, 1).await;
    let b_folder = insert_folder(&app, tp.tenant_id, None, Some(b.id), owner.id).await;
    let general_folder = insert_folder(&app, tp.tenant_id, None, None, owner.id).await;

    login(&mut app, &owner).await;
    let body = format!("{}-1 {}-1", a.key, b.key);
    let both = HashMap::from([(a_task, "body".into()), (b_task, "body".into())]);
    let loose = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            None,
            "loose.md",
            "text/markdown",
            body.as_bytes(),
        )
        .await,
    );
    let nested = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            Some(general_folder),
            "nested.md",
            "text/markdown",
            body.as_bytes(),
        )
        .await,
    );
    assert_eq!(links(&app, loose).await, both);
    assert_eq!(links(&app, nested).await, both);

    let moved = app
        .patch_json_with_session(
            &format!("/v1/tenants/{}/drive/files/{loose}", tp.tenant_id),
            serde_json::json!({ "folder_id": b_folder }),
        )
        .await;
    assert_eq!(moved.status(), StatusCode::OK);
    assert_eq!(
        links(&app, loose).await,
        HashMap::from([(b_task, "body".into())]),
        "ファイルの移動で移動元のタスクへの body 行が外れる"
    );

    let moved = app
        .patch_json_with_session(
            &format!(
                "/v1/tenants/{}/drive/folders/{general_folder}",
                tp.tenant_id
            ),
            serde_json::json!({ "parent_id": b_folder }),
        )
        .await;
    assert_eq!(moved.status(), StatusCode::OK);
    assert_eq!(
        links(&app, nested).await,
        HashMap::from([(b_task, "body".into())]),
        "フォルダの移動で配下のファイルの body 行も外れる"
    );

    app.cleanup_user(owner.id).await;
}

/// プロジェクトファイルに別プロジェクトのタスクへの body 行が残っていれば、そのプロジェクトに
/// 入れない人が本文を保存しても外れる。対照: 同じプロジェクトのタスクは本文どおり結ぶ。
#[tokio::test]
#[serial_test::serial(drive)]
async fn saving_a_project_file_drops_body_links_outside_its_project() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    let b = project(&app, tp.project_id).await;
    let a = project(&app, insert_extra_project(&app, tp.tenant_id).await).await;
    restrict_to(&app, a.id, outsider.id).await;
    let a_task = insert_task(&app, &a, owner.id, 1).await;
    let b_task = insert_task(&app, &b, owner.id, 1).await;
    let b_folder = insert_folder(&app, tp.tenant_id, None, Some(b.id), owner.id).await;

    login(&mut app, &owner).await;
    let file_id = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            Some(b_folder),
            "b.md",
            "text/markdown",
            b"memo",
        )
        .await,
    );
    // 移動を直す前に付いた行など、プロジェクトの外を指して残った body 行
    task_attachments::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(a_task),
        drive_file_id: Set(file_id),
        created_by: Set(owner.id),
        created_at: Set(Utc::now().into()),
        source: Set(task_attachments::SOURCE_BODY.into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert stale body link");

    login(&mut app, &member).await;
    put_content(
        &app,
        tp.tenant_id,
        file_id,
        &format!("{}-1 {}-1", a.key, b.key),
    )
    .await;
    assert_eq!(
        links(&app, file_id).await,
        HashMap::from([(b_task, "body".into())]),
        "入れないプロジェクトへの行でも、ファイルのプロジェクトの外なら外れる"
    );

    for user in [owner, member, outsider] {
        app.cleanup_user(user.id).await;
    }
}

/// filename も Content-Type も無い `file` の後ろに `name=notes.md` を送っても、表示名から
/// MIME を決めて Markdown として扱い、本文のタスク参照を結ぶ（フィールドの順序に依らない）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn upload_treats_bare_file_as_markdown_by_name_sent_after_it() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let p = project(&app, tp.project_id).await;
    let t1 = insert_task(&app, &p, owner.id, 1).await;
    login(&mut app, &owner).await;

    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(format!("{}-1 を参照", p.key).into_bytes()),
        )
        .text("name", "notes.md");
    let response = app
        .client()
        .post(format!(
            "{}/v1/tenants/{}/drive/files",
            app.base_url(),
            tp.tenant_id
        ))
        .multipart(form)
        .send()
        .await
        .expect("upload request");
    assert_eq!(response.status(), StatusCode::CREATED);
    let uploaded: serde_json::Value = response.json().await.expect("upload json");
    assert_eq!(uploaded["name"], "notes.md");
    assert_eq!(uploaded["mime_type"], "text/markdown");
    assert_eq!(
        links(&app, file_id_of(&uploaded)).await,
        HashMap::from([(t1, "body".into())]),
        "後ろの name で Markdown と分かった本文からも参照を結ぶ"
    );

    app.cleanup_user(owner.id).await;
}

/// 添付を created_at を指定して結ぶ（並び順を決めて確かめるため）
async fn attach_at(
    app: &TestApp,
    task_id: Uuid,
    file_id: Uuid,
    created_by: Uuid,
    source: &str,
    minutes_ago: i64,
) {
    task_attachments::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task_id),
        drive_file_id: Set(file_id),
        created_by: Set(created_by),
        created_at: Set((Utc::now() - chrono::Duration::minutes(minutes_ago)).into()),
        source: Set(source.into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert attachment");
}

/// ファイルの関連タスクの一覧は、削除済みと見えないプロジェクトのタスクを除き、
/// 手動と本文参照の両方を、結んだ新しい順に、題・状態・プロジェクトつきで返す（TASK-632）。
/// 長い本文を持つタスクでも、応答の形と中身は変わらない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn file_tasks_lists_visible_live_links_newest_first() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    let open = project(&app, tp.project_id).await;
    let closed = project(&app, insert_extra_project(&app, tp.tenant_id).await).await;
    restrict_to(&app, closed.id, outsider.id).await;

    let manual = insert_task(&app, &open, owner.id, 1).await;
    let body = insert_task(&app, &open, owner.id, 2).await;
    let deleted = insert_task(&app, &open, owner.id, 3).await;
    let hidden = insert_task(&app, &closed, owner.id, 1).await;
    // 長い本文と削除を与える（一覧はどちらも返さない）
    let long = "x".repeat(64 * 1024);
    for id in [manual, body, deleted, hidden] {
        let mut task: tasks::ActiveModel = tasks::Entity::find_by_id(id)
            .one(&app.state.db)
            .await
            .expect("load task")
            .expect("task")
            .into();
        task.description = Set(Some(long.clone()));
        if id == deleted {
            task.deleted_at = Set(Some(Utc::now().into()));
        }
        task.update(&app.state.db).await.expect("update task");
    }

    login(&mut app, &owner).await;
    // 本文参照を自動で結ばない形（テキストではないファイル）で置き、結びは手で作る
    let file = file_id_of(
        &upload_file(
            &app,
            tp.tenant_id,
            None,
            "a.bin",
            "application/octet-stream",
            b"\x00\x01",
        )
        .await,
    );
    assert!(links(&app, file).await.is_empty(), "対照: 自動の結びは無い");
    attach_at(
        &app,
        manual,
        file,
        owner.id,
        task_attachments::SOURCE_MANUAL,
        30,
    )
    .await;
    attach_at(
        &app,
        hidden,
        file,
        owner.id,
        task_attachments::SOURCE_BODY,
        20,
    )
    .await;
    attach_at(
        &app,
        deleted,
        file,
        owner.id,
        task_attachments::SOURCE_MANUAL,
        15,
    )
    .await;
    attach_at(
        &app,
        body,
        file,
        owner.id,
        task_attachments::SOURCE_BODY,
        10,
    )
    .await;

    let summary = |body: &serde_json::Value| -> Vec<(Uuid, String, String, String, String)> {
        body["tasks"]
            .as_array()
            .expect("tasks array")
            .iter()
            .map(|t| {
                (
                    t["task_id"].as_str().expect("id").parse().expect("uuid"),
                    t["seq_key"].as_str().expect("seq_key").to_string(),
                    t["title"].as_str().expect("title").to_string(),
                    t["source"].as_str().expect("source").to_string(),
                    t["status"]["name"].as_str().expect("status").to_string(),
                )
            })
            .collect()
    };
    let row = |id: Uuid, key: &str, seq: i32, source: &str| {
        (
            id,
            format!("{key}-{seq}"),
            format!("task {seq}"),
            source.to_string(),
            "Todo".to_string(),
        )
    };

    let as_owner: serde_json::Value = app
        .get_with_session(&tasks_path(tp.tenant_id, file))
        .await
        .json()
        .await
        .expect("owner json");
    assert_eq!(
        summary(&as_owner),
        vec![
            row(body, &open.key, 2, "body"),
            row(hidden, &closed.key, 1, "body"),
            row(manual, &open.key, 1, "manual"),
        ],
        "オーナー: 削除済みを除き、新しい順"
    );
    let hidden_row = &as_owner["tasks"][1];
    assert_eq!(hidden_row["project"]["id"], closed.id.to_string());
    assert_eq!(hidden_row["status"]["id"], closed.status_id.to_string());
    assert_eq!(hidden_row["status"]["color"], "#336699");
    assert_eq!(hidden_row["status"]["is_done_state"], false);
    assert_eq!(hidden_row["project"]["is_personal"], false);

    login(&mut app, &member).await;
    let as_member: serde_json::Value = app
        .get_with_session(&tasks_path(tp.tenant_id, file))
        .await
        .json()
        .await
        .expect("member json");
    assert_eq!(
        summary(&as_member),
        vec![
            row(body, &open.key, 2, "body"),
            row(manual, &open.key, 1, "manual")
        ],
        "メンバー: 入れないプロジェクトのタスクも除く"
    );

    login(&mut app, &outsider).await;
    let as_outsider: serde_json::Value = app
        .get_with_session(&tasks_path(tp.tenant_id, file))
        .await
        .json()
        .await
        .expect("outsider json");
    assert_eq!(
        summary(&as_outsider),
        vec![
            row(body, &open.key, 2, "body"),
            row(hidden, &closed.key, 1, "body"),
            row(manual, &open.key, 1, "manual"),
        ],
        "閉じたプロジェクトに載った人: テナントに開いたプロジェクトと閉じたプロジェクトの両方が見える"
    );

    for user in [owner, member, outsider] {
        app.cleanup_user(user.id).await;
    }
}
