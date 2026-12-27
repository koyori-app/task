//! テナントの管理操作を監査ログに残す（TASK-736）。操作と記録は同じトランザクションで確定する。

use crate::common::{TestApp, TestUser, execute_sql, insert_passkey, insert_tenant};
use axum::http::{StatusCode, header};
use common::error::AppError;
use entity::tenant_members::TenantRole;
use entity::{audit_logs, personal_tokens, tenant_invitations, tenant_members, tenants, users};
use job::tenant_invitation_email::{issue_and_enqueue, resend_and_enqueue};
use reqwest::multipart::{Form, Part};
use reqwest::{Method, RequestBuilder};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Statement,
    TransactionTrait,
};
use serde_json::{Value, json};
use service::audit::AuditOrigin;
use service::storage::LocalStorageBackend;
use service::tenant_invitations::{invitation_token, send_slot_key};
use std::future::Future;
use std::time::Duration;
use uuid::Uuid;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const USER_AGENT: &str = "tenant-audit-test";
const CLIENT_IP: &str = "203.0.113.42";

struct Fixture {
    app: TestApp,
    tenant_id: Uuid,
    owner: TestUser,
    admin: TestUser,
    member: TestUser,
    /// テナントに居ない人
    outsider: TestUser,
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
    let app = TestApp::new_with_trusted_proxy_hops(1).await;
    let owner = app.insert_user_default().await;
    let admin = app.insert_user_default().await;
    let member = app.insert_user_default().await;
    let outsider = app.insert_user_default().await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    insert_role(&app, tenant_id, admin.id, TenantRole::Admin).await;
    insert_role(&app, tenant_id, member.id, TenantRole::Member).await;
    Fixture {
        app,
        tenant_id,
        owner,
        admin,
        member,
        outsider,
    }
}

impl Fixture {
    fn db(&self) -> &DatabaseConnection {
        &self.app.state.db
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.app
            .session_client()
            .request(method, format!("{}{path}", self.app.base_url()))
            .header(header::USER_AGENT, USER_AGENT)
            .header("x-forwarded-for", CLIENT_IP)
    }

    /// テナント配下の `path` をログイン中の利用者で叩き、期待のステータスと本文を確かめる。
    async fn call(&self, method: Method, path: &str, body: Value, expected: StatusCode) -> Value {
        let path = format!("/v1/tenants/{}{path}", self.tenant_id);
        send(self.request(method, &path).json(&body), expected).await
    }

    async fn upload_icon(&self, expected: StatusCode) {
        let form = Form::new().part("file", Part::bytes(PNG.to_vec()).file_name("icon.png"));
        let path = format!("/v1/tenants/{}/icon", self.tenant_id);
        send(self.request(Method::POST, &path).multipart(form), expected).await;
    }

    async fn revoke_all(&self, expected: StatusCode) {
        let request = self.request(Method::DELETE, "/v1/personal_tokens/revoke-all");
        let body = json!({ "confirm_tenant_id": self.tenant_id });
        send(request.json(&body), expected).await;
    }

    /// このテナントの行（古い順）。
    async fn rows(&self) -> Vec<audit_logs::Model> {
        audit_logs::Entity::find()
            .filter(audit_logs::Column::TenantId.eq(self.tenant_id))
            .order_by_asc(audit_logs::Column::CreatedAt)
            .all(self.db())
            .await
            .expect("select audit logs")
    }

    /// 行がちょうど `count` 行あることを確かめ、最後の行の中身を照らす。
    async fn assert_last(
        &self,
        count: usize,
        actor: &TestUser,
        action: &str,
        resource: (&str, Uuid),
        metadata: Value,
    ) {
        let rows = self.rows().await;
        assert_eq!(rows.len(), count, "{action}: {rows:#?}");
        let row = rows.last().expect("audit log");
        assert_eq!(row.action, action);
        assert_eq!(row.actor_id, Some(actor.id), "{action}");
        assert_eq!(row.actor_type, audit_logs::ActorType::User, "{action}");
        assert_eq!(row.resource_type, resource.0, "{action}");
        assert_eq!(row.resource_id, resource.1.to_string(), "{action}");
        assert_eq!(row.metadata, Some(metadata), "{action}");
        assert_eq!(row.user_agent.as_deref(), Some(USER_AGENT), "{action}");
        assert_eq!(row.ip_address.as_deref(), Some(CLIENT_IP), "{action}");
    }

