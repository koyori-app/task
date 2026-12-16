//! テナント `Admin` は、メンバーに載っていない閉じた共有プロジェクトにも入れる（TASK-733）。
//! 同じ条件の `Member`・`Viewer`・BOT の拒否と組にして確かめる。他人の個人プロジェクトは開かない。

use crate::common::{TestApp, json_body, stop_inheriting};
use axum::http::StatusCode;
use chrono::{Duration, Utc};
use entity::{
    drive_folders, projects,
    scopes::Scope,
    tenant_members::{self, TenantRole},
};
use reqwest::Method;
use reqwest::multipart::{Form, Part};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{Value, json};
use uuid::Uuid;

struct Actor {
    id: Uuid,
    token: String,
}

/// 誰も載っていない、継承を切った共有プロジェクトを 1 つ持つテナント。
/// セッションはオーナーでログインしたまま。
struct Fixture {
    app: TestApp,
    tenant_id: Uuid,
    closed: Uuid,
    status_id: String,
    /// 締切のあるタスク
    task: String,
    /// 日付の無いタスク
    undated: String,
    owner: Actor,
    admin: Actor,
    member: Actor,
    viewer: Actor,
    bot: Actor,
}

async fn join(app: &TestApp, tenant_id: Uuid, role: TenantRole) -> Actor {
    let user = app.insert_user_default().await;
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(user.id),
        role: Set(role),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert tenant member");
    let token = app
        .insert_pat(user.id, tenant_id, vec![Scope::Api], None)
        .await;
    Actor { id: user.id, token }
}

