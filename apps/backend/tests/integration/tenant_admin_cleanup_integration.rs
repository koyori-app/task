//! テナント `Admin` はテナントの設定を変えられ（TASK-731）、入れるプロジェクトの中で他人の成果物を
//! 整理できる（TASK-732）。`Member` の拒否と組にして確かめる。

use crate::common::{
    TestApp, TestTenantProject, TestUser, execute_sql, insert_status, stop_inheriting,
};
use axum::http::StatusCode;
use common::error::AppError;
use entity::{
    drive_folders, project_statuses::StatusCategory, scopes::Scope, tenant_members,
    tenant_members::TenantRole, tenants,
};
use reqwest::Method;
use reqwest::multipart::{Form, Part};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{Value, json};
use service::storage::LocalStorageBackend;
use uuid::Uuid;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// 利用者と、その人の PAT（成果物の操作に要るスコープを持つ）。
struct Actor {
    user: TestUser,
    token: String,
}

struct Fixture {
    app: TestApp,
    tp: TestTenantProject,
    status_id: Uuid,
    owner: Actor,
    admin: Actor,
    /// 断られる側の `Member`
    member: Actor,
    /// 成果物を作る `Member`
    author: Actor,
}

async fn actor(app: &TestApp, tenant_id: Uuid, role: Option<TenantRole>) -> Actor {
    let user = app.insert_user_default().await;
    if let Some(role) = role {
        insert_role(app, tenant_id, user.id, role).await;
    }
    actor_of(app, tenant_id, user).await
}

async fn actor_of(app: &TestApp, tenant_id: Uuid, user: TestUser) -> Actor {
    let scopes = vec![
        Scope::ReadTask,
        Scope::WriteTask,
        Scope::ReadDrive,
        Scope::WriteDrive,
    ];
    let token = app.insert_pat(user.id, tenant_id, scopes, None).await;
    Actor { user, token }
}

async fn insert_role(app: &TestApp, tenant_id: Uuid, user_id: Uuid, role: TenantRole) {
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(user_id),
        role: Set(role),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert tenant member");
}

async fn fixture() -> Fixture {
    let app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    let status_id = Uuid::new_v4();
    insert_status(
        &app.state.db,
        status_id,
        tp.project_id,
        "Todo",
        "#808080",
        0,
        StatusCategory::Todo,
        true,
        false,
    )
    .await
    .expect("insert status");
    Fixture {
        owner: actor_of(&app, tp.tenant_id, owner).await,
        admin: actor(&app, tp.tenant_id, Some(TenantRole::Admin)).await,
        member: actor(&app, tp.tenant_id, Some(TenantRole::Member)).await,
        author: actor(&app, tp.tenant_id, Some(TenantRole::Member)).await,
        app,
        tp,
        status_id,
    }
}

impl Fixture {
    fn tenant_path(&self) -> String {
        format!("/v1/tenants/{}", self.tp.tenant_id)
    }

