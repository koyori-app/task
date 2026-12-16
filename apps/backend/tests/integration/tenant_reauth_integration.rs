//! セキュリティに関わるテナントの操作は、セッションと直近の本人確認（再認証）を求める（TASK-734）。
//!
//! 有効期間は `passkey_reauth_integration.rs` と同じく 5 秒にして、余分に待って期限を切らす。
//! ログインが必ず印を立てるので、印が 1 度も無いセッションはここでは作れない
//! （`service::reauth::is_fresh` の単体テストが見る）。

use crate::common::{TestApp, TestUser, insert_passkey};
use axum::http::StatusCode;
use chrono::Utc;
use entity::scopes::Scope;
use entity::tenant_members::{self, TenantRole};
use entity::{personal_tokens, tenant_invitations, tenants};
use reqwest::{Method, Response};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const WINDOW_SECS: u64 = 5;

/// メソッド・パス・本文・本人確認の後の応答
type Call = (Method, String, Value, StatusCode);

struct Fixture {
    app: TestApp,
    owner: TestUser,
    member: TestUser,
    candidate: TestUser,
    tenant_id: Uuid,
    invited_email: String,
    pending_invitation: Uuid,
}

impl Fixture {
    async fn new() -> Self {
        let app = TestApp::new_with_reauth_window(WINDOW_SECS).await;
        let owner = app.insert_user_default().await;
        let member = app.insert_user_default().await;
        let candidate = app.insert_user_default().await;
        let tenant_id = app.insert_tenant_project(owner.id).await.tenant_id;
        insert_member(&app, tenant_id, member.id).await;
        let pending_invitation = insert_invitation(&app, tenant_id, owner.id).await;
        Self {
            app,
            owner,
            member,
            candidate,
            tenant_id,
            invited_email: unique_email(),
            pending_invitation,
        }
    }

    fn path(&self, rest: &str) -> String {
        format!("/v1/tenants/{}{rest}", self.tenant_id)
    }

    /// `Admin` を付ける 4 つの操作
    fn grants(&self) -> Vec<Call> {
        vec![
            (
                Method::POST,
                self.path("/members"),
                json!({ "user_id": self.candidate.id, "role": "Admin" }),
                StatusCode::CREATED,
            ),
            (
                Method::PUT,
                self.path(&format!("/members/{}", self.member.id)),
                json!({ "role": "Admin" }),
                StatusCode::OK,
            ),
            (
                Method::POST,
                self.path("/invitations"),
                json!({ "email": self.invited_email, "role": "Admin" }),
                StatusCode::CREATED,
            ),
            (
                Method::POST,
                self.path(&format!("/invitations/{}/resend", self.pending_invitation)),
                json!({}),
                StatusCode::OK,
            ),
        ]
    }

    /// 本人確認の要る操作の全部。テナントの削除は最後に置く
    fn guarded(&self) -> Vec<Call> {
        let mut calls = vec![
            (
                Method::POST,
                self.path("/require-2fa"),
                json!({ "enabled": true }),
                StatusCode::OK,
            ),
            (
                Method::DELETE,
                "/v1/personal_tokens/revoke-all".into(),
                json!({ "confirm_tenant_id": self.tenant_id }),
                StatusCode::NO_CONTENT,
            ),
        ];
        calls.extend(self.grants());
        calls.push((
            Method::DELETE,
            self.path(""),
            json!({}),
            StatusCode::NO_CONTENT,
        ));
        calls
    }

    /// 断った操作が触ってはならない行の今の値
    async fn snapshot(&self) -> (Option<tenants::Model>, Vec<(Uuid, TenantRole)>, Vec<Value>) {
        let db = &self.app.state.db;
        let tenant = tenants::Entity::find_by_id(self.tenant_id)
            .one(db)
            .await
            .expect("tenant");
        let mut members: Vec<_> = tenant_members::Entity::find()
            .filter(tenant_members::Column::TenantId.eq(self.tenant_id))
            .all(db)
            .await
            .expect("members")
            .into_iter()
            .map(|row| (row.user_id, row.role))
            .collect();
        members.sort_by_key(|(id, _)| *id);
        let mut rest: Vec<_> = tenant_invitations::Entity::find()
            .filter(tenant_invitations::Column::TenantId.eq(self.tenant_id))
            .all(db)
            .await
            .expect("invitations")
            .into_iter()
            .map(|row| json!([row.id, row.generation, row.expires_at]))
            .collect();
        let live_tokens = personal_tokens::Entity::find()
            .filter(personal_tokens::Column::UserId.eq(self.owner.id))
            .filter(personal_tokens::Column::Revoked.eq(false))
            .all(db)
            .await
            .expect("tokens")
            .len();
        rest.push(json!(live_tokens));
        (tenant, members, rest)
    }

    async fn send(&self, (method, path, body, _): &Call, bearer: Option<&str>) -> Response {
        let mut request = self
            .app
            .session_client()
            .request(method.clone(), format!("{}{path}", self.app.base_url()))
            .json(body);
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        request.send().await.expect("send")
    }

    async fn let_the_login_expire(&mut self) {
        let owner = self.owner.clone();
        self.app
            .login_session_no_content(&owner.email, &owner.password)
            .await;
        tokio::time::sleep(Duration::from_millis(WINDOW_SECS * 1000 + 1500)).await;
    }
}