    async fn username(&self, user: &TestUser) -> String {
        self.user(user).await.username
    }

    async fn user(&self, user: &TestUser) -> users::Model {
        users::Entity::find_by_id(user.id)
            .one(self.db())
            .await
            .expect("select user")
            .expect("user exists")
    }

    async fn invitation(&self, id: Uuid) -> tenant_invitations::Model {
        tenant_invitations::Entity::find_by_id(id)
            .one(self.db())
            .await
            .expect("select invitation")
            .expect("invitation exists")
    }

    async fn token_of(&self, invitation_id: Uuid) -> String {
        let generation = self.invitation(invitation_id).await.generation;
        let secret = &self.app.state.settings.personal_token_secret;
        invitation_token(invitation_id, generation, secret).expect("token")
    }

    /// 送信の間隔の枠を空け、同じ宛先へ続けて送れるようにする。
    async fn clear_send_slot(&self, email: &str) {
        let redis = &self.app.state.redis_client;
        let mut conn = redis.conn.acquire().await.expect("redis acquire");
        let _: () = redis::cmd("DEL")
            .arg(send_slot_key(self.tenant_id, email))
            .query_async(&mut conn)
            .await
            .expect("redis DEL");
    }

    async fn issue(&self, email: &str) -> Uuid {
        let pool = &self.app.state.pg_pool;
        let role = TenantRole::Member;
        issue_and_enqueue(
            pool,
            self.tenant_id,
            email,
            &role,
            self.owner.id,
            no_origin(),
        )
        .await
        .expect("issue invitation")
    }
}

async fn send(request: RequestBuilder, expected: StatusCode) -> Value {
    let response = request.send().await.expect("send");
    let (status, url) = (response.status(), response.url().clone());
    let body = response.json().await.unwrap_or(Value::Null);
    assert_eq!(status, expected, "{url}: {body}");
    body
}

fn no_origin() -> AuditOrigin {
    AuditOrigin {
        ip_address: None,
        user_agent: None,
    }
}

fn id_of(body: &Value) -> Uuid {
    body["id"].as_str().expect("id").parse().expect("uuid")
}

#[tokio::test]
async fn updating_the_tenant_records_the_changed_fields() {
    let mut f = fixture().await;
    let admin = f.admin.clone();
    f.login(&admin).await;
    let resource = ("tenant", f.tenant_id);
    let update = json!({
        "name": "改名",
        "description": "あ".repeat(1_001),
        "icon_url": "data:image/png;base64,iVBORw0KGgo=",
    });

    f.call(Method::PUT, "", update.clone(), StatusCode::OK)
        .await;
    let excerpt = "あ".repeat(1_000);
    let metadata = json!({
        "changed_fields": ["name", "description", "icon_url"],
        "before": { "name": "Test Tenant", "description": "" },
        "after": { "name": "改名", "description": excerpt },
    });
    f.assert_last(1, &admin, "tenant.update", resource, metadata)
        .await;

    // 同じ値をもう一度送っても増えない
    f.call(Method::PUT, "", update, StatusCode::OK).await;
    assert_eq!(f.rows().await.len(), 1);

    // `before` は直前の値
    f.call(Method::PUT, "", json!({ "name": "再改名" }), StatusCode::OK)
        .await;
    let metadata = json!({
        "changed_fields": ["name"],
        "before": { "name": "改名" },
        "after": { "name": "再改名" },
    });
    f.assert_last(2, &admin, "tenant.update", resource, metadata)
        .await;
}

#[tokio::test]
async fn uploading_an_icon_records_that_it_changed() {
    let mut f = fixture().await;
    let admin = f.admin.clone();
    f.login(&admin).await;
    let resource = ("tenant", f.tenant_id);

    f.upload_icon(StatusCode::OK).await;
    let metadata = json!({ "changed_fields": ["icon_url"], "before": {}, "after": {} });
    f.assert_last(1, &admin, "tenant.update", resource, metadata)
        .await;

    execute_sql(
        f.db(),
        "UPDATE tenants SET icon_emoji = '🦊' WHERE id = $1",
        vec![f.tenant_id.into()],
    )
    .await;
    f.upload_icon(StatusCode::OK).await;
    let metadata = json!({
        "changed_fields": ["icon_emoji", "icon_url"],
        "before": { "icon_emoji": "🦊" },
        "after": { "icon_emoji": null },
    });
    f.assert_last(2, &admin, "tenant.update", resource, metadata)
        .await;
}