    fn project_path(&self) -> String {
        format!("{}/projects/{}", self.tenant_path(), self.tp.project_id)
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    async fn tenant(&self) -> tenants::Model {
        tenants::Entity::find_by_id(self.tp.tenant_id)
            .one(&self.app.state.db)
            .await
            .expect("select tenant")
            .expect("tenant remains")
    }

    async fn send(
        &self,
        actor: &Actor,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> (StatusCode, Value) {
        let mut request = reqwest::Client::new()
            .request(method, format!("{}{path}", self.app.base_url()))
            .bearer_auth(&actor.token);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.expect("send");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    /// `author` として作り、`id` を返す。
    async fn create(&self, path: &str, body: Value) -> String {
        let (status, created) = self
            .send(&self.author, Method::POST, path, Some(&body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{path}: {created}");
        created["id"].as_str().expect("id").to_owned()
    }

    async fn create_task(&self) -> String {
        let path = format!("{}/tasks", self.project_path());
        self.create(
            &path,
            json!({ "title": "他人のタスク", "status_id": self.status_id }),
        )
        .await
    }

    async fn upload_file(&self, folder_id: Option<Uuid>) -> String {
        let mut form = Form::new();
        if let Some(folder_id) = folder_id {
            form = form.text("folder_id", folder_id.to_string());
        }
        let response = reqwest::Client::new()
            .post(format!(
                "{}{}/drive/files",
                self.app.base_url(),
                self.tenant_path()
            ))
            .bearer_auth(&self.author.token)
            .multipart(form.part("file", Part::bytes(b"memo".to_vec()).file_name("memo.txt")))
            .send()
            .await
            .expect("upload");
        assert_eq!(response.status(), StatusCode::CREATED);
        let file: Value = response.json().await.expect("file json");
        file["id"].as_str().expect("id").to_owned()
    }

    async fn insert_folder(&self, project_id: Option<Uuid>) -> Uuid {
        let id = Uuid::new_v4();
        drive_folders::ActiveModel {
            id: Set(id),
            name: Set("他人のフォルダ".into()),
            parent_id: Set(None),
            tenant_id: Set(self.tp.tenant_id),
            project_id: Set(project_id),
            created_by: Set(self.author.user.id),
            created_at: Set(chrono::Utc::now().into()),
        }
        .insert(&self.app.state.db)
        .await
        .expect("insert folder");
        id
    }

    async fn assert_status(
        &self,
        actor: &Actor,
        (method, path, body): (Method, &str, Option<&Value>),
        expected: StatusCode,
        who: &str,
    ) -> Value {
        let (status, response) = self.send(actor, method.clone(), path, body).await;
        assert_eq!(status, expected, "{who}: {method} {path}: {response}");
        response
    }

    /// 同じ行に対して `Member` は 403、続けて Admin は通る（403 の後も行が残っていたことになる）。
    async fn assert_admin_cleans_up(&self, method: Method, path: &str, body: Option<Value>) {
        let expected = if method == Method::DELETE {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::OK
        };
        let request = || (method.clone(), path, body.as_ref());
        self.assert_status(&self.member, request(), StatusCode::FORBIDDEN, "Member")
            .await;
        self.assert_status(&self.admin, request(), expected, "Admin")
            .await;
        if method == Method::DELETE {
            self.assert_status(&self.owner, request(), StatusCode::NOT_FOUND, "削除後")
                .await;
        }
    }
}

async fn upload_icon(app: &TestApp, tenant_id: Uuid) -> reqwest::Response {
    let form = Form::new().part("file", Part::bytes(PNG.to_vec()).file_name("icon.png"));
    app.session_client()
        .post(format!("{}/v1/tenants/{tenant_id}/icon", app.base_url()))
        .multipart(form)
        .send()
        .await
        .expect("upload icon")
}

async fn message(response: reqwest::Response) -> Value {
    response.json::<Value>().await.expect("error body")["message"].clone()
}

#[tokio::test]
async fn an_admin_updates_the_tenant_and_its_icon() {
    let mut f = fixture().await;
    let path = f.tenant_path();
    let viewer = actor(&f.app, f.tp.tenant_id, Some(TenantRole::Viewer)).await;
    let outsider = actor(&f.app, f.tp.tenant_id, None).await;
    let before = f.tenant().await;
    let update = json!({ "name": "改名", "description": "説明", "icon_emoji": "🦊" });

    for (user, who) in [
        (f.member.user.clone(), "Member"),
        (viewer.user, "Viewer"),
        (outsider.user, "他テナントの人"),
    ] {
        f.login(&user).await;
        let res = f.app.put_json_with_session(&path, update.clone()).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{who}");
        let res = upload_icon(&f.app, f.tp.tenant_id).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{who}");
        assert_eq!(f.tenant().await, before, "{who}");
    }

    f.login(&f.admin.user.clone()).await;
    let owner_id = f.owner.user.id.to_string();
    let res = f.app.put_json_with_session(&path, update).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(
        (&body["name"], &body["description"], &body["icon_emoji"]),
        (&json!("改名"), &json!("説明"), &json!("🦊"))
    );
    assert_eq!(body["owner_id"], owner_id, "操作した Admin ではない");

    let res = upload_icon(&f.app, f.tp.tenant_id).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert!(body["icon_url"].is_string(), "{body}");
    assert_eq!(body["owner_id"], owner_id, "操作した Admin ではない");
}

#[tokio::test]
async fn an_admin_changes_the_drive_quota() {
    let mut f = fixture().await;
    let path = format!("{}/drive/quota", f.tenant_path());
    let quota = |bytes: i64| json!({ "quota_bytes": bytes });

    f.login(&f.member.user.clone()).await;
    let res = f.app.patch_json_with_session(&path, quota(1_000)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.tenant().await.drive_quota_bytes, None);

    f.login(&f.admin.user.clone()).await;
    let res = f.app.patch_json_with_session(&path, quota(2_000)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(f.tenant().await.drive_quota_bytes, Some(2_000));

    let tenant_id = f.tp.tenant_id;
    for (projects, expected, stored) in [
        (Some(vec![f.tp.project_id]), StatusCode::FORBIDDEN, 2_000),
        (None, StatusCode::OK, 3_000),
    ] {
        let token = f
            .app
            .insert_pat(
                f.admin.user.id,
                tenant_id,
                vec![Scope::WriteTenant],
                projects,
            )
            .await;
        let res = f
            .app
            .patch_json_with_bearer(&path, quota(3_000), &token)
            .await;
        assert_eq!(res.status(), expected);
        assert_eq!(f.tenant().await.drive_quota_bytes, Some(stored));
    }
}

#[tokio::test]
async fn an_admin_cannot_delete_the_tenant() {
    let mut f = fixture().await;
    f.login(&f.admin.user.clone()).await;
    let res = f.app.delete_with_session(&f.tenant_path()).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    // 再認証の不足ではなく、ロールで断られている
    assert_eq!(message(res).await, "forbidden");

    let state = &f.app.state;
    let result = service::tenants::delete_owned(
        &state.db,
        state.storage.as_ref(),
        f.tp.tenant_id,
        f.admin.user.id,
    )
    .await;
    assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
    f.tenant().await;
}

#[tokio::test]
async fn an_admin_without_2fa_cannot_change_an_enforcing_tenant() {
    let mut f = fixture().await;
    f.login(&f.admin.user.clone()).await;
    execute_sql(
        &f.app.state.db,
        "UPDATE tenants SET require_2fa = true WHERE id = $1",
        vec![f.tp.tenant_id.into()],
    )
    .await;
    let path = f.tenant_path();
    for res in [
        f.app
            .put_json_with_session(&path, json!({ "name": "拒否" }))
            .await,
        upload_icon(&f.app, f.tp.tenant_id).await,
        f.app
            .patch_json_with_session(&format!("{path}/drive/quota"), json!({ "quota_bytes": 1 }))
            .await,
    ] {
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert_eq!(message(res).await, "2fa-setup-required");
    }
}

/// handler の確認の後に降格が確定した要求は、テナント行をロックした中の確認で断られる。
#[tokio::test]
async fn the_role_is_checked_again_under_the_tenant_lock() {
    let f = fixture().await;
    let before = f.tenant().await;
    let dir = std::env::temp_dir().join(format!("tenant-icon-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let storage = LocalStorageBackend::new(&dir);
    let (db, id, demoted) = (&f.app.state.db, f.tp.tenant_id, f.member.user.id);

    let payload = serde_json::from_value(json!({ "name": "拒否" })).expect("payload");
    let updated = service::tenant_icon::update_tenant(db, &storage, id, demoted, payload).await;
    assert!(matches!(updated, Err(AppError::Forbidden)), "{updated:?}");

    let files = || std::fs::read_dir(&dir).expect("read dir").count();
    let upload = |user_id| {
        service::tenant_icon::upload(db, &storage, "http://localhost", id, user_id, PNG.into())
    };
    let uploaded = upload(demoted).await;
    assert!(matches!(uploaded, Err(AppError::Forbidden)), "{uploaded:?}");
    assert_eq!(f.tenant().await, before);
    assert_eq!(files(), 0, "断った画像は残さない");

    // 対照: Admin なら同じ保存先に 1 つ残る
    upload(f.admin.user.id).await.expect("admin uploads");
    assert_eq!(files(), 1);
    std::fs::remove_dir_all(&dir).expect("remove dir");
}

#[tokio::test]
async fn an_admin_deletes_a_task_of_another_user() {
    let f = fixture().await;
    let path = format!("{}/tasks/{}", f.project_path(), f.create_task().await);
    f.assert_admin_cleans_up(Method::DELETE, &path, None).await;
}

#[tokio::test]
async fn an_admin_deletes_but_does_not_edit_a_comment_of_another_user() {
    let f = fixture().await;
    let base = format!(
        "{}/tasks/{}/comments",
        f.project_path(),
        f.create_task().await
    );
    let id = f.create(&base, json!({ "body": "荒らし" })).await;
    let path = format!("{base}/{id}");
    let edit = json!({ "body": "書き換え" });
    f.assert_status(
        &f.admin,
        (Method::PUT, &path, Some(&edit)),
        StatusCode::FORBIDDEN,
        "Admin の編集",
    )
    .await;
    f.assert_admin_cleans_up(Method::DELETE, &path, None).await;
}

#[tokio::test]
async fn an_admin_deletes_but_does_not_edit_a_time_log_of_another_user() {
    let f = fixture().await;
    let base = format!(
        "{}/tasks/{}/time-logs",
        f.project_path(),
        f.create_task().await
    );
    let log = json!({ "logged_minutes": 30, "logged_at": "2026-12-01" });
    let path = format!("{base}/{}", f.create(&base, log).await);
    let edit = json!({ "logged_minutes": 1 });
    for (actor, who) in [(&f.admin, "Admin の編集"), (&f.owner, "オーナーの編集")] {
        f.assert_status(
            actor,
            (Method::PUT, &path, Some(&edit)),
            StatusCode::FORBIDDEN,
            who,
        )
        .await;
    }
    f.assert_admin_cleans_up(Method::DELETE, &path, None).await;
}

#[tokio::test]
async fn an_admin_updates_and_deletes_a_shared_view_of_another_user() {
    let f = fixture().await;
    let base = format!("{}/task-views", f.project_path());
    let view = json!({ "name": "共有ビュー", "is_shared": true });
    let path = format!("{base}/{}", f.create(&base, view).await);
    f.assert_admin_cleans_up(Method::PATCH, &path, Some(json!({ "name": "整理済み" })))
        .await;
    f.assert_admin_cleans_up(Method::DELETE, &path, None).await;
}

/// 非共有のビューは一覧に出ないので、共有中に ID を知った Admin にも触らせない。オーナーは扱える。
#[tokio::test]
async fn an_admin_cannot_touch_a_private_view_of_another_user() {
    let f = fixture().await;
    let base = format!("{}/task-views", f.project_path());
    let view = json!({ "name": "共有ビュー", "is_shared": true });
    let path = format!("{base}/{}", f.create(&base, view).await);
    let (unshare, share) = (json!({ "is_shared": false }), json!({ "is_shared": true }));
    f.assert_status(
        &f.author,
        (Method::PATCH, &path, Some(&unshare)),
        StatusCode::OK,
        "作成者",
    )
    .await;

    for (method, body) in [
        (Method::PATCH, Some(&json!({}))),
        (Method::PATCH, Some(&share)),
        (Method::DELETE, None),
    ] {
        f.assert_status(
            &f.admin,
            (method, &path, body),
            StatusCode::FORBIDDEN,
            "Admin",
        )
        .await;
    }

    let rename = json!({ "name": "整理済み" });
    let updated = f
        .assert_status(
            &f.owner,
            (Method::PATCH, &path, Some(&rename)),
            StatusCode::OK,
            "オーナー",
        )
        .await;
    assert_eq!(updated["is_shared"], false, "断った要求は書き込まない");
    f.assert_status(
        &f.owner,
        (Method::DELETE, &path, None),
        StatusCode::NO_CONTENT,
        "オーナー",
    )
    .await;
}

#[tokio::test]
#[serial_test::serial(drive)]
async fn an_admin_detaches_a_file_attached_by_another_user() {
    let f = fixture().await;
    let base = format!(
        "{}/tasks/{}/attachments",
        f.project_path(),
        f.create_task().await
    );
    let file = f.upload_file(None).await;
    let id = f.create(&base, json!({ "drive_file_id": file })).await;
    f.assert_admin_cleans_up(Method::DELETE, &format!("{base}/{id}"), None)
        .await;
}

#[tokio::test]
#[serial_test::serial(drive)]
async fn an_admin_manages_the_shares_of_a_folder_of_another_user() {
    let f = fixture().await;
    let link = json!({ "type": "public_link", "permission": "viewer" });
    for project_id in [None, Some(f.tp.project_id)] {
        let folder = f.insert_folder(project_id).await;
        let base = format!("{}/drive/folders/{folder}/shares", f.tenant_path());
        f.assert_status(
            &f.member,
            (Method::POST, &base, Some(&link)),
            StatusCode::FORBIDDEN,
            "Member",
        )
        .await;
        let share = f
            .assert_status(
                &f.admin,
                (Method::POST, &base, Some(&link)),
                StatusCode::CREATED,
                "Admin",
            )
            .await;
        f.assert_admin_cleans_up(Method::GET, &base, None).await;
        let path = format!("{base}/{}", share["id"].as_str().expect("id"));
        f.assert_admin_cleans_up(Method::DELETE, &path, None).await;
    }
}

/// Drive ファイルの更新には作成者の制限が無い。入れる Admin が通ることを固定する。
#[tokio::test]
#[serial_test::serial(drive)]
async fn an_admin_renames_a_drive_file_of_another_user() {
    let f = fixture().await;
    let folder = f.insert_folder(Some(f.tp.project_id)).await;
    let file = f.upload_file(Some(folder)).await;
    let path = format!("{}/drive/files/{file}", f.tenant_path());
    let body = f
        .assert_status(
            &f.admin,
            (
                Method::PATCH,
                &path,
                Some(&json!({ "name": "renamed.txt" })),
            ),
            StatusCode::OK,
            "Admin",
        )
        .await;
    assert_eq!(body["name"], "renamed.txt");
}

/// 閉じたプロジェクトに載っていない Admin は、その中の成果物に触れない（TASK-733 が見える範囲を変える）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn an_admin_outside_a_closed_project_cannot_touch_its_artifacts() {
    let f = fixture().await;
    let task = format!("{}/tasks/{}", f.project_path(), f.create_task().await);
    let comments = format!("{task}/comments");
    let comment = f.create(&comments, json!({ "body": "x" })).await;
    let logs = format!("{task}/time-logs");
    let log = json!({ "logged_minutes": 30, "logged_at": "2026-12-01" });
    let log = f.create(&logs, log).await;
    let views = format!("{}/task-views", f.project_path());
    let view = f
        .create(&views, json!({ "name": "x", "is_shared": true }))
        .await;
    let view = format!("{views}/{view}");
    let attachments = format!("{task}/attachments");
    let file = f.upload_file(None).await;
    let attachment = f
        .create(&attachments, json!({ "drive_file_id": file }))
        .await;
    stop_inheriting(&f.app.state.db, f.tp.project_id).await;

    let rename = json!({ "name": "y" });
    // タスクを最後に消す（先に消すと、その下の成果物が 404 になる）
    let requests = [
        (Method::DELETE, format!("{comments}/{comment}"), None),
        (Method::DELETE, format!("{logs}/{log}"), None),
        (Method::PATCH, view.clone(), Some(&rename)),
        (Method::DELETE, view, None),
        (Method::DELETE, format!("{attachments}/{attachment}"), None),
        (Method::DELETE, task, None),
    ];
    for (method, path, body) in &requests {
        f.assert_status(
            &f.admin,
            (method.clone(), path, *body),
            StatusCode::FORBIDDEN,
            "入れない Admin",
        )
        .await;
    }
    // 対照: どれも残っていて、オーナーは整理できる
    for (method, path, body) in &requests {
        let (status, response) = f.send(&f.owner, method.clone(), path, *body).await;
        assert!(status.is_success(), "{method} {path}: {status} {response}");
    }
}

/// 公開リンクを作れると、入れないプロジェクトのファイルを読めてしまう（TASK-733 が見える範囲を変える）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn an_admin_outside_a_closed_project_cannot_manage_its_folder_shares() {
    let f = fixture().await;
    let folder = f.insert_folder(Some(f.tp.project_id)).await;
    let base = format!("{}/drive/folders/{folder}/shares", f.tenant_path());
    let link = json!({ "type": "public_link", "permission": "viewer" });
    let share = format!("{base}/{}", f.create(&base, link.clone()).await);
    stop_inheriting(&f.app.state.db, f.tp.project_id).await;

    for request in [
        (Method::GET, base.as_str(), None),
        (Method::POST, base.as_str(), Some(&link)),
        (Method::DELETE, share.as_str(), None),
    ] {
        f.assert_status(&f.admin, request, StatusCode::FORBIDDEN, "入れない Admin")
            .await;
    }
    f.assert_status(
        &f.owner,
        (Method::DELETE, &share, None),
        StatusCode::NO_CONTENT,
        "オーナー",
    )
    .await;
}