async fn insert_member(app: &TestApp, tenant_id: Uuid, user_id: Uuid) {
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(user_id),
        role: Set(TenantRole::Member),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert member");
}

/// API で出すと宛先ごとの 60 秒の枠を使うので、再送の対象は DB に直に置く
async fn insert_invitation(app: &TestApp, tenant_id: Uuid, owner_id: Uuid) -> Uuid {
    let now = Utc::now();
    tenant_invitations::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        email: Set(unique_email()),
        role: Set(TenantRole::Admin),
        generation: Set(1),
        invited_by: Set(owner_id),
        expires_at: Set((now + chrono::Duration::days(1)).into()),
        created_at: Set(now.into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert invitation")
    .id
}

fn unique_email() -> String {
    format!("tenant-reauth-{}@example.com", Uuid::new_v4())
}

async fn assert_forbidden(res: Response, message: &str, what: &str) {
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "{what}");
    let body: Value = res.json().await.expect("error json");
    assert_eq!(body["message"], message, "{what}");
}

/// 期限を過ぎた印では何も変わらず、再認証の直後は同じ要求が通る。
#[tokio::test]
async fn guarded_operations_need_a_recent_reauth() {
    let mut f = Fixture::new().await;
    f.app
        .insert_pat(f.owner.id, f.tenant_id, vec![Scope::ReadTask], None)
        .await;
    f.let_the_login_expire().await;
    // 2FA 強制を有効にするには、本人の 2FA が要る
    insert_passkey(&f.app.state.db, f.owner.id).await;

    let before = f.snapshot().await;
    for call in f.guarded() {
        let what = format!("{} {}", call.0, call.1);
        assert_forbidden(f.send(&call, None).await, "reauth-required", &what).await;
        assert_eq!(f.snapshot().await, before, "{what}: 断ったら何も変えない");
    }

    // 招待と再送が通ることは、断った要求が 60 秒の送信の枠を使っていない証明も兼ねる
    for call in f.guarded() {
        let reauth = f
            .app
            .post_json_with_session(
                "/v1/auth/reauth/password",
                json!({ "password": f.owner.password }),
            )
            .await;
        assert_eq!(reauth.status(), StatusCode::NO_CONTENT, "再認証");
        let before = f.snapshot().await;
        let res = f.send(&call, None).await;
        assert_eq!(res.status(), call.3, "再認証の直後の {} {}", call.0, call.1);
        assert_ne!(f.snapshot().await, before, "{} {}", call.0, call.1);
    }
}

/// `Admin` を付けない操作とテナントの改名は、期限の切れたセッションでも従来どおり通る。
#[tokio::test]
async fn other_tenant_operations_do_not_need_a_reauth() {
    let mut f = Fixture::new().await;
    f.let_the_login_expire().await;

    let member = f.path(&format!("/members/{}", f.member.id));
    for call in [
        (
            Method::PUT,
            f.path(""),
            json!({ "name": "renamed" }),
            StatusCode::OK,
        ),
        (
            Method::POST,
            f.path("/members"),
            json!({ "user_id": f.candidate.id, "role": "Member" }),
            StatusCode::CREATED,
        ),
        (
            Method::PUT,
            member.clone(),
            json!({ "role": "Viewer" }),
            StatusCode::OK,
        ),
        (
            Method::PUT,
            member.clone(),
            json!({ "department": "開発" }),
            StatusCode::OK,
        ),
        (
            Method::POST,
            f.path("/invitations"),
            json!({ "email": f.invited_email, "role": "Member" }),
            StatusCode::CREATED,
        ),
        (Method::DELETE, member, json!({}), StatusCode::NO_CONTENT),
    ] {
        let res = f.send(&call, None).await;
        assert_eq!(res.status(), call.3, "{} {} {}", call.0, call.1, call.2);
    }
}

/// 本人確認の印はセッションにしか無い。`write:tenant` の PAT や Device Token が漏れても、
/// `Admin` を作れない。
#[tokio::test]
async fn bearer_tokens_cannot_grant_admin() {
    let f = Fixture::new().await;
    let pat = f
        .app
        .insert_pat(f.owner.id, f.tenant_id, vec![Scope::WriteTenant], None)
        .await;
    let (device, _) = service::desktop_auth::create_device_token(
        &f.app.state.db,
        &f.app.state.settings.personal_token_secret,
        f.owner.id,
        "laptop".into(),
        Utc::now(),
    )
    .await
    .expect("device token");

    let before = f.snapshot().await;
    for (kind, token) in [("PAT", &pat), ("Device Token", &device)] {
        for call in f.guarded() {
            let what = format!("{kind} {} {}", call.0, call.1);
            assert_forbidden(f.send(&call, Some(token)).await, "forbidden", &what).await;
            assert_eq!(f.snapshot().await, before, "{what}");
        }
    }

    // 対照: Member の追加は、どちらでも従来どおり通る
    for (token, user) in [
        (&pat, &f.candidate),
        (&device, &f.app.insert_user_default().await),
    ] {
        let call = (
            Method::POST,
            f.path("/members"),
            json!({ "user_id": user.id, "role": "Member" }),
            StatusCode::CREATED,
        );
        assert_eq!(f.send(&call, Some(token)).await.status(), call.3);
    }
}
