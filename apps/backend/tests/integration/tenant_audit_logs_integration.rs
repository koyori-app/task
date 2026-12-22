//! テナントの監査ログの閲覧（TASK-737）。オーナーと `Admin` が、自分のテナントの管理操作だけを読む。

use crate::common::{
    TestApp, TestUser, execute_sql, insert_extra_project, insert_tenant, json_body,
};
use axum::http::StatusCode;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use entity::project_members::{self, ProjectRole};
use entity::scopes::Scope;
use entity::tenant_members::{self, TenantRole};
use entity::{audit_logs, users};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use uuid::Uuid;

struct Fixture {
    app: TestApp,
    tenant_id: Uuid,
    owner: TestUser,
    admin: TestUser,
    base: DateTime<Utc>,
}

/// 挿す行。`secs` は `Fixture::base` から何秒前か。
struct Row {
    tenant_id: Option<Uuid>,
    actor_id: Option<Uuid>,
    action: &'static str,
    resource: (&'static str, String),
    secs: i64,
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
    let admin = app.insert_user_default().await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    insert_role(&app, tenant_id, admin.id, TenantRole::Admin).await;
    Fixture {
        app,
        tenant_id,
        owner,
        admin,
        base: DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("timestamp"),
    }
}

impl Fixture {
    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    fn path(&self, query: &str) -> String {
        format!("/v1/tenants/{}/audit-logs?{query}", self.tenant_id)
    }

    /// このテナントの `tenant.update` の行。
    fn row(&self, secs: i64) -> Row {
        Row {
            tenant_id: Some(self.tenant_id),
            actor_id: Some(self.owner.id),
            action: "tenant.update",
            resource: ("tenant", self.tenant_id.to_string()),
            secs,
        }
    }

    async fn insert(&self, row: Row) -> Uuid {
        let id = Uuid::new_v4();
        audit_logs::ActiveModel {
            id: Set(id),
            actor_id: Set(row.actor_id),
            actor_type: Set(audit_logs::ActorType::User),
            action: Set(row.action.into()),
            resource_type: Set(row.resource.0.into()),
            resource_id: Set(row.resource.1),
            tenant_id: Set(row.tenant_id),
            metadata: Set(Some(json!({ "before": null }))),
            ip_address: Set(Some("203.0.113.42".into())),
            user_agent: Set(Some("audit-view-test".into())),
            created_at: Set((self.base - Duration::seconds(row.secs)).into()),
        }
        .insert(&self.app.state.db)
        .await
        .expect("insert audit log");
        id
    }

    async fn status(&self, query: &str) -> StatusCode {
        self.app.get_with_session(&self.path(query)).await.status()
    }

    async fn list(&self, query: &str) -> Value {
        let response = self.app.get_with_session(&self.path(query)).await;
        assert_eq!(response.status(), StatusCode::OK, "query: {query}");
        json_body(response).await
    }

    async fn ids(&self, query: &str) -> Vec<String> {
        ids_of(&self.list(query).await)
    }
}

fn ids_of(body: &Value) -> Vec<String> {
    let logs = body["logs"].as_array().expect("logs");
    logs.iter()
        .map(|log| log["id"].as_str().expect("id").to_owned())
        .collect()
}

fn strings(ids: &[Uuid]) -> Vec<String> {
    ids.iter().map(Uuid::to_string).collect()
}

#[tokio::test]
async fn owners_and_admins_read_newest_first() {
    let mut f = fixture().await;
    let newest = f.insert(f.row(1)).await;
    let mut tied = [f.insert(f.row(5)).await, f.insert(f.row(5)).await];
    tied.sort_by(|a, b| b.cmp(a));
    let expected = strings(&[newest, tied[0], tied[1]]);

    for user in [f.owner.clone(), f.admin.clone()] {
        f.login(&user).await;
        assert_eq!(f.ids("").await, expected);
    }
}

#[tokio::test]
async fn everyone_else_is_refused() {
    let mut f = fixture().await;
    f.insert(f.row(1)).await;
    let member = f.app.insert_user_default().await;
    let viewer = f.app.insert_user_default().await;
    let guest = f.app.insert_user_default().await;
    let other_owner = f.app.insert_user_default().await;
    let system_admin = f.app.insert_user(true, false).await;
    insert_role(&f.app, f.tenant_id, member.id, TenantRole::Member).await;
    insert_role(&f.app, f.tenant_id, viewer.id, TenantRole::Viewer).await;
    insert_tenant(&f.app.state.db, other_owner.id).await;
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(insert_extra_project(&f.app, f.tenant_id).await),
        user_id: Set(guest.id),
        role: Set(ProjectRole::Admin),
    }
    .insert(&f.app.state.db)
    .await
    .expect("insert guest");