async fn create_bot(app: &TestApp, tenant_id: Uuid) -> Actor {
    let bots = format!("/v1/tenants/{tenant_id}/bots");
    let res = app
        .post_json_with_session(&bots, json!({ "username": "closed-bot", "role": "Member" }))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let id = uuid(&json_body(res).await["id"]);
    let res = app
        .post_json_with_session(
            &format!("{bots}/{id}/tokens"),
            json!({
                "name": "closed",
                "scopes": ["read:project", "read:task", "write:task"],
                "project_ids": null,
                "expires_at": Utc::now() + Duration::days(30),
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let token = json_body(res).await["token"].as_str().unwrap().to_owned();
    Actor { id, token }
}

fn uuid(value: &Value) -> Uuid {
    value.as_str().expect("id").parse().expect("uuid")
}

async fn fixture() -> Fixture {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tenant_id = app.insert_tenant_project(owner.id).await.tenant_id;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let token = app
        .insert_pat(owner.id, tenant_id, vec![Scope::Api], None)
        .await;
    let mut f = Fixture {
        admin: join(&app, tenant_id, TenantRole::Admin).await,
        member: join(&app, tenant_id, TenantRole::Member).await,
        viewer: join(&app, tenant_id, TenantRole::Viewer).await,
        bot: create_bot(&app, tenant_id).await,
        owner: Actor {
            id: owner.id,
            token,
        },
        app,
        tenant_id,
        closed: Uuid::nil(),
        status_id: String::new(),
        task: String::new(),
        undated: String::new(),
    };
    let projects = format!("{}/projects", f.tenant_path());
    let project = f
        .ok(
            &f.owner,
            Method::POST,
            &projects,
            Some(json!({ "name": "closed" })),
        )
        .await;
    f.closed = uuid(&project["id"]);
    stop_inheriting(&f.app.state.db, f.closed).await;
    let statuses = f
        .ok(&f.owner, Method::GET, &f.closed_path("/statuses"), None)
        .await;
    f.status_id = statuses[0]["id"].as_str().expect("status").to_owned();
    f.task = f
        .create_task(json!({ "soft_deadline": "2026-10-15T00:00:00Z" }))
        .await;
    f.undated = f.create_task(json!({})).await;
    f
}

impl Fixture {
    fn tenant_path(&self) -> String {
        format!("/v1/tenants/{}", self.tenant_id)
    }

    fn closed_path(&self, rest: &str) -> String {
        format!("{}/projects/{}{rest}", self.tenant_path(), self.closed)
    }

    fn task_path(&self, rest: &str) -> String {
        self.closed_path(&format!("/tasks/{}{rest}", self.task))
    }

    /// 載っていない `Admin` 以外の、断られる人
    fn outsiders(&self) -> [(&'static str, &Actor); 3] {
        [
            ("Member", &self.member),
            ("Viewer", &self.viewer),
            ("BOT", &self.bot),
        ]
    }

    async fn send(
        &self,
        actor: &Actor,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = reqwest::Client::new()
            .request(method, format!("{}{path}", self.app.base_url()))
            .bearer_auth(&actor.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("send");
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn ok(&self, actor: &Actor, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, response) = self.send(actor, method.clone(), path, body).await;
        assert!(status.is_success(), "{method} {path}: {status} {response}");
        response
    }

    async fn forbidden(
        &self,
        who: &str,
        actor: &Actor,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) {
        let (status, response) = self.send(actor, method.clone(), path, body).await;
        assert_eq!(
            (status, response["message"].as_str()),
            (StatusCode::FORBIDDEN, Some("forbidden")),
            "{who}: {method} {path}: {response}"
        );
    }

    /// 同じ要求を `Member` は断られ、載っていない `Admin` は通る。
    async fn admin_only(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        self.forbidden("Member", &self.member, method.clone(), path, body.clone())
            .await;
        self.ok(&self.admin, method, path, body).await
    }

    async fn create_task(&self, extra: Value) -> String {
        let mut body = json!({ "title": "閉じたタスク", "status_id": self.status_id });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let task = self
            .ok(
                &self.owner,
                Method::POST,
                &self.closed_path("/tasks"),
                Some(body),
            )
            .await;
        task["id"].as_str().expect("id").to_owned()
    }

    /// `Member` の個人プロジェクトの ID と、そのステータスの ID。
    async fn member_inbox(&self) -> (Uuid, Value) {
        let path = format!("{}/users/me/personal-project", self.tenant_path());
        let id = uuid(&self.ok(&self.member, Method::GET, &path, None).await["id"]);
        let path = format!("{}/projects/{id}/statuses", self.tenant_path());
        let statuses = self.ok(&self.member, Method::GET, &path, None).await;
        (id, statuses[0]["id"].clone())
    }

    async fn assign(&self, user: &Actor) -> (StatusCode, Value) {
        self.send(
            &self.owner,
            Method::POST,
            &self.task_path("/assignees"),
            Some(json!({ "user_id": user.id, "role": "primary" })),
        )
        .await
    }

    /// 閉じたプロジェクトかそのタスクが出る一覧（プロジェクト・ホーム・予定・期間なし）の結果。
    async fn listed(&self, actor: &Actor) -> [bool; 4] {
        let get = async |rest: &str| {
            self.ok(
                actor,
                Method::GET,
                &format!("{}{rest}", self.tenant_path()),
                None,
            )
            .await
            .to_string()
        };
        let closed = self.closed.to_string();
        [
            get("/projects").await.contains(&closed),
            get("/users/me/dashboard").await.contains(&closed),
            get("/schedule?from=2026-10-12&to=2026-10-25")
                .await
                .contains(&self.task),
            get("/schedule/unscheduled").await.contains(&self.undated),
        ]
    }

    async fn my_tasks(&self, actor: &Actor) -> Vec<String> {
        let path = format!("{}/users/me/tasks?filter=all", self.tenant_path());
        let body = self.ok(actor, Method::GET, &path, None).await;
        let ids: Vec<String> = body["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(body["total"], ids.len());
        ids
    }

    async fn notification_types(&self, actor: &Actor) -> Vec<String> {
        let body = self
            .ok(actor, Method::GET, "/v1/users/me/notifications", None)
            .await;
        body["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["notification_type"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn is_assignable(&self, user: &Actor) -> bool {
        self.ok(
            &self.owner,
            Method::GET,
            &self.closed_path("/assignable-users"),
            None,
        )
        .await
        .as_array()
        .unwrap()
        .iter()
        .any(|u| uuid(&u["id"]) == user.id)
    }

    async fn is_notifiable(&self, user: &Actor) -> bool {
        service::notifications::notifiable_user_ids(&self.app.state.db, self.closed)
            .await
            .unwrap()
            .contains(&user.id)
    }
}

#[tokio::test]
async fn lists_show_a_closed_project_to_an_unlisted_admin_only() {
    let f = fixture().await;
    assert_eq!(f.listed(&f.admin).await, [true; 4], "Admin");
    for (who, actor) in [("Member", &f.member), ("Viewer", &f.viewer)] {
        assert_eq!(f.listed(actor).await, [false; 4], "{who}");
    }
    let projects = format!("{}/projects", f.tenant_path());
    let body = f.ok(&f.bot, Method::GET, &projects, None).await;
    assert!(!body.to_string().contains(&f.closed.to_string()), "BOT");
}

#[tokio::test]
async fn an_unlisted_admin_works_inside_and_manages_a_closed_project() {
    let f = fixture().await;

    for (who, actor) in f.outsiders() {
        f.forbidden(who, actor, Method::GET, &f.task_path(""), None)
            .await;
    }
    f.admin_only(Method::GET, &f.task_path(""), None).await;
    let task = json!({ "title": "Admin のタスク", "status_id": f.status_id });
    f.admin_only(Method::POST, &f.closed_path("/tasks"), Some(task))
        .await;
    let rename = json!({ "title": "改題" });
    f.admin_only(Method::PUT, &f.task_path(""), Some(rename))
        .await;

    let members = f.closed_path("/members");
    let viewer = format!("{members}/{}", f.viewer.id);
    f.admin_only(Method::GET, &members, None).await;
    let add = json!({ "user_id": f.viewer.id, "role": "Viewer" });
    f.admin_only(Method::POST, &members, Some(add)).await;
    let promote = json!({ "role": "Member" });
    f.admin_only(Method::PUT, &viewer, Some(promote)).await;

    // 開いている間は Member も入れるので、閉じている今のうちに拒否を見る
    let open = json!({ "inherit_tenant_members": true });
    f.admin_only(Method::PUT, &f.closed_path(""), Some(open))
        .await;
    let close = json!({ "inherit_tenant_members": false });
    let body = f
        .ok(&f.admin, Method::PUT, &f.closed_path(""), Some(close))
        .await;
    assert_eq!(body["inherit_tenant_members"], false);

    // 最後の 1 人は、閉じたままでは外せない（Q3 の制限は残る）。もう 1 人居れば外せる
    let add = json!({ "user_id": f.owner.id, "role": "Admin" });
    f.ok(&f.admin, Method::POST, &members, Some(add)).await;
    f.admin_only(Method::DELETE, &viewer, None).await;
}

/// 降格すると、次の要求から閉じたプロジェクトが見えなくなる。担当とウォッチの行は残っている。
#[tokio::test]
async fn a_demoted_admin_loses_the_closed_project_on_the_next_request() {
    let f = fixture().await;
    let (status, body) = f.assign(&f.admin).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    f.ok(&f.admin, Method::POST, &f.task_path("/watch"), None)
        .await;
    assert_eq!(f.my_tasks(&f.admin).await, [f.task.as_str()]);
    assert!(!f.notification_types(&f.admin).await.is_empty());

    let res = f
        .app
        .put_json_with_session(
            &format!("{}/members/{}", f.tenant_path(), f.admin.id),
            json!({ "role": "Member" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    f.forbidden(
        "降格後",
        &f.admin,
        Method::GET,
        &f.task_path("/comments"),
        None,
    )
    .await;
    f.forbidden("降格後", &f.admin, Method::GET, &f.task_path(""), None)
        .await;
    assert_eq!(f.listed(&f.admin).await, [false; 4]);
    assert!(f.my_tasks(&f.admin).await.is_empty());
    assert!(f.notification_types(&f.admin).await.is_empty());
    assert!(!f.is_assignable(&f.admin).await);
    assert!(!f.is_notifiable(&f.admin).await);
}

/// My Tasks の絞り込みは、入れるプロジェクトのタスクと自分の Inbox のタスクを落とさない。
#[tokio::test]
async fn my_tasks_keeps_tasks_of_projects_the_user_can_enter() {
    let f = fixture().await;
    let (inbox, status_id) = f.member_inbox().await;
    let inbox_path = format!("{}/projects/{inbox}", f.tenant_path());
    let mine = f
        .ok(
            &f.member,
            Method::POST,
            &format!("{inbox_path}/tasks"),
            Some(json!({
                "title": "下書き",
                "status_id": status_id,
                "assignees": [{ "user_id": f.member.id, "role": "primary" }],
            })),
        )
        .await;
    let add = json!({ "user_id": f.member.id, "role": "Member" });
    f.ok(
        &f.admin,
        Method::POST,
        &f.closed_path("/members"),
        Some(add),
    )
    .await;
    let (status, body) = f.assign(&f.member).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let mut expected = [f.task.clone(), mine["id"].as_str().unwrap().to_owned()];
    expected.sort();
    let mut got = f.my_tasks(&f.member).await;
    got.sort();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn an_unlisted_admin_is_assigned_mentioned_and_notified() {
    let f = fixture().await;
    for (actor, expected) in [(&f.admin, true), (&f.member, false), (&f.bot, false)] {
        assert_eq!(f.is_assignable(actor).await, expected);
        assert_eq!(f.is_notifiable(actor).await, expected);
    }
    let (status, body) = f.assign(&f.member).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = f.assign(&f.admin).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let comment = format!("<@{}> <@{}> 見て", f.admin.id, f.member.id);
    f.ok(
        &f.owner,
        Method::POST,
        &f.task_path("/comments"),
        Some(json!({ "body": comment })),
    )
    .await;
    let mut types = f.notification_types(&f.admin).await;
    types.sort();
    assert_eq!(types, ["assigned", "mentioned"]);
    assert!(f.notification_types(&f.member).await.is_empty());
}

#[tokio::test]
#[serial_test::serial(drive)]
async fn an_unlisted_admin_reads_and_writes_drive_files_of_a_closed_project() {
    let f = fixture().await;
    let folder = Uuid::new_v4();
    drive_folders::ActiveModel {
        id: Set(folder),
        name: Set("閉じたフォルダ".into()),
        parent_id: Set(None),
        tenant_id: Set(f.tenant_id),
        project_id: Set(Some(f.closed)),
        created_by: Set(f.owner.id),
        created_at: Set(Utc::now().into()),
    }
    .insert(&f.app.state.db)
    .await
    .expect("insert folder");
    let files = format!("{}/drive/files", f.tenant_path());
    let part = Part::bytes(b"# spec\n\nclosedword\n".to_vec())
        .file_name("spec.md")
        .mime_str("text/markdown")
        .unwrap();
    let response = reqwest::Client::new()
        .post(format!("{}{files}", f.app.base_url()))
        .bearer_auth(&f.owner.token)
        .multipart(
            Form::new()
                .text("folder_id", folder.to_string())
                .part("file", part),
        )
        .send()
        .await
        .expect("upload");
    assert_eq!(response.status(), StatusCode::CREATED);
    let file = format!("{files}/{}", uuid(&json_body(response).await["id"]));

    f.admin_only(Method::GET, &format!("{files}?folder_id={folder}"), None)
        .await;
    f.admin_only(Method::GET, &file, None).await;
    let rename = json!({ "name": "renamed.md" });
    f.admin_only(Method::PATCH, &file, Some(rename)).await;
    let search = f.closed_path("/documents/search?q=closedword");
    assert_eq!(f.admin_only(Method::GET, &search, None).await["total"], 1);
    let content = json!({ "content": "# spec\n\nreplaced\n" });
    f.admin_only(Method::PUT, &format!("{file}/content"), Some(content))
        .await;
}

/// 他人の個人プロジェクト（Inbox）は、オーナーには開き、テナント `Admin` には開かない。
#[tokio::test]
async fn an_admin_cannot_enter_the_inbox_of_another_user() {
    let f = fixture().await;
    let (inbox_id, status_id) = f.member_inbox().await;
    let path = format!("{}/projects/{inbox_id}", f.tenant_path());
    let task = json!({ "title": "x", "status_id": status_id });
    let tasks = format!("{path}/tasks");

    f.forbidden("Admin", &f.admin, Method::GET, &path, None)
        .await;
    f.forbidden("Admin", &f.admin, Method::POST, &tasks, Some(task.clone()))
        .await;
    f.ok(&f.owner, Method::GET, &path, None).await;
    f.ok(&f.owner, Method::POST, &tasks, Some(task)).await;

    for rest in [
        "/projects",
        "/users/me/dashboard",
        "/schedule?from=2026-10-12&to=2026-10-25",
        "/schedule/unscheduled",
    ] {
        let list = format!("{}{rest}", f.tenant_path());
        let body = f.ok(&f.admin, Method::GET, &list, None).await;
        assert!(!body.to_string().contains(&inbox_id.to_string()), "{rest}");
    }
}

/// ロールは、プロジェクトが属するテナントのものだけが効く。
#[tokio::test]
async fn an_admin_role_does_not_reach_projects_of_another_tenant() {
    let f = fixture().await;
    let db = &f.app.state.db;
    let stranger = f.app.insert_user_default().await;
    let other = f.app.insert_tenant_project(stranger.id).await;
    stop_inheriting(db, other.project_id).await;

    let path = format!("{}/projects/{}", f.tenant_path(), other.project_id);
    let (status, _) = f.send(&f.admin, Method::GET, &path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert!(
        !service::access::can_access_project(db, f.tenant_id, other.project_id, f.admin.id)
            .await
            .unwrap()
    );
    let candidates = vec![other.project_id, f.closed];
    let visible =
        service::access::visible_project_ids(db, f.tenant_id, candidates.clone(), f.admin.id)
            .await
            .unwrap();
    assert_eq!(visible, [f.closed].into());
    let visible = service::access::visible_project_ids(db, other.tenant_id, candidates, f.admin.id)
        .await
        .unwrap();
    assert!(visible.is_empty(), "所属していないテナント");
}

#[tokio::test]
async fn token_binding_still_limits_an_admin() {
    let f = fixture().await;
    let open = projects::Entity::find()
        .all(&f.app.state.db)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.tenant_id == f.tenant_id && p.id != f.closed)
        .expect("fixture project");
    let token = f
        .app
        .insert_pat(
            f.admin.id,
            f.tenant_id,
            vec![Scope::Api],
            Some(vec![open.id]),
        )
        .await;
    let bound = Actor {
        id: f.admin.id,
        token,
    };
    let (status, _) = f
        .send(&bound, Method::GET, &f.closed_path("/tasks"), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let open_tasks = format!("{}/projects/{}/tasks", f.tenant_path(), open.id);
    f.ok(&bound, Method::GET, &open_tasks, None).await;
    f.ok(&f.admin, Method::GET, &f.closed_path("/tasks"), None)
        .await;
}