#[tokio::test]
async fn an_owner_deleting_the_tenant_leaves_its_identity() {
    let mut f = fixture().await;
    let owner = f.owner.clone();
    f.login(&owner).await;
    let tenant = tenants::Entity::find_by_id(f.tenant_id)
        .one(f.db())
        .await
        .expect("select tenant")
        .expect("tenant");
    f.call(Method::DELETE, "", Value::Null, StatusCode::NO_CONTENT)
        .await;

    let rows = audit_logs::Entity::find()
        .filter(audit_logs::Column::ResourceId.eq(f.tenant_id.to_string()))
        .all(f.db())
        .await
        .expect("select audit logs");
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].action, "tenant.delete");
    assert_eq!(rows[0].resource_type, "tenant");
    assert_eq!(rows[0].actor_id, Some(owner.id));
    assert_eq!(rows[0].tenant_id, None);
    assert_eq!(
        rows[0].metadata,
        Some(json!({
            "tenant_id": f.tenant_id,
            "tenant_display_id": tenant.display_id,
            "tenant_name": tenant.name,
        }))
    );
}

#[tokio::test]
async fn policy_and_quota_changes_record_both_values() {
    let mut f = fixture().await;
    let admin = f.admin.clone();
    // パスキーは TOTP と違い、パスワードのログインを途中で止めない
    insert_passkey(f.db(), admin.id).await;
    f.login(&admin).await;
    let resource = ("tenant", f.tenant_id);

    for (count, enabled) in [(1, true), (2, false)] {
        // 2 回目は同じ値なので増えない
        for _ in 0..2 {
            let body = json!({ "enabled": enabled });
            f.call(Method::POST, "/require-2fa", body, StatusCode::OK)
                .await;
        }
        let metadata = json!({ "before": !enabled, "after": enabled });
        f.assert_last(
            count,
            &admin,
            "tenant.require_2fa.update",
            resource,
            metadata,
        )
        .await;
    }
    for (count, before, after) in [
        (3, Value::Null, json!(1_048_576)),
        (4, json!(1_048_576), Value::Null),
    ] {
        for _ in 0..2 {
            let body = json!({ "quota_bytes": after });
            f.call(Method::PATCH, "/drive/quota", body, StatusCode::OK)
                .await;
        }
        let metadata = json!({ "before": before, "after": after });
        f.assert_last(
            count,
            &admin,
            "tenant.drive_quota.update",
            resource,
            metadata,
        )
        .await;
    }
}