    f.app.reset_session_client();
    assert_eq!(f.status("").await, StatusCode::UNAUTHORIZED);
    for (name, user) in [
        ("Member", &member),
        ("Viewer", &viewer),
        ("guest", &guest),
        ("another tenant's owner", &other_owner),
        ("system admin", &system_admin),
    ] {
        f.login(user).await;
        assert_eq!(f.status("").await, StatusCode::FORBIDDEN, "{name}");
    }

    let admin = f.admin.clone();
    f.login(&admin).await;
    assert_eq!(f.status("").await, StatusCode::OK);
}

#[tokio::test]
async fn rows_of_other_tenants_never_leak() {
    let mut f = fixture().await;
    let other_owner = f.app.insert_user_default().await;
    let other_tenant = insert_tenant(&f.app.state.db, other_owner.id).await;
    let mine = f.insert(f.row(10)).await;
    for tenant_id in [Some(other_tenant), None] {
        for secs in [1, 20, 21] {
            let row = f.row(secs);
            f.insert(Row { tenant_id, ..row }).await;
        }
    }

    // 相手のテナントの行を指すカーソル
    f.login(&other_owner).await;
    let theirs = f
        .app
        .get_with_session(&format!("/v1/tenants/{other_tenant}/audit-logs?limit=1"))
        .await;
    assert_eq!(theirs.status(), StatusCode::OK);
    let cursor = json_body(theirs).await["next_cursor"]
        .as_str()
        .expect("next_cursor")
        .to_owned();

    let owner = f.owner.clone();
    f.login(&owner).await;
    for query in [
        String::new(),
        format!("tenant_id={other_tenant}"),
        format!("cursor={cursor}"),
    ] {
        assert_eq!(f.ids(&query).await, strings(&[mine]), "query: {query}");
    }
}

#[tokio::test]
async fn pages_past_the_maximum_without_gaps() {
    let mut f = fixture().await;
    let mut rows = Vec::new();
    for i in 0..201 {
        // 頁の境目（200 行目）をまたぐ同じ時刻の行を作る
        let secs = if i >= 197 { 197 } else { i };
        rows.push((secs, f.insert(f.row(secs)).await));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let expected: Vec<String> = rows.iter().map(|(_, id)| id.to_string()).collect();
    let owner = f.owner.clone();
    f.login(&owner).await;

    let first = f.list("limit=500").await;
    let cursor = first["next_cursor"].as_str().expect("next_cursor");
    assert_eq!(ids_of(&first), expected[..200]);
    let last = f.list(&format!("limit=500&cursor={cursor}")).await;
    assert_eq!(ids_of(&last), expected[200..]);
    assert!(last.get("next_cursor").is_none(), "{last}");

    assert_eq!(f.ids("").await, expected[..50]);
}

#[tokio::test]
async fn only_management_actions_are_returned() {
    let mut f = fixture().await;
    let system_admin = f.app.insert_user(true, false).await;
    let shown = f.insert(f.row(2)).await;
    let row = f.row(3);
    let bot = f
        .insert(Row {
            action: "bot.created",
            ..row
        })
        .await;
    let row = f.row(1);
    let hidden = f
        .insert(Row {
            action: "task.description_revision.delete",
            ..row
        })
        .await;

    let admin = f.admin.clone();
    f.login(&admin).await;
    assert_eq!(f.ids("").await, strings(&[shown, bot]));
    assert!(f.ids("action=task.").await.is_empty());

    // 対照: システム管理者の口では返る
    f.login(&system_admin).await;
    let response = f
        .app
        .get_with_session(&format!("/v1/admin/audit-logs?tenant_id={}", f.tenant_id))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        ids_of(&json_body(response).await),
        strings(&[hidden, shown, bot])
    );
}

#[tokio::test]
async fn tokens_cannot_read_the_log() {
    let mut f = fixture().await;
    f.insert(f.row(1)).await;
    let owner = f.owner.clone();
    let (device, _) = service::desktop_auth::create_device_token(
        &f.app.state.db,
        &f.app.state.settings.personal_token_secret,
        owner.id,
        "laptop".into(),
        Utc::now(),
    )
    .await
    .expect("device token");
    let mut tokens = vec![("Device Token", device)];
    for (name, scope) in [("api", Scope::Api), ("read_api", Scope::ReadApi)] {
        let pat = f
            .app
            .insert_pat(owner.id, f.tenant_id, vec![scope], None)
            .await;
        tokens.push((name, pat));
    }
    for (name, token) in &tokens {
        let response = f.app.get_with_bearer(&f.path(""), token).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{name}");
    }

    f.login(&owner).await;
    assert_eq!(f.status("").await, StatusCode::OK);
}

#[tokio::test]
async fn actors_and_target_users_are_named() {
    let mut f = fixture().await;
    // 所属の無い人（除名した人）も名前で出る
    let removed = f.app.insert_user_default().await;
    let name = users::Entity::find_by_id(removed.id)
        .one(&f.app.state.db)
        .await
        .expect("select user")
        .expect("user")
        .username;
    for (secs, actor_id, resource) in [
        (1, Some(removed.id), ("user", f.admin.id.to_string())),
        (2, Some(f.owner.id), ("bot", removed.id.to_string())),
        (3, None, ("user", "not-a-uuid".to_owned())),
        (4, Some(f.owner.id), ("tenant", removed.id.to_string())),
    ] {
        let row = f.row(secs);
        f.insert(Row {
            actor_id,
            resource,
            ..row
        })
        .await;
    }
    let admin = f.admin.clone();
    f.login(&admin).await;

    let body = f.list("").await;
    let logs = &body["logs"];
    assert_eq!(logs[0]["actor"]["id"], json!(removed.id));
    assert_eq!(logs[0]["actor"]["username"], json!(name));
    assert_eq!(logs[0]["actor"].get("email"), None);
    assert_eq!(logs[0]["resource_user"]["id"], json!(f.admin.id));
    assert_eq!(logs[1]["resource_user"]["username"], json!(name));
    assert_eq!(logs[2]["actor"], Value::Null);
    assert_eq!(logs[2]["resource_user"], Value::Null);
    assert_eq!(logs[3]["resource_user"], Value::Null);
    assert_eq!(logs[0]["ip_address"], "203.0.113.42");
    assert_eq!(logs[0]["user_agent"], "audit-view-test");
}

#[tokio::test]
async fn filters_match_the_admin_endpoint() {
    let mut f = fixture().await;
    let newest = f.insert(f.row(1)).await;
    let row = f.row(2);
    let added = f
        .insert(Row {
            action: "tenant.member.add",
            actor_id: Some(f.admin.id),
            resource: ("user", f.admin.id.to_string()),
            ..row
        })
        .await;
    let oldest = f.insert(f.row(3)).await;
    let owner = f.owner.clone();
    f.login(&owner).await;

    // `+00:00` の `+` はクエリで空白に読まれるので `Z` で出す
    let at = |secs| (f.base - Duration::seconds(secs)).to_rfc3339_opts(SecondsFormat::Secs, true);
    for (query, expected) in [
        ("action=tenant.member.".to_owned(), vec![added]),
        ("action=tenant.member_".to_owned(), vec![]),
        ("action=%25".to_owned(), vec![]),
        (format!("actor_id={}", f.admin.id), vec![added]),
        ("resource_type=user".to_owned(), vec![added]),
        (format!("resource_id={}", f.admin.id), vec![added]),
        (format!("from={}", at(2)), vec![newest, added]),
        (format!("to={}", at(2)), vec![added, oldest]),
        (format!("from={0}&to={0}", at(2)), vec![added]),
    ] {
        assert_eq!(f.ids(&query).await, strings(&expected), "query: {query}");
    }
    for query in ["cursor=broken", "from=yesterday", "to=tomorrow"] {
        assert_eq!(f.status(query).await, StatusCode::BAD_REQUEST, "{query}");
    }
}

#[tokio::test]
async fn the_two_factor_policy_applies() {
    let mut f = fixture().await;
    f.insert(f.row(1)).await;
    let admin = f.admin.clone();
    f.login(&admin).await;
    assert_eq!(f.status("").await, StatusCode::OK);

    execute_sql(
        &f.app.state.db,
        "UPDATE tenants SET require_2fa = true WHERE id = $1",
        vec![f.tenant_id.into()],
    )
    .await;
    let response = f.app.get_with_session(&f.path("")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(response).await["message"], "2fa-setup-required");
}

/// TASK-736 が書いた行が、そのままこの口から読める。
#[tokio::test]
async fn a_recorded_operation_shows_up() {
    let mut f = fixture().await;
    let member = f.app.insert_user_default().await;
    insert_role(&f.app, f.tenant_id, member.id, TenantRole::Member).await;
    let owner = f.owner.clone();
    f.login(&owner).await;
    let path = format!("/v1/tenants/{}/members/{}", f.tenant_id, member.id);
    let response = f
        .app
        .put_json_with_session(&path, json!({ "role": "Viewer" }))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let recorded = audit_logs::Entity::find()
        .filter(audit_logs::Column::TenantId.eq(f.tenant_id))
        .one(&f.app.state.db)
        .await
        .expect("select audit log")
        .expect("audit log");

    let body = f.list("").await;
    assert_eq!(ids_of(&body), strings(&[recorded.id]));
    let log = &body["logs"][0];
    assert_eq!(log["action"], "tenant.member.role.change");
    assert_eq!(log["metadata"]["before"], "Member");
    assert_eq!(log["metadata"]["after"], "Viewer");
    assert_eq!(log["actor"]["id"], json!(owner.id));
    assert_eq!(log["resource_user"]["id"], json!(member.id));
}