#[tokio::test]
async fn public_access_changes_record_both_values_and_need_a_session() {
    let mut f = fixture().await;
    let owner = f.owner.clone();
    f.login(&owner).await;
    let project_id =
        crate::forge_commit_links_integration::insert_project(&f.app, f.tenant_id, "PUB").await;

    for (count, enabled) in [(1, true), (2, false)] {
        // 2 回目は同じ値なので増えない
        for _ in 0..2 {
            let body = json!({ "allow_public_projects": enabled });
            f.call(Method::PUT, "/public-projects", body, StatusCode::OK)
                .await;
        }
        let metadata = json!({ "before": !enabled, "after": enabled });
        f.assert_last(
            count,
            &owner,
            "tenant.public_projects.update",
            ("tenant", f.tenant_id),
            metadata,
        )
        .await;
    }

    let path = format!("/projects/{project_id}/public-access");
    let closed =
        json!({ "is_public": false, "public_attachments": false, "public_reviews": false });
    let opened = json!({ "is_public": true, "public_attachments": true, "public_reviews": false });
    for _ in 0..2 {
        f.call(Method::PUT, &path, opened.clone(), StatusCode::OK)
            .await;
    }
    f.assert_last(
        3,
        &owner,
        "tenant.project.public_access.update",
        ("project", project_id),
        json!({ "before": closed, "after": opened }),
    )
    .await;

    // インターネットへ開く切り替えは、write:project・write:tenant を持つ PAT でも通らない
    let token = f
        .app
        .insert_pat(
            owner.id,
            f.tenant_id,
            vec![
                entity::scopes::Scope::WriteProject,
                entity::scopes::Scope::WriteTenant,
            ],
            None,
        )
        .await;
    for (path, body) in [
        (format!("/v1/tenants/{}{path}", f.tenant_id), closed),
        (
            format!("/v1/tenants/{}/public-projects", f.tenant_id),
            json!({ "allow_public_projects": true }),
        ),
    ] {
        let res = reqwest::Client::new()
            .put(format!("{}{path}", f.app.base_url()))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .expect("put with pat");
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(f.rows().await.len(), 3);
}

#[tokio::test]
async fn revoking_all_tokens_records_the_counts() {
    let mut f = fixture().await;
    let owner = f.owner.clone();
    let other = insert_tenant(f.db(), f.member.id).await;
    // 取り消し済みの 1 本は、どちらの数にも入らない
    f.app
        .insert_pat(f.member.id, f.tenant_id, vec![], None)
        .await;
    execute_sql(
        f.db(),
        "UPDATE personal_tokens SET revoked = true WHERE user_id = $1",
        vec![f.member.id.into()],
    )
    .await;
    f.app
        .insert_pat(f.member.id, f.tenant_id, vec![], None)
        .await;
    f.app
        .insert_pat_in_tenants(f.member.id, &[f.tenant_id, other], vec![], None)
        .await;
    f.login(&owner).await;
    let bot = f
        .call(
            Method::POST,
            "/bots",
            json!({ "username": format!("audit-bot-{}", &f.tenant_id.to_string()[..8]), "role": "Member" }),
            StatusCode::CREATED,
        )
        .await;
    f.app
        .insert_pat(id_of(&bot), f.tenant_id, vec![], None)
        .await;
    let before = f.rows().await.len();

    f.revoke_all(StatusCode::NO_CONTENT).await;
    let resource = ("tenant", f.tenant_id);
    let metadata = json!({ "revoked_count": 2, "unbound_count": 1 });
    // BOT の鍵ごとの行も従来どおり 1 行残る
    f.assert_last(
        before + 2,
        &owner,
        "tenant.pat.revoke_all",
        resource,
        metadata,
    )
    .await;
    assert_eq!(f.rows().await[before].action, "bot.token_revoked");

    f.revoke_all(StatusCode::NO_CONTENT).await;
    let metadata = json!({ "revoked_count": 0, "unbound_count": 0 });
    f.assert_last(
        before + 3,
        &owner,
        "tenant.pat.revoke_all",
        resource,
        metadata,
    )
    .await;
}

#[tokio::test]
async fn member_changes_record_the_target_and_roles() {
    let mut f = fixture().await;
    let (owner, target) = (f.owner.clone(), f.outsider.clone());
    f.login(&owner).await;
    let username = f.username(&target).await;
    let resource = ("user", target.id);
    let path = format!("/members/{}", target.id);

    let body = json!({ "user_id": target.id, "role": "Member" });
    f.call(Method::POST, "/members", body, StatusCode::CREATED)
        .await;
    let metadata = json!({ "tenant_id": f.tenant_id, "username": username, "before": null, "after": "Member" });
    f.assert_last(1, &owner, "tenant.member.add", resource, metadata)
        .await;

    let body = json!({ "role": "Admin", "department": "開発" });
    f.call(Method::PUT, &path, body, StatusCode::OK).await;
    let metadata = json!({ "tenant_id": f.tenant_id, "username": username, "before": "Member", "after": "Admin" });
    f.assert_last(2, &owner, "tenant.member.role.change", resource, metadata)
        .await;

    // ロールが動かない更新は残さない
    let body = json!({ "role": "Admin", "department": "営業" });
    f.call(Method::PUT, &path, body, StatusCode::OK).await;
    assert_eq!(f.rows().await.len(), 2);

    f.call(Method::DELETE, &path, Value::Null, StatusCode::NO_CONTENT)
        .await;
    let metadata =
        json!({ "tenant_id": f.tenant_id, "username": username, "before": "Admin", "after": null });
    f.assert_last(3, &owner, "tenant.member.remove", resource, metadata)
        .await;

    // 自分で抜けたときは、操作者と対象が同じ
    let admin = f.admin.clone();
    f.login(&admin).await;
    let path = format!("/members/{}", admin.id);
    f.call(Method::DELETE, &path, Value::Null, StatusCode::NO_CONTENT)
        .await;
    let metadata = json!({ "tenant_id": f.tenant_id, "username": f.username(&admin).await, "before": "Admin", "after": null });
    let resource = ("user", admin.id);
    f.assert_last(4, &admin, "tenant.member.remove", resource, metadata)
        .await;
}

#[tokio::test]
async fn invitations_record_the_recipient_and_never_the_token() {
    let mut f = fixture().await;
    let (owner, admin, guest, other) = (
        f.owner.clone(),
        f.admin.clone(),
        f.outsider.clone(),
        f.app.insert_user_default().await,
    );
    let mut tokens = Vec::new();
    f.login(&owner).await;

    // 作成、ロールを変えた作り直し
    let mut id = Uuid::nil();
    for (count, role) in [(1, "Viewer"), (2, "Member")] {
        f.clear_send_slot(&guest.email).await;
        let body = json!({ "email": guest.email, "role": role });
        let created = f
            .call(Method::POST, "/invitations", body, StatusCode::CREATED)
            .await;
        id = id_of(&created);
        let metadata = json!({ "tenant_id": f.tenant_id, "email": guest.email, "role": role });
        let resource = ("tenant_invitation", id);
        f.assert_last(
            count,
            &owner,
            "tenant.invitation.create",
            resource,
            metadata,
        )
        .await;
        tokens.push(f.token_of(id).await);
    }

    // 再送は、再送した人が操作者
    f.login(&admin).await;
    f.clear_send_slot(&guest.email).await;
    let path = format!("/invitations/{id}/resend");
    f.call(Method::POST, &path, Value::Null, StatusCode::OK)
        .await;
    let metadata = json!({ "tenant_id": f.tenant_id, "email": guest.email, "role": "Member" });
    let resource = ("tenant_invitation", id);
    f.assert_last(3, &admin, "tenant.invitation.resend", resource, metadata)
        .await;
    tokens.push(f.token_of(id).await);

    // 取り消し
    let body = json!({ "email": other.email, "role": "Member" });
    let created = f
        .call(Method::POST, "/invitations", body, StatusCode::CREATED)
        .await;
    let revoked = id_of(&created);
    tokens.push(f.token_of(revoked).await);
    let path = format!("/invitations/{revoked}");
    f.call(Method::DELETE, &path, Value::Null, StatusCode::NO_CONTENT)
        .await;
    let metadata = json!({ "tenant_id": f.tenant_id, "email": other.email, "role": "Member" });
    let resource = ("tenant_invitation", revoked);
    f.assert_last(5, &admin, "tenant.invitation.revoke", resource, metadata)
        .await;

    // リンクからの承諾。操作者も対象も承諾した本人
    f.login(&guest).await;
    let request = f.request(Method::POST, "/v1/invitations/accept");
    let body = json!({ "token": f.token_of(id).await });
    send(request.json(&body), StatusCode::CREATED).await;
    let tenant_id = f.tenant_id;
    let accepted = |username: String, invitation_id: Uuid| {
        json!({
            "tenant_id": tenant_id,
            "username": username,
            "before": null,
            "after": "Member",
            "invitation_id": invitation_id,
            "invited_by": admin.id,
        })
    };
    let metadata = accepted(f.username(&guest).await, id);
    let resource = ("user", guest.id);
    f.assert_last(6, &guest, "tenant.member.add", resource, metadata)
        .await;

    // 自分宛ての一覧からの承諾
    f.login(&admin).await;
    f.clear_send_slot(&other.email).await;
    let body = json!({ "email": other.email, "role": "Member" });
    let created = f
        .call(Method::POST, "/invitations", body, StatusCode::CREATED)
        .await;
    let id = id_of(&created);
    tokens.push(f.token_of(id).await);
    f.login(&other).await;
    let path = format!("/v1/invitations/{id}/accept");
    send(f.request(Method::POST, &path), StatusCode::CREATED).await;
    let metadata = accepted(f.username(&other).await, id);
    let resource = ("user", other.id);
    f.assert_last(8, &other, "tenant.member.add", resource, metadata)
        .await;

    let logged = format!("{:?}", f.rows().await);
    for token in tokens {
        let (_, signature) = token.split_once('.').expect("token has a signature");
        assert!(!logged.contains(signature), "招待のトークンが残っている");
    }
}

/// 断られた操作は行を増やさない。対照として、直後の正当な 1 回で 1 行増える。
#[tokio::test]
async fn rejected_operations_leave_no_rows() {
    let mut f = fixture().await;
    let (owner, member) = (f.owner.clone(), f.member.clone());
    let invitation = f.issue("pending@example.com").await;
    let before = f.rows().await.len();
    let target = format!("/members/{}", f.admin.id);
    let pending = format!("/invitations/{invitation}");
    let forbidden = StatusCode::FORBIDDEN;

    f.login(&member).await;
    for (method, path, body) in [
        (Method::PUT, "", json!({ "name": "拒否" })),
        (Method::DELETE, "", Value::Null),
        (Method::POST, "/require-2fa", json!({ "enabled": true })),
        (Method::PATCH, "/drive/quota", json!({ "quota_bytes": 1 })),
        (
            Method::POST,
            "/members",
            json!({ "user_id": f.outsider.id, "role": "Member" }),
        ),
        (Method::PUT, &target, json!({ "role": "Member" })),
        (Method::DELETE, &target, Value::Null),
        (
            Method::POST,
            "/invitations",
            json!({ "email": "denied@example.com", "role": "Member" }),
        ),
        (Method::POST, &format!("{pending}/resend"), Value::Null),
        (Method::DELETE, &pending, Value::Null),
    ] {
        f.call(method, path, body, forbidden).await;
    }
    f.upload_icon(forbidden).await;
    f.revoke_all(forbidden).await;
    // 他人宛ての招待は承諾できない
    let request = f.request(Method::POST, "/v1/invitations/accept");
    let body = json!({ "token": f.token_of(invitation).await });
    send(request.json(&body), forbidden).await;

    f.login(&owner).await;
    let missing = format!("/invitations/{}", Uuid::new_v4());
    for (method, path, body, expected) in [
        (
            Method::PUT,
            "",
            json!({ "name": "" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::PATCH,
            "/drive/quota",
            json!({ "quota_bytes": -1 }),
            StatusCode::BAD_REQUEST,
        ),
        (
            Method::POST,
            "/members",
            json!({ "user_id": member.id, "role": "Member" }),
            StatusCode::CONFLICT,
        ),
        (Method::DELETE, &missing, Value::Null, StatusCode::NOT_FOUND),
        (
            Method::POST,
            "/require-2fa",
            json!({ "enabled": true }),
            forbidden,
        ),
    ] {
        f.call(method, path, body, expected).await;
    }
    assert_eq!(f.rows().await.len(), before);

    f.call(Method::PUT, "", json!({ "name": "対照" }), StatusCode::OK)
        .await;
    assert_eq!(f.rows().await.len(), before + 1);
}

/// 比べる状態。どれかの操作が片方だけ確定すれば変わる。
#[derive(Debug, PartialEq)]
struct Snapshot {
    tenant: Option<tenants::Model>,
    members: Vec<tenant_members::Model>,
    invitations: Vec<tenant_invitations::Model>,
    tokens: Vec<personal_tokens::Model>,
    audit_logs: u64,
    jobs: i64,
}

async fn snapshot(f: &Fixture) -> Snapshot {
    let db = f.db();
    let jobs = db
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT COUNT(*) AS count FROM apalis.jobs WHERE job_type = 'tenant_invitation_email'",
        ))
        .await
        .expect("count jobs")
        .expect("count row")
        .try_get("", "count")
        .expect("count column");
    Snapshot {
        tenant: tenants::Entity::find_by_id(f.tenant_id)
            .one(db)
            .await
            .expect("tenant"),
        members: tenant_members::Entity::find()
            .filter(tenant_members::Column::TenantId.eq(f.tenant_id))
            .order_by_asc(tenant_members::Column::Id)
            .all(db)
            .await
            .expect("members"),
        invitations: tenant_invitations::Entity::find()
            .filter(tenant_invitations::Column::TenantId.eq(f.tenant_id))
            .all(db)
            .await
            .expect("invitations"),
        tokens: personal_tokens::Entity::find()
            .filter(personal_tokens::Column::UserId.eq(f.member.id))
            .all(db)
            .await
            .expect("tokens"),
        audit_logs: audit_logs::Entity::find().count(db).await.expect("logs"),
        jobs,
    }
}

/// 記録の INSERT が失敗したら、操作も残らない。
#[tokio::test]
async fn a_failed_record_rolls_the_operation_back() {
    let f = fixture().await;
    let (db, pool, id, owner) = (f.db(), &f.app.state.pg_pool, f.tenant_id, f.owner.id);
    insert_passkey(db, owner).await;
    f.app.insert_pat(f.member.id, id, vec![], None).await;
    let email = f.outsider.email.clone();
    let invitation_id = f.issue(&email).await;
    let guest = f.user(&f.outsider).await;
    let dir = std::env::temp_dir().join(format!("tenant-audit-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let storage = LocalStorageBackend::new(&dir);
    let before = snapshot(&f).await;

    // ip_address は VARCHAR(45) なので、46 文字で INSERT が失敗する
    let bad = || AuditOrigin {
        ip_address: Some("x".repeat(46)),
        user_agent: None,
    };
    macro_rules! assert_rolled_back {
        ($name:literal, $call:expr) => {
            let error = format!("{:?}", $call.await.expect_err($name));
            // 記録より手前で断られたのではないこと
            assert!(
                error.contains("character varying(45)"),
                "{}: {error}",
                $name
            );
            assert_eq!(snapshot(&f).await, before, $name);
        };
    }

    let update = serde_json::from_value(json!({ "name": "記録の失敗" })).expect("payload");
    assert_rolled_back!(
        "update_tenant",
        service::tenant_icon::update_tenant(db, &storage, id, owner, update, bad())
    );
    let png = PNG.into();
    assert_rolled_back!(
        "upload",
        service::tenant_icon::upload(db, &storage, "http://localhost", id, owner, png, bad())
    );
    let files = std::fs::read_dir(&dir).expect("read dir").count();
    assert_eq!(files, 0, "巻き戻した画像は残さない");
    assert_rolled_back!(
        "delete_owned",
        service::tenants::delete_owned(db, &storage, id, owner, bad())
    );
    assert_rolled_back!(
        "set_tenant_require_2fa",
        service::two_factor::set_tenant_require_2fa(db, id, owner, true, bad())
    );
    let config = &f.app.state.drive_config;
    assert_rolled_back!(
        "set_quota",
        service::drive_files::set_quota(db, id, owner, Some(1), config, bad())
    );
    assert_rolled_back!(
        "revoke_all_tenant_tokens",
        service::bots::revoke_all_tenant_tokens(db, id, owner, bad())
    );
    let (tenant, member, role) = (id.into(), f.member.id, TenantRole::Member);
    assert_rolled_back!(
        "add_member",
        service::tenant_members::add_member(db, tenant, owner, guest.id, role, bad())
    );
    let update = serde_json::from_value(json!({ "role": "Viewer" })).expect("payload");
    assert_rolled_back!(
        "update_member",
        service::tenant_members::update_member(db, id.into(), owner, member, update, bad())
    );
    assert_rolled_back!(
        "remove_member",
        service::tenant_members::remove_member(db, id.into(), owner, member, bad())
    );
    assert_rolled_back!(
        "revoke",
        service::tenant_invitations::revoke(db, id, invitation_id, owner, bad())
    );
    let invitation = f.invitation(invitation_id).await;
    assert_rolled_back!(
        "accept",
        service::tenant_invitations::accept(db, &guest, invitation, bad())
    );
    let role = TenantRole::Viewer;
    assert_rolled_back!(
        "issue_and_enqueue",
        issue_and_enqueue(pool, id, &email, &role, owner, bad())
    );
    assert_rolled_back!(
        "resend_and_enqueue",
        resend_and_enqueue(pool, id, invitation_id, owner, bad())
    );
    std::fs::remove_dir_all(&dir).expect("remove dir");
}

async fn backend_pid(conn: &impl ConnectionTrait) -> i32 {
    conn.query_one_raw(Statement::from_string(
        DatabaseBackend::Postgres,
        "SELECT pg_backend_pid() AS pid",
    ))
    .await
    .expect("query pid")
    .expect("pid row")
    .try_get("", "pid")
    .expect("pid")
}

/// `pid` の接続が持つロックを、ほかの接続が待ち始めるまで待つ。
async fn wait_blocked_by(f: &Fixture, pid: i32, name: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !common::db::query_one_bool(
            f.db(),
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                WHERE datname = current_database() AND ? = ANY(pg_blocking_pids(pid)))",
            vec![pid.into()],
        )
        .await
        .expect("blocking query")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{name} はロックを待つ"));
}

/// `operation` がテナント行を待っている間、所属・招待の行をまだ取っていないことを確かめる。
/// 先に取っていると、「テナント行 → CASCADE で配下の行」と進むテナントの削除とデッドロックする。
/// 記録の時刻が待った後になること（監査ログが実際の順に並ぶこと）も見る。
async fn assert_waits_without_child_rows<T, E>(
    f: &Fixture,
    name: &str,
    operation: impl Future<Output = Result<T, E>>,
) where
    E: std::fmt::Debug,
{
    let holder = f.db().begin().await.expect("begin holder");
    let pid = backend_pid(&holder).await;
    let tenant = || vec![f.tenant_id.into()];
    execute_sql(
        &holder,
        "SELECT 1 FROM tenants WHERE id = $1 FOR UPDATE",
        tenant(),
    )
    .await;

    let check = async {
        wait_blocked_by(f, pid, name).await;
        execute_sql(&holder, "SET LOCAL lock_timeout = '1s'", vec![]).await;
        for table in ["tenant_members", "tenant_invitations"] {
            let sql = format!("SELECT 1 FROM {table} WHERE tenant_id = $1 FOR UPDATE");
            common::db::execute_bound(&holder, &sql, tenant())
                .await
                .unwrap_or_else(|e| panic!("{name} が {table} の行を先に取っている: {e}"));
        }
        let released = chrono::Utc::now();
        holder.rollback().await.expect("release holder");
        released
    };
    let (result, released) = tokio::join!(operation, check);
    result.unwrap_or_else(|e| panic!("{name}: {e:?}"));
    let last = f.rows().await.pop().expect("audit log");
    assert!(
        last.created_at >= released,
        "{name} の記録は、待った後の時刻になる"
    );
}

#[tokio::test]
async fn the_tenant_row_is_locked_before_members_and_invitations() {
    let f = fixture().await;
    let (db, pool, id, owner) = (f.db(), &f.app.state.pg_pool, f.tenant_id, f.owner.id);
    let email = "lock-order@example.com";
    let invitation_id = f.issue(email).await;

    let update = serde_json::from_value(json!({ "role": "Viewer" })).expect("payload");
    let member = f.member.id;
    assert_waits_without_child_rows(
        &f,
        "update_member",
        service::tenant_members::update_member(db, id.into(), owner, member, update, no_origin()),
    )
    .await;
    assert_waits_without_child_rows(
        &f,
        "issue_and_enqueue",
        issue_and_enqueue(pool, id, email, &TenantRole::Viewer, owner, no_origin()),
    )
    .await;
    assert_waits_without_child_rows(
        &f,
        "resend_and_enqueue",
        resend_and_enqueue(pool, id, invitation_id, owner, no_origin()),
    )
    .await;
    assert_waits_without_child_rows(
        &f,
        "revoke",
        service::tenant_invitations::revoke(db, id, invitation_id, owner, no_origin()),
    )
    .await;
    // 待った後に、それぞれの操作が 1 行ずつ残っている（先頭は準備の招待）
    let actions: Vec<String> = f.rows().await.into_iter().map(|row| row.action).collect();
    assert_eq!(
        actions,
        [
            "tenant.invitation.create",
            "tenant.member.role.change",
            "tenant.invitation.create",
            "tenant.invitation.resend",
            "tenant.invitation.revoke",
        ]
    );

    // 無いテナントでは、ロールの確認で断る（行を作らない）
    let missing =
        service::two_factor::set_tenant_require_2fa(db, Uuid::new_v4(), owner, false, no_origin())
            .await;
    assert!(matches!(missing, Err(AppError::NotFound)), "{missing:?}");
}

/// 先の一括失効のロックを待った要求は、先の要求が外した束縛を自分の件数に入れない。
#[tokio::test]
async fn a_concurrent_revoke_all_counts_only_what_it_unbound() {
    let f = fixture().await;
    let other = insert_tenant(f.db(), f.member.id).await;
    f.app
        .insert_pat_in_tenants(f.member.id, &[f.tenant_id, other], vec![], None)
        .await;

    let first = f.db().begin().await.expect("begin first");
    let pid = backend_pid(&first).await;
    let unbound = service::auth::unbind_tenant_from_tokens(&first, f.tenant_id)
        .await
        .expect("first unbind");
    assert_eq!((unbound.revoked.len(), unbound.kept), (0, 1));

    let second =
        service::bots::revoke_all_tenant_tokens(f.db(), f.tenant_id, f.owner.id, no_origin());
    let release = async {
        wait_blocked_by(&f, pid, "後の一括失効").await;
        first.commit().await.expect("commit first");
    };
    let (second, ()) = tokio::join!(second, release);
    second.expect("second revoke");
    let rows = f.rows().await;
    assert_eq!(rows.len(), 1, "{rows:#?}");
    let counts = json!({ "revoked_count": 0, "unbound_count": 0 });
    assert_eq!(rows[0].metadata, Some(counts));
}
