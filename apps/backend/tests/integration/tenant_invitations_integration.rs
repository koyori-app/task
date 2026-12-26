use crate::common::{TestApp, TestUser, insert_tenant};
use apalis::prelude::Data;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use entity::{scopes::Scope, tenant_invitations, tenant_members::TenantRole, tenants, users};
use job::tenant_invitation_email::{TenantInvitationEmailJob, process};
use job::tenant_invitation_retention::{EXPIRED_GRACE_DAYS, purge_once};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter, QuerySelect,
    TransactionTrait,
};
use serde_json::{Value, json};
use service::tenant_invitations::{
    DAILY_SEND_LIMIT, HOURLY_SEND_LIMIT, TTL_DAYS, invitation_token, release_send_slot,
    send_slot_key, try_acquire_send_slot, try_consume_send_quota,
};
use uuid::Uuid;

// テナントへのメール招待（TASK-184）の統合テスト。
// 仕様は docs/dev/design/tenant-project-authz.md の「招待」。

fn job_state(app: &TestApp) -> job::JobState {
    job::JobState {
        settings: app.state.settings.clone(),
        db: app.state.db.clone(),
        redis_client: app.state.redis_client.clone(),
        smtp_client: app.state.smtp_client.clone(),
        http_client: app.state.http_client.clone(),
        review_summary_storage: app.state.review_summary_storage.clone(),
        github_issue_sync_storage: app.state.github_issue_sync_storage.clone(),
        pg_pool: app.state.pg_pool.clone(),
        oauth_settings: app.state.oauth_settings.clone(),
    }
}

fn invitations_path(tenant_id: Uuid) -> String {
    format!("/v1/tenants/{tenant_id}/invitations")
}

fn unique_email() -> String {
    format!("invitee-{}@example.com", Uuid::new_v4())
}

async fn login(app: &mut TestApp, user: &TestUser) {
    app.reset_session_client();
    app.login_session(&user.email, &user.password).await;
}

async fn invite(app: &TestApp, tenant_id: Uuid, email: &str, role: &str) -> reqwest::Response {
    app.post_json_with_session(
        &invitations_path(tenant_id),
        json!({ "email": email, "role": role }),
    )
    .await
}

async fn invite_ok(app: &TestApp, tenant_id: Uuid, email: &str, role: &str) -> Uuid {
    let res = invite(app, tenant_id, email, role).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let body: Value = res.json().await.expect("invitation json");
    Uuid::parse_str(body["id"].as_str().expect("invitation id")).expect("uuid")
}

async fn current_generation(app: &TestApp, invitation_id: Uuid) -> i32 {
    tenant_invitations::Entity::find_by_id(invitation_id)
        .one(&app.state.db)
        .await
        .expect("find invitation")
        .expect("invitation exists")
        .generation
}

async fn run_job(app: &TestApp, invitation_id: Uuid, generation: i32) {
    process(
        TenantInvitationEmailJob::new(invitation_id, generation),
        Data::new(job_state(app)),
    )
    .await
    .expect("invitation email job");
}

/// 今の世代の送信ジョブを 1 回走らせ、届いたメールのリンクからトークンを取り出す。
async fn send_and_take_token(app: &TestApp, invitation_id: Uuid, email: &str) -> String {
    run_job(
        app,
        invitation_id,
        current_generation(app, invitation_id).await,
    )
    .await;
    let mail = app
        .sent_mails()
        .into_iter()
        .rev()
        .find(|m| m.to == email)
        .expect("invitation mail was sent");
    let start = mail.text.find("token=").expect("mail has accept link") + "token=".len();
    mail.text[start..]
        .split_whitespace()
        .next()
        .expect("token")
        .to_string()
}

async fn clear_send_slot(app: &TestApp, tenant_id: Uuid, email: &str) {
    let mut conn = app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis acquire");
    let _: () = redis::cmd("DEL")
        .arg(send_slot_key(tenant_id, email))
        .query_async(&mut conn)
        .await
        .expect("redis DEL");
}

async fn accept(app: &TestApp, token: &str) -> reqwest::Response {
    app.post_json_with_session("/v1/invitations/accept", json!({ "token": token }))
        .await
}

/// 宛先のアドレスを持つ利用者を作る（招待の後に登録した人に当たる）。
async fn register_as(app: &TestApp, email: &str) -> TestUser {
    let mut user = app.insert_user(false, false).await;
    let mut active: users::ActiveModel = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("user exists")
        .into();
    active.email = Set(email.to_string());
    active.update(&app.state.db).await.expect("update email");
    user.email = email.to_string();
    user
}

async fn assert_recipient_routes_rejected(
    app: &TestApp,
    invitation_id: Uuid,
    bearer: Option<&str>,
    status: StatusCode,
    message: &str,
) {
    for (method, path) in [
        (
            reqwest::Method::GET,
            "/v1/invitations?cursor=broken".to_owned(),
        ),
        (
            reqwest::Method::GET,
            "/v1/invitations?limit=invalid".to_owned(),
        ),
        (
            reqwest::Method::POST,
            format!("/v1/invitations/{invitation_id}/accept"),
        ),
        (
            reqwest::Method::DELETE,
            format!("/v1/invitations/{invitation_id}"),
        ),
    ] {
        let mut request = app
            .client()
            .request(method.clone(), format!("{}{path}", app.base_url));
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), status, "{method} {path}");
        assert_eq!(response.json::<Value>().await.unwrap()["message"], message);
    }
}

#[tokio::test]
async fn recipient_routes_require_a_verified_interactive_account() {
    use sea_orm::IntoActiveModel;

    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let recipient = app.insert_user(false, false).await;
    let tenant = app.insert_tenant_project(owner.id).await;
    login(&mut app, &owner).await;
    let id = invite_ok(&app, tenant.tenant_id, &recipient.email, "Member").await;

    app.reset_session_client();
    assert_recipient_routes_rejected(&app, id, None, StatusCode::UNAUTHORIZED, "unauthorized")
        .await;
    let token = app
        .insert_pat(owner.id, tenant.tenant_id, vec![Scope::WriteTenant], None)
        .await;
    assert_recipient_routes_rejected(&app, id, Some(&token), StatusCode::FORBIDDEN, "forbidden")
        .await;
    let (device_token, _) = service::desktop_auth::create_device_token(
        &app.state.db,
        &app.state.settings.personal_token_secret,
        recipient.id,
        "integration-test".into(),
        Utc::now(),
    )
    .await
    .unwrap();
    assert_recipient_routes_rejected(
        &app,
        id,
        Some(&device_token),
        StatusCode::FORBIDDEN,
        "forbidden",
    )
    .await;

    login(&mut app, &recipient).await;
    let mut account = users::Entity::find_by_id(recipient.id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into_active_model();
    account.email_verified = Set(false);
    let mut account = account
        .update(&app.state.db)
        .await
        .unwrap()
        .into_active_model();
    assert_recipient_routes_rejected(&app, id, None, StatusCode::FORBIDDEN, "email-not-verified")
        .await;

    account.email_verified = Set(true);
    account.is_suspended = Set(true);
    let mut account = account
        .update(&app.state.db)
        .await
        .unwrap()
        .into_active_model();
    assert_recipient_routes_rejected(&app, id, None, StatusCode::FORBIDDEN, "account-suspended")
        .await;

    account.is_suspended = Set(false);
    account.account_kind = Set(entity::users::AccountKind::Bot);
    account.bot_tenant_id = Set(Some(tenant.tenant_id));
    let password_hash = account.password_hash.clone().unwrap();
    account.password_hash = Set(None);
    account.email = Set(format!("{}@bots.task.invalid", recipient.id));
    let mut account = account
        .update(&app.state.db)
        .await
        .unwrap()
        .into_active_model();
    assert_recipient_routes_rejected(&app, id, None, StatusCode::FORBIDDEN, "forbidden").await;

    account.account_kind = Set(entity::users::AccountKind::Human);
    account.bot_tenant_id = Set(None);
    account.password_hash = Set(password_hash);
    account.email = Set(recipient.email.clone());
    account.update(&app.state.db).await.unwrap();
    let list = app.get_with_session("/v1/invitations").await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(
        list.json::<Value>().await.unwrap()["invitations"][0]["id"],
        id.to_string()
    );
    assert_eq!(
        app.post_json_with_session(&format!("/v1/invitations/{id}/accept"), json!(null))
            .await
            .status(),
        StatusCode::CREATED,
    );
    app.reset_session_client();
    app.enable_2fa(&recipient).await;
    app.login_half_authed(&recipient).await;
    assert_recipient_routes_rejected(&app, id, None, StatusCode::FORBIDDEN, "forbidden").await;
}

#[tokio::test]
async fn recipient_lists_accepts_and_declines_invitations() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let recipient = register_as(&app, &unique_email()).await;
    let first = app.insert_tenant_project(owner.id).await;
    let second = app.insert_tenant_project(owner.id).await;
    tenants::ActiveModel {
        id: Set(first.tenant_id),
        icon_url: Set(Some("https://example.com/tenant-icon.png".into())),
        icon_emoji: Set(Some("🧊".into())),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .unwrap();
    login(&mut app, &owner).await;
    let accepted = invite_ok(
        &app,
        first.tenant_id,
        &recipient.email.to_uppercase(),
        "Admin",
    )
    .await;
    let declined = invite_ok(&app, second.tenant_id, &recipient.email, "Member").await;
    let token = send_and_take_token(&app, accepted, &recipient.email).await;
    let accept_path = format!("/v1/invitations/{accepted}/accept");
    let decline_path = format!("/v1/invitations/{declined}");

    let list = app.get_with_session("/v1/invitations").await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(
        list.json::<Value>().await.unwrap(),
        json!({"invitations": [], "total": 0, "next_cursor": null})
    );
    assert_eq!(
        app.post_json_with_session(&accept_path, json!(null))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.delete_with_session(&decline_path).await.status(),
        StatusCode::NOT_FOUND
    );

    login(&mut app, &recipient).await;
    let list = app.get_with_session("/v1/invitations").await;
    assert_eq!(list.status(), StatusCode::OK);
    let page: Value = list.json().await.unwrap();
    assert_eq!(page["total"], 2);
    assert_eq!(page["next_cursor"], Value::Null);
    let list = page["invitations"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["id"], declined.to_string());
    assert_eq!(list[1]["id"], accepted.to_string());
    assert_eq!(list[1]["tenant_id"], first.tenant_id.to_string());
    assert_eq!(list[1]["role"], "Admin");
    assert!(list[1]["tenant_name"].is_string());
    assert!(list[1]["tenant_display_id"].is_string());
    assert!(list[1].get("tenant_icon_url").is_none());
    assert_eq!(list[1]["tenant_icon_emoji"], "🧊");
    let inviter = users::Entity::find_by_id(owner.id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(list[1]["invited_by"], inviter.username);
    assert!(list[1].get("token").is_none());
    assert!(list[1].get("generation").is_none());

    let joined = app.post_json_with_session(&accept_path, json!(null)).await;
    assert_eq!(joined.status(), StatusCode::CREATED);
    assert_eq!(joined.json::<Value>().await.unwrap()["role"], "Admin");
    assert_eq!(accept(&app, &token).await.status(), StatusCode::NOT_FOUND);
    let generation = current_generation(&app, declined).await;
    assert_eq!(
        app.delete_with_session(&decline_path).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.delete_with_session(&decline_path).await.status(),
        StatusCode::NOT_FOUND
    );
    let mails_before = app.sent_mails().len();
    run_job(&app, declined, generation).await;
    assert_eq!(app.sent_mails().len(), mails_before);
    let list = app.get_with_session("/v1/invitations").await;
    assert_eq!(
        list.json::<Value>().await.unwrap(),
        json!({"invitations": [], "total": 0, "next_cursor": null})
    );
    login(&mut app, &owner).await;
    let list = app
        .get_with_session(&invitations_path(second.tenant_id))
        .await;
    assert_eq!(
        list.json::<Value>().await.unwrap(),
        json!({"invitations": [], "total": 0, "next_cursor": null})
    );

    let too_soon = invite(&app, second.tenant_id, &recipient.email, "Member").await;
    assert_eq!(too_soon.status(), StatusCode::TOO_MANY_REQUESTS);
    clear_send_slot(&app, second.tenant_id, &recipient.email).await;
    let reissued = invite_ok(&app, second.tenant_id, &recipient.email, "Member").await;
    assert_ne!(reissued, declined);
    login(&mut app, &recipient).await;
    let list = app.get_with_session("/v1/invitations").await;
    assert_eq!(list.status(), StatusCode::OK);
    let page: Value = list.json().await.unwrap();
    assert_eq!(page["total"], 1);
    assert_eq!(page["next_cursor"], Value::Null);
    assert_eq!(page["invitations"].as_array().unwrap().len(), 1);
    assert_eq!(page["invitations"][0]["id"], reissued.to_string());
}

#[tokio::test]
async fn recipient_paginates_received_invitations_with_cursor() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let recipient = register_as(&app, &unique_email()).await;
    login(&mut app, &owner).await;

    let mut ids = Vec::with_capacity(22);
    for _ in 0..22 {
        let tenant_id = insert_tenant(&app.state.db, owner.id).await;
        ids.push(invite_ok(&app, tenant_id, &recipient.email, "Member").await);
    }
    let tied_at = tenant_invitations::Entity::find_by_id(ids[1])
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .created_at;
    tenant_invitations::ActiveModel {
        id: Set(ids[2]),
        created_at: Set(tied_at),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .unwrap();
    ids[1..=2].sort_unstable();
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let expired_id = invite_ok(&app, tenant_id, &recipient.email, "Member").await;
    tenant_invitations::ActiveModel {
        id: Set(expired_id),
        expires_at: Set((Utc::now() - Duration::seconds(1)).into()),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .unwrap();
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    invite_ok(&app, tenant_id, &recipient.email, "Member").await;
    let add_member = app
        .post_json_with_session(
            &format!("/v1/tenants/{tenant_id}/members"),
            json!({ "user_id": recipient.id, "role": "Member" }),
        )
        .await;
    assert_eq!(add_member.status(), StatusCode::CREATED);

    let former_admin = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let demoted = invite_ok(&app, tenant_id, &recipient.email, "Member").await;
    let add_member = app
        .post_json_with_session(
            &format!("/v1/tenants/{tenant_id}/members"),
            json!({ "user_id": former_admin.id, "role": "Member" }),
        )
        .await;
    assert_eq!(add_member.status(), StatusCode::CREATED);
    tenant_invitations::ActiveModel {
        id: Set(demoted),
        invited_by: Set(former_admin.id),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .unwrap();

    login(&mut app, &recipient).await;
    for query in ["cursor=broken", "cursor=", "limit=invalid"] {
        let response = app
            .get_with_session(&format!("/v1/invitations?{query}"))
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(response.json::<Value>().await.unwrap()["message"].is_string());
    }
    let list = app.get_with_session("/v1/invitations").await;
    assert_eq!(list.status(), StatusCode::OK);
    let page: Value = list.json().await.unwrap();
    assert_eq!(page["total"], 22);
    let cursor = page["next_cursor"].as_str().expect("next cursor");
    let next_page = app
        .get_with_session(&format!("/v1/invitations?cursor={cursor}"))
        .await;
    assert_eq!(next_page.status(), StatusCode::OK);
    let next_page: Value = next_page.json().await.unwrap();
    assert_eq!(next_page["total"], 22);
    assert_eq!(next_page["invitations"].as_array().unwrap().len(), 2);
    assert_eq!(next_page["invitations"][0]["id"], ids[1].to_string());
    assert_eq!(next_page["invitations"][1]["id"], ids[0].to_string());
    assert_eq!(next_page["next_cursor"], Value::Null);
    let list = page["invitations"].as_array().unwrap();
    assert_eq!(list.len(), 20);
    for (invitation, id) in list.iter().zip(ids[2..].iter().rev()) {
        assert_eq!(invitation["id"], id.to_string());
    }

    let boundary = list.last().unwrap()["id"].as_str().unwrap();
    let before_tie = app.get_with_session("/v1/invitations?limit=19").await;
    assert_eq!(before_tie.status(), StatusCode::OK);
    let before_tie: Value = before_tie.json().await.unwrap();
    let before_tie = before_tie["next_cursor"].as_str().unwrap();
    let first_tied = app
        .get_with_session(&format!("/v1/invitations?limit=1&cursor={before_tie}"))
        .await;
    assert_eq!(first_tied.status(), StatusCode::OK);
    let first_tied: Value = first_tied.json().await.unwrap();
    assert_eq!(first_tied["invitations"][0]["id"], ids[2].to_string());
    assert_eq!(first_tied["next_cursor"], cursor);
    let single = app
        .get_with_session(&format!("/v1/invitations?limit=0&cursor={cursor}"))
        .await;
    assert_eq!(single.status(), StatusCode::OK);
    let single: Value = single.json().await.unwrap();
    assert_eq!(single["invitations"].as_array().unwrap().len(), 1);
    assert_eq!(single["invitations"][0]["id"], ids[1].to_string());
    let next = single["next_cursor"].as_str().unwrap();
    let single = app
        .get_with_session(&format!("/v1/invitations?limit=1&cursor={next}"))
        .await;
    assert_eq!(single.status(), StatusCode::OK);
    let single: Value = single.json().await.unwrap();
    assert_eq!(single["invitations"].as_array().unwrap().len(), 1);
    assert_eq!(single["invitations"][0]["id"], ids[0].to_string());
    assert_eq!(single["next_cursor"], Value::Null);

    assert_eq!(
        app.post_json_with_session(&format!("/v1/invitations/{}/accept", ids[0]), json!(null))
            .await
            .status(),
        StatusCode::CREATED,
    );
    let list = app.get_with_session("/v1/invitations?limit=100").await;
    assert_eq!(list.status(), StatusCode::OK);
    let page: Value = list.json().await.unwrap();
    assert_eq!(page["total"], 21);
    let listed: Vec<_> = page["invitations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|invitation| invitation["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed,
        ids[1..]
            .iter()
            .rev()
            .map(Uuid::to_string)
            .collect::<Vec<_>>()
    );

    assert_eq!(
        app.delete_with_session(&format!("/v1/invitations/{boundary}"))
            .await
            .status(),
        StatusCode::NO_CONTENT,
    );
    let list = app
        .get_with_session(&format!("/v1/invitations?cursor={cursor}"))
        .await;
    assert_eq!(list.status(), StatusCode::OK);
    let page: Value = list.json().await.unwrap();
    assert_eq!(page["total"], 20);
    assert_eq!(page["invitations"].as_array().unwrap().len(), 1);
    assert_eq!(page["invitations"][0]["id"], ids[1].to_string());
    assert_eq!(page["next_cursor"], Value::Null);
}

#[tokio::test]
async fn recipient_invitation_page_size_is_capped_at_one_hundred() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let recipient = register_as(&app, &unique_email()).await;
    let now = Utc::now();
    let mut invitations = Vec::with_capacity(101);
    for _ in 0..101 {
        let tenant_id = insert_tenant(&app.state.db, owner.id).await;
        invitations.push(tenant_invitations::ActiveModel {
            id: Set(Uuid::new_v4()),
            tenant_id: Set(tenant_id),
            email: Set(recipient.email.clone()),
            role: Set(entity::tenant_members::TenantRole::Member),
            invited_by: Set(owner.id),
            generation: Set(1),
            expires_at: Set((now + Duration::days(1)).into()),
            created_at: Set(now.into()),
        });
    }
    tenant_invitations::Entity::insert_many(invitations)
        .exec(&app.state.db)
        .await
        .unwrap();
    login(&mut app, &recipient).await;
    let list = app.get_with_session("/v1/invitations?limit=500").await;
    assert_eq!(list.status(), StatusCode::OK);
    let page: Value = list.json().await.unwrap();
    assert_eq!(page["total"], 101);
    assert_eq!(page["invitations"].as_array().unwrap().len(), 100);
    assert!(page["next_cursor"].is_string());
}

#[tokio::test]
async fn unregistered_invitee_registers_then_joins_with_invited_role() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();

    login(&mut app, &owner).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Admin").await;
    let token = send_and_take_token(&app, invitation_id, &email).await;

    // 未登録でも、承諾画面の中身はトークンだけで見られる
    app.reset_session_client();
    let preview = app
        .post_json("/v1/invitations/preview", json!({ "token": token }))
        .await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview: Value = preview.json().await.expect("preview json");
    assert_eq!(preview["email"], email.as_str());
    assert_eq!(preview["role"], "Admin");
    assert_eq!(preview["tenant_id"], tp.tenant_id.to_string());

    // 承諾はログインが要る
    assert_eq!(
        accept(&app, &token).await.status(),
        StatusCode::UNAUTHORIZED
    );

    // 招待されたアドレスで登録してから承諾すると、招待のロールで入る
    let invitee = register_as(&app, &email).await;
    login(&mut app, &invitee).await;
    let accepted = accept(&app, &token).await;
    assert_eq!(accepted.status(), StatusCode::CREATED);
    let member: Value = accepted.json().await.expect("member json");
    assert_eq!(member["user_id"], invitee.id.to_string());
    assert_eq!(member["role"], "Admin");
    assert_eq!(
        app.get_with_session(&format!("/v1/tenants/{}", tp.tenant_id))
            .await
            .status(),
        StatusCode::OK,
        "承諾した人はテナントに入れる"
    );

    // 使用済みのトークンはもう使えない。招待も一覧から消える
    assert_eq!(accept(&app, &token).await.status(), StatusCode::NOT_FOUND);
    login(&mut app, &owner).await;
    let listed: Value = app
        .get_with_session(&invitations_path(tp.tenant_id))
        .await
        .json()
        .await
        .expect("list json");
    assert_eq!(
        listed,
        json!({"invitations": [], "total": 0, "next_cursor": null})
    );
}

#[tokio::test]
async fn accept_is_limited_to_the_invited_address() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let other = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();

    login(&mut app, &owner).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    let token = send_and_take_token(&app, invitation_id, &email).await;

    // リンクを受け取った別人は入れない
    login(&mut app, &other).await;
    let res = accept(&app, &token).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        res.json::<Value>().await.expect("error json")["message"],
        "invitation-email-mismatch"
    );

    // 対照: 宛先の本人なら入れる（拒否で招待が消えていない）
    let invitee = register_as(&app, &email).await;
    login(&mut app, &invitee).await;
    assert_eq!(accept(&app, &token).await.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn expired_revoked_and_reissued_tokens_are_rejected() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();
    let invitee = register_as(&app, &email).await;

    login(&mut app, &owner).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    let old_token = send_and_take_token(&app, invitation_id, &email).await;

    // 期限切れは 410
    let row = tenant_invitations::Entity::find_by_id(invitation_id)
        .one(&app.state.db)
        .await
        .expect("find invitation")
        .expect("invitation exists");
    let mut active: tenant_invitations::ActiveModel = row.into();
    active.expires_at = Set((Utc::now() - Duration::minutes(1)).into());
    active
        .update(&app.state.db)
        .await
        .expect("expire invitation");
    login(&mut app, &invitee).await;
    assert_eq!(accept(&app, &old_token).await.status(), StatusCode::GONE);
    assert_eq!(
        app.get_with_session("/v1/invitations")
            .await
            .json::<Value>()
            .await
            .unwrap()["invitations"],
        json!([])
    );
    assert_eq!(
        app.post_json_with_session(
            &format!("/v1/invitations/{invitation_id}/accept"),
            json!(null)
        )
        .await
        .status(),
        StatusCode::GONE,
    );

    // 期限切れのまま送信ジョブが回ってもメールは出ない
    let mails_before = app.sent_mails().len();
    let old_generation = current_generation(&app, invitation_id).await;
    run_job(&app, invitation_id, old_generation).await;
    assert_eq!(app.sent_mails().len(), mails_before);

    // 再送で期限が延び、前のリンクは使えなくなる
    login(&mut app, &owner).await;
    clear_send_slot(&app, tp.tenant_id, &email).await;
    let resent = app
        .post_json_with_session(
            &format!("{}/{invitation_id}/resend", invitations_path(tp.tenant_id)),
            json!({}),
        )
        .await;
    assert_eq!(resent.status(), StatusCode::OK);
    // 再送の前に積まれた古い世代のジョブは、後から回ってきても送らない
    // （新しい世代のジョブが送る。到着順が逆転して新しいリンクを古いメールが追い越さない）
    run_job(&app, invitation_id, old_generation).await;
    assert_eq!(app.sent_mails().len(), mails_before);
    let new_token = send_and_take_token(&app, invitation_id, &email).await;
    assert_ne!(new_token, old_token);
    login(&mut app, &invitee).await;
    assert_eq!(
        accept(&app, &old_token).await.status(),
        StatusCode::NOT_FOUND
    );

    // 取り消した招待のリンクは使えない
    login(&mut app, &owner).await;
    let deleted = app
        .delete_with_session(&format!(
            "{}/{invitation_id}",
            invitations_path(tp.tenant_id)
        ))
        .await;
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    login(&mut app, &invitee).await;
    assert_eq!(
        accept(&app, &new_token).await.status(),
        StatusCode::NOT_FOUND
    );
}

/// SMTP がメールを受けた後に応答だけ失敗すると、apalis は同じジョブをやり直す。
/// やり直しで送るリンクは同じなので、先に届いたメールのリンクも使える。
#[tokio::test]
async fn retrying_the_job_sends_the_same_link() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();

    login(&mut app, &owner).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    let delivered = send_and_take_token(&app, invitation_id, &email).await;
    let retried = send_and_take_token(&app, invitation_id, &email).await;
    assert_eq!(delivered, retried, "同じ世代の再試行は同じリンクを送る");

    let invitee = register_as(&app, &email).await;
    login(&mut app, &invitee).await;
    assert_eq!(
        accept(&app, &delivered).await.status(),
        StatusCode::CREATED,
        "先に届いたメールのリンクで承諾できる"
    );
}

#[tokio::test]
async fn create_validates_and_reissues_duplicate_invitations() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();

    login(&mut app, &owner).await;
    assert_eq!(
        invite(&app, tp.tenant_id, "not-an-email", "Member")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );

    // 既にメンバーの人（オーナーを含む）は招待しない
    let added = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", tp.tenant_id),
            json!({ "user_id": member.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    for existing in [&member.email, &owner.email] {
        let res = invite(&app, tp.tenant_id, &existing.to_uppercase(), "Member").await;
        assert_eq!(res.status(), StatusCode::CONFLICT, "{existing}");
        assert_eq!(
            res.json::<Value>().await.expect("error json")["message"],
            "already-member"
        );
    }

    // 二重招待: 続けて送ると 429、間隔を空ければ同じ招待をロールごと作り直す
    let first = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    assert_eq!(
        invite(&app, tp.tenant_id, &email, "Admin").await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    clear_send_slot(&app, tp.tenant_id, &email).await;
    let second = invite(&app, tp.tenant_id, &email, "Admin").await;
    assert_eq!(second.status(), StatusCode::CREATED);
    let second: Value = second.json().await.expect("invitation json");
    assert_eq!(
        second["id"],
        first.to_string(),
        "同じ宛先の招待は 1 件にまとまる"
    );
    assert_eq!(second["role"], "Admin");

    let listed: Value = app
        .get_with_session(&invitations_path(tp.tenant_id))
        .await
        .json()
        .await
        .expect("list json");
    assert_eq!(listed["invitations"].as_array().expect("array").len(), 1);
}

#[tokio::test]
async fn invitations_are_admin_only_and_scoped_to_the_tenant() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let other_tp = app.insert_tenant_project(owner.id).await;

    login(&mut app, &owner).await;
    for (user, role) in [(&admin, "Admin"), (&member, "Member")] {
        let res = app
            .post_json_with_session(
                &format!("/v1/tenants/{}/members", tp.tenant_id),
                json!({ "user_id": user.id, "role": role }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
    }

    // 0 件
    let empty: Value = app
        .get_with_session(&invitations_path(tp.tenant_id))
        .await
        .json()
        .await
        .expect("list json");
    assert_eq!(
        empty,
        json!({"invitations": [], "total": 0, "next_cursor": null})
    );

    let other_invitation = invite_ok(&app, other_tp.tenant_id, &unique_email(), "Member").await;

    // テナント Admin は発行できる（オーナーだけに絞っていない）
    login(&mut app, &admin).await;
    let a = invite_ok(&app, tp.tenant_id, &unique_email(), "Member").await;
    let b = invite_ok(&app, tp.tenant_id, &unique_email(), "Viewer").await;
    let listed: Value = app
        .get_with_session(&invitations_path(tp.tenant_id))
        .await
        .json()
        .await
        .expect("list json");
    let ids: Vec<&str> = listed["invitations"]
        .as_array()
        .expect("array")
        .iter()
        .map(|i| i["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids.len(), 2, "他テナントの招待は混ざらない");
    assert!(ids.contains(&a.to_string().as_str()));
    assert!(ids.contains(&b.to_string().as_str()));

    // 他テナントの招待は、id を知っていても取り消し・再送できない
    for res in [
        app.delete_with_session(&format!(
            "{}/{other_invitation}",
            invitations_path(tp.tenant_id)
        ))
        .await,
        app.post_json_with_session(
            &format!(
                "{}/{other_invitation}/resend",
                invitations_path(tp.tenant_id)
            ),
            json!({}),
        )
        .await,
        app.delete_with_session(&format!(
            "{}/{}",
            invitations_path(tp.tenant_id),
            Uuid::new_v4()
        ))
        .await,
    ] {
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    // Member は一覧も発行もできない
    login(&mut app, &member).await;
    assert_eq!(
        app.get_with_session(&invitations_path(tp.tenant_id))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        invite(&app, tp.tenant_id, &unique_email(), "Member")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.delete_with_session(&format!("{}/{a}", invitations_path(tp.tenant_id)))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

/// 送信の枠は取った本人の印でしか返せない。期限切れの後に別のリクエストが取り直した枠を、
/// 遅れて失敗した前のリクエストが消すと、さらに別の送信を間隔内に通してしまう。
#[tokio::test]
async fn releasing_a_send_slot_does_not_free_someone_elses_slot() {
    let app = TestApp::new().await;
    let redis = &app.state.redis_client;
    let tenant_id = Uuid::new_v4();
    let email = unique_email();

    let first = try_acquire_send_slot(redis, tenant_id, &email)
        .await
        .expect("acquire")
        .expect("first slot");
    // 枠が期限切れになり、次のリクエストが取り直した状態を作る
    clear_send_slot(&app, tenant_id, &email).await;
    let second = try_acquire_send_slot(redis, tenant_id, &email)
        .await
        .expect("acquire")
        .expect("second slot");

    // 前のリクエストが遅れて失敗し、自分の枠を返そうとしても次の枠は残る
    release_send_slot(redis, tenant_id, &email, &first)
        .await
        .expect("release stale slot");
    assert!(
        try_acquire_send_slot(redis, tenant_id, &email)
            .await
            .expect("acquire")
            .is_none(),
        "次のリクエストの枠が残っている間は取れない"
    );

    // 対照: 持ち主の印なら返せる
    release_send_slot(redis, tenant_id, &email, &second)
        .await
        .expect("release own slot");
    assert!(
        try_acquire_send_slot(redis, tenant_id, &email)
            .await
            .expect("acquire")
            .is_some()
    );
}

/// テナントは誰でも作れるので、宛先を変えながら送り続けられないよう、テナントごと・招待者ごとに
/// 窓付きの上限を置く。どちらかに届けば、別の宛先でも 429。
#[tokio::test]
async fn send_quota_is_counted_per_tenant_and_per_inviter() {
    let mut app = TestApp::new().await;
    let redis = app.state.redis_client.clone();
    const { assert!(HOURLY_SEND_LIMIT < DAILY_SEND_LIMIT) };

    let (tenant, inviter) = (Uuid::new_v4(), Uuid::new_v4());
    for _ in 0..HOURLY_SEND_LIMIT {
        assert!(
            try_consume_send_quota(&redis, tenant, inviter)
                .await
                .expect("quota")
        );
    }
    assert!(
        !try_consume_send_quota(&redis, tenant, inviter)
            .await
            .expect("quota"),
        "1 時間の上限を越えたら止める"
    );
    assert!(
        !try_consume_send_quota(&redis, Uuid::new_v4(), inviter)
            .await
            .expect("quota"),
        "招待者の上限はテナントを変えても効く"
    );
    assert!(
        !try_consume_send_quota(&redis, tenant, Uuid::new_v4())
            .await
            .expect("quota"),
        "テナントの上限は招待者を変えても効く"
    );
    assert!(
        try_consume_send_quota(&redis, Uuid::new_v4(), Uuid::new_v4())
            .await
            .expect("quota"),
        "対照: 別のテナント・別の招待者なら通る"
    );

    // API でも、テナントの上限に届いていれば別の宛先への招待が 429 になる
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    for _ in 0..HOURLY_SEND_LIMIT {
        assert!(
            try_consume_send_quota(&redis, tp.tenant_id, Uuid::new_v4())
                .await
                .expect("quota")
        );
    }
    login(&mut app, &owner).await;
    let email = unique_email();
    assert_eq!(
        invite(&app, tp.tenant_id, &email, "Member").await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    let listed: Value = app
        .get_with_session(&invitations_path(tp.tenant_id))
        .await
        .json()
        .await
        .expect("list json");
    assert_eq!(
        listed,
        json!({"invitations": [], "total": 0, "next_cursor": null}),
        "上限で断った招待は作らない"
    );
    // 上限で断ったときは宛先ごとの枠を返している（取れれば、まだ誰も持っていない）
    assert!(
        try_acquire_send_slot(&redis, tp.tenant_id, &email)
            .await
            .expect("acquire")
            .is_some()
    );
}

/// 件名は固定にする。テナント名は誰でも好きに付けられるので、件名に出すとサービスの送信元から
/// 偽の文面を送れてしまう。
#[tokio::test]
async fn invitation_mail_subject_does_not_carry_the_tenant_name() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();

    login(&mut app, &owner).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    send_and_take_token(&app, invitation_id, &email).await;
    let tenant = entity::tenants::Entity::find_by_id(tp.tenant_id)
        .one(&app.state.db)
        .await
        .expect("find tenant")
        .expect("tenant exists");
    let mail = app
        .sent_mails()
        .into_iter()
        .rev()
        .find(|m| m.to == email)
        .expect("invitation mail");
    assert_eq!(mail.subject, "テナントへの招待が届きました");
    assert!(!mail.subject.contains(&tenant.name));
    assert!(mail.text.contains(&tenant.name), "本文にはテナント名を出す");
}

async fn set_tenant_role(app: &TestApp, tenant_id: Uuid, user_id: Uuid, role: &str) {
    let res = app
        .put_json_with_session(
            &format!("/v1/tenants/{tenant_id}/members/{user_id}"),
            json!({ "role": role }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

/// 招待者が Admin を外されたら、その人が出した保留中の招待では入れない。
#[tokio::test]
async fn invitations_from_a_demoted_admin_can_no_longer_be_accepted() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let members_path = format!("/v1/tenants/{}/members", tp.tenant_id);
    let email = unique_email();

    login(&mut app, &owner).await;
    let added = app
        .post_json_with_session(
            &members_path,
            json!({ "user_id": admin.id, "role": "Admin" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);

    // Admin が（外される前に）自分の別アドレスを Member として招待しておく
    login(&mut app, &admin).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    let token = send_and_take_token(&app, invitation_id, &email).await;

    login(&mut app, &owner).await;
    set_tenant_role(&app, tp.tenant_id, admin.id, "Member").await;

    let invitee = register_as(&app, &email).await;
    app.reset_session_client();
    assert_eq!(
        app.post_json("/v1/invitations/preview", json!({ "token": token }))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    login(&mut app, &invitee).await;
    assert_eq!(
        app.get_with_session("/v1/invitations")
            .await
            .json::<Value>()
            .await
            .unwrap()["invitations"],
        json!([])
    );
    assert_eq!(
        app.post_json_with_session(
            &format!("/v1/invitations/{invitation_id}/accept"),
            json!(null)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        accept(&app, &token).await.status(),
        StatusCode::NOT_FOUND,
        "降格された招待者の招待では入れない"
    );

    // 対照: Admin に戻せば同じ招待で入れる（404 の出所は招待者の確かめだけ）
    login(&mut app, &owner).await;
    set_tenant_role(&app, tp.tenant_id, admin.id, "Admin").await;
    login(&mut app, &invitee).await;
    assert_eq!(accept(&app, &token).await.status(), StatusCode::CREATED);
}

/// 外された招待者の招待は、送信ジョブが回ってもメールを出さない（使えないリンクを外へ出さない）。
/// 残った Admin（ここではオーナー）が再送すると招待者が替わり、届いたリンクで入れる。
#[tokio::test]
async fn resending_a_demoted_admins_invitation_makes_it_usable_again() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();

    login(&mut app, &owner).await;
    let added = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", tp.tenant_id),
            json!({ "user_id": admin.id, "role": "Admin" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);

    login(&mut app, &admin).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;

    login(&mut app, &owner).await;
    set_tenant_role(&app, tp.tenant_id, admin.id, "Member").await;

    let mails_before = app.sent_mails().len();
    run_job(
        &app,
        invitation_id,
        current_generation(&app, invitation_id).await,
    )
    .await;
    assert_eq!(
        app.sent_mails().len(),
        mails_before,
        "外された招待者の招待にはメールを送らない"
    );

    clear_send_slot(&app, tp.tenant_id, &email).await;
    let resent = app
        .post_json_with_session(
            &format!("{}/{invitation_id}/resend", invitations_path(tp.tenant_id)),
            json!({}),
        )
        .await;
    assert_eq!(resent.status(), StatusCode::OK);
    let token = send_and_take_token(&app, invitation_id, &email).await;

    let invitee = register_as(&app, &email).await;
    login(&mut app, &invitee).await;
    assert_eq!(
        app.get_with_session("/v1/invitations")
            .await
            .json::<Value>()
            .await
            .unwrap()["invitations"][0]["id"],
        invitation_id.to_string(),
    );
    assert_eq!(
        accept(&app, &token).await.status(),
        StatusCode::CREATED,
        "再送した人が招待者になるので、届いたリンクで入れる"
    );
}

/// 招待の後にメンバー追加 API で入った人の招待は残るが、承諾は already-member になる。
/// 積まれていた送信ジョブはメールを出さず、再送も 409 で断る（使えないリンクを送らない）。
#[tokio::test]
async fn invitations_to_someone_who_already_joined_are_neither_sent_nor_resent() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();
    let other_email = unique_email();

    login(&mut app, &owner).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    let other_id = invite_ok(&app, tp.tenant_id, &other_email, "Member").await;
    let invitee = register_as(&app, &email).await;
    let added = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", tp.tenant_id),
            json!({ "user_id": invitee.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);

    login(&mut app, &invitee).await;
    assert_eq!(
        app.get_with_session("/v1/invitations")
            .await
            .json::<Value>()
            .await
            .unwrap()["invitations"],
        json!([])
    );
    let joined = app
        .post_json_with_session(
            &format!("/v1/invitations/{invitation_id}/accept"),
            json!(null),
        )
        .await;
    assert_eq!(joined.status(), StatusCode::CONFLICT);
    assert_eq!(
        joined.json::<Value>().await.unwrap()["message"],
        "already-member"
    );
    login(&mut app, &owner).await;
    let mails_before = app.sent_mails().len();
    run_job(
        &app,
        invitation_id,
        current_generation(&app, invitation_id).await,
    )
    .await;
    assert_eq!(
        app.sent_mails().len(),
        mails_before,
        "既にメンバーの宛先にはメールを送らない"
    );

    clear_send_slot(&app, tp.tenant_id, &email).await;
    let resent = app
        .post_json_with_session(
            &format!("{}/{invitation_id}/resend", invitations_path(tp.tenant_id)),
            json!({}),
        )
        .await;
    assert_eq!(resent.status(), StatusCode::CONFLICT);
    let body = resent.text().await.expect("body");
    assert!(body.contains("already-member"), "{body}");

    // 対照: まだメンバーでない宛先の招待は再送できる
    clear_send_slot(&app, tp.tenant_id, &other_email).await;
    let resent = app
        .post_json_with_session(
            &format!("{}/{other_id}/resend", invitations_path(tp.tenant_id)),
            json!({}),
        )
        .await;
    assert_eq!(resent.status(), StatusCode::OK);
}

/// 承諾での招待者の確かめは権限の行を押さえる。確かめた直後の降格は承諾の確定まで待たされ、
/// 「招待者を Admin と読んだ後に外され、それでもその招待で入れる」すり抜けが起きない。
#[tokio::test]
async fn accepting_holds_the_inviters_role_until_it_commits() {
    use sea_orm::{ConnectionTrait, TransactionTrait};

    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let email = unique_email();

    login(&mut app, &owner).await;
    let added = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", tp.tenant_id),
            json!({ "user_id": admin.id, "role": "Admin" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    login(&mut app, &admin).await;
    let invitation_id = invite_ok(&app, tp.tenant_id, &email, "Member").await;
    let invitation = tenant_invitations::Entity::find_by_id(invitation_id)
        .one(&app.state.db)
        .await
        .expect("find invitation")
        .expect("invitation exists");

    // 承諾の側: 招待者を確かめ、まだ確定していない
    let accepting = app.state.db.begin().await.expect("begin accept");
    assert!(
        service::tenant_invitations::lock_and_check_inviter(&accepting, &invitation)
            .await
            .expect("check inviter")
    );

    // 並んだ降格は、承諾が確定するまで書けない
    let demoting = app.state.db.begin().await.expect("begin demote");
    demoting
        .execute_unprepared("SET LOCAL lock_timeout = '300ms'")
        .await
        .expect("set lock timeout");
    let blocked = entity::tenant_members::Entity::update_many()
        .col_expr(
            entity::tenant_members::Column::Role,
            sea_orm::sea_query::Expr::value("Member"),
        )
        .filter(entity::tenant_members::Column::TenantId.eq(tp.tenant_id))
        .filter(entity::tenant_members::Column::UserId.eq(admin.id))
        .exec(&demoting)
        .await;
    assert!(blocked.is_err(), "承諾が押さえている間は降格できない");
    demoting.rollback().await.expect("rollback demote");

    // 承諾が確定すれば降格できる（押さえは確定までに限る）
    accepting.commit().await.expect("commit accept");
    set_tenant_role(&app, tp.tenant_id, admin.id, "Member").await;
}

#[tokio::test]
async fn recipient_accept_does_not_consume_a_reissued_generation() {
    use entity::{tenant_members::TenantRole, tenants};
    use sea_orm::{ConnectionTrait, QuerySelect, Statement, TransactionTrait};
    use std::time::Duration;

    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let recipient = app.insert_user(false, false).await;
    let tenant = app.insert_tenant_project(owner.id).await;
    login(&mut app, &owner).await;
    let id = invite_ok(&app, tenant.tenant_id, &recipient.email, "Admin").await;
    login(&mut app, &recipient).await;
    let path = format!("/v1/invitations/{id}/accept");

    // 承諾が招待を読んだ後、トランザクション内で招待者を確かめるところで待たせる。
    let reissuing = app.state.db.begin().await.unwrap();
    tenants::Entity::find_by_id(tenant.tenant_id)
        .lock_exclusive()
        .one(&reissuing)
        .await
        .unwrap()
        .unwrap();
    let blocker: i32 = reissuing
        .query_one_raw(Statement::from_string(
            reissuing.get_database_backend(),
            "SELECT pg_backend_pid()",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index(0)
        .unwrap();
    let request = app.session_client().post(format!("{}{path}", app.base_url));
    let accepting = tokio::spawn(async move { request.send().await.unwrap() });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if common::db::query_one_bool(
                &app.state.db,
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                    WHERE datname = current_database() AND ? = ANY(pg_blocking_pids(pid)))",
                vec![blocker.into()],
            )
            .await
            .unwrap()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("acceptance waits for the tenant row lock");

    let row = tenant_invitations::Entity::find_by_id(id)
        .one(&reissuing)
        .await
        .unwrap()
        .unwrap();
    let generation = row.generation;
    let mut reissued: tenant_invitations::ActiveModel = row.into();
    reissued.generation = Set(generation + 1);
    reissued.role = Set(TenantRole::Member);
    reissued.update(&reissuing).await.unwrap();
    reissuing.commit().await.unwrap();

    assert_eq!(accepting.await.unwrap().status(), StatusCode::NOT_FOUND);
    let joined = app.post_json_with_session(&path, json!(null)).await;
    assert_eq!(joined.status(), StatusCode::CREATED);
    assert_eq!(joined.json::<Value>().await.unwrap()["role"], "Member");
}

/// 期限と作成日時を指定して招待の行を直に入れる。
async fn insert_invitation(
    app: &TestApp,
    tenant_id: Uuid,
    invited_by: Uuid,
    email: &str,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
) -> Uuid {
    let id = Uuid::new_v4();
    tenant_invitations::ActiveModel {
        id: Set(id),
        tenant_id: Set(tenant_id),
        email: Set(email.to_string()),
        role: Set(TenantRole::Member),
        generation: Set(0),
        invited_by: Set(invited_by),
        expires_at: Set(expires_at.into()),
        created_at: Set(created_at.into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert invitation");
    id
}

async fn set_expires_at(app: &TestApp, id: Uuid, expires_at: DateTime<Utc>) {
    tenant_invitations::ActiveModel {
        id: Set(id),
        expires_at: Set(expires_at.into()),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("update expires_at");
}

async fn invitation_exists(app: &TestApp, id: Uuid) -> bool {
    tenant_invitations::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .expect("find invitation")
        .is_some()
}

async fn add_member(app: &TestApp, tenant_id: Uuid, user_id: Uuid) {
    let res = app
        .post_json_with_session(
            &format!("/v1/tenants/{tenant_id}/members"),
            json!({ "user_id": user_id, "role": "Member" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
}

async fn resend_ok(app: &TestApp, tenant_id: Uuid, id: Uuid) {
    let res = app
        .post_json_with_session(
            &format!("{}/{id}/resend", invitations_path(tenant_id)),
            json!({}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

/// 期限切れから 30 日を過ぎた招待だけを消す。猶予の内側と期限内の招待は残る。
#[tokio::test]
async fn retention_purges_long_expired_invitations() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let now = Utc::now();
    let grace = i64::from(EXPIRED_GRACE_DAYS);
    let stale_email = unique_email();
    let expired = |days| now - Duration::days(days);
    let stale = insert_invitation(
        &app,
        tenant_id,
        owner.id,
        &stale_email,
        expired(grace + 1),
        now,
    )
    .await;
    let in_grace = insert_invitation(
        &app,
        tenant_id,
        owner.id,
        &unique_email(),
        expired(grace - 1),
        now,
    )
    .await;
    let live = insert_invitation(
        &app,
        tenant_id,
        owner.id,
        &unique_email(),
        now + Duration::days(1),
        now,
    )
    .await;

    assert_eq!(purge_once(&app.state.db).await.expect("purge"), 1);
    assert!(!invitation_exists(&app, stale).await);
    assert!(invitation_exists(&app, in_grace).await);
    assert!(invitation_exists(&app, live).await);
    assert_eq!(purge_once(&app.state.db).await.expect("purge again"), 0);

    // 消えた招待の古いリンクは 404。まだ残る期限切れの招待は 410 のまま
    for (id, status) in [
        (stale, StatusCode::NOT_FOUND),
        (in_grace, StatusCode::GONE),
        (live, StatusCode::OK),
    ] {
        let token =
            invitation_token(id, 0, &app.state.settings.personal_token_secret).expect("token");
        let res = app
            .post_json_with_session("/v1/invitations/preview", json!({ "token": token }))
            .await;
        assert_eq!(res.status(), status);
    }

    // 消えたアドレスへは改めて招待できる
    login(&mut app, &owner).await;
    let reissued = invite_ok(&app, tenant_id, &stale_email, "Member").await;
    assert_ne!(reissued, stale);
}

/// 宛先がすでにそのテナントのメンバーなら、期限内でも消す。ほかのテナントの招待は残る。
#[tokio::test]
async fn retention_purges_invitations_to_members() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let joined = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let other_tenant = insert_tenant(&app.state.db, owner.id).await;
    login(&mut app, &owner).await;
    add_member(&app, tenant_id, joined.id).await;
    let now = Utc::now();
    let live = now + Duration::days(6);
    let to_member = insert_invitation(&app, tenant_id, owner.id, &joined.email, live, now).await;
    let elsewhere = insert_invitation(&app, other_tenant, owner.id, &joined.email, live, now).await;
    let unregistered =
        insert_invitation(&app, tenant_id, owner.id, &unique_email(), live, now).await;

    assert_eq!(purge_once(&app.state.db).await.expect("purge"), 1);
    assert!(!invitation_exists(&app, to_member).await);
    assert!(invitation_exists(&app, elsewhere).await);
    assert!(invitation_exists(&app, unregistered).await);
}

#[tokio::test]
async fn resent_invitation_survives_retention() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let now = Utc::now();
    let id = insert_invitation(
        &app,
        tenant_id,
        owner.id,
        &unique_email(),
        now - Duration::days(i64::from(EXPIRED_GRACE_DAYS) + 1),
        now,
    )
    .await;
    login(&mut app, &owner).await;
    resend_ok(&app, tenant_id, id).await;

    assert_eq!(purge_once(&app.state.db).await.expect("purge"), 0);
    assert!(invitation_exists(&app, id).await);
}

/// 除名の直後に再送された招待を、掃除が古いメンバー行を見て消さないための猶予。
/// 1 時間以内に再送した招待はメンバー宛てでも残し、過ぎたら消す。
#[tokio::test]
async fn retention_keeps_invitation_resent_within_an_hour() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let invitee = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let now = Utc::now();
    let id = insert_invitation(
        &app,
        tenant_id,
        owner.id,
        &invitee.email,
        now + Duration::days(3),
        now,
    )
    .await;
    login(&mut app, &owner).await;
    resend_ok(&app, tenant_id, id).await;
    add_member(&app, tenant_id, invitee.id).await;

    assert_eq!(purge_once(&app.state.db).await.expect("purge"), 0);
    assert!(invitation_exists(&app, id).await);

    set_expires_at(
        &app,
        id,
        Utc::now() + Duration::days(TTL_DAYS) - Duration::hours(2),
    )
    .await;
    assert_eq!(purge_once(&app.state.db).await.expect("purge later"), 1);
    assert!(!invitation_exists(&app, id).await);
}

/// ほかの操作がロックしている行は待たずに飛ばし、次の回に消す。
#[tokio::test]
async fn retention_skips_locked_rows() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    login(&mut app, &owner).await;
    let now = Utc::now();
    let long_expired = now - Duration::days(i64::from(EXPIRED_GRACE_DAYS) + 1);
    let mut expired = Vec::new();
    let mut to_member = Vec::new();
    for _ in 0..2 {
        expired.push(
            insert_invitation(
                &app,
                tenant_id,
                owner.id,
                &unique_email(),
                long_expired,
                now,
            )
            .await,
        );
        let member = app.insert_user(false, false).await;
        add_member(&app, tenant_id, member.id).await;
        to_member.push(
            insert_invitation(
                &app,
                tenant_id,
                owner.id,
                &member.email,
                now + Duration::days(6),
                now,
            )
            .await,
        );
    }

    let locked = [expired[0], to_member[0]];
    let free = [expired[1], to_member[1]];
    let txn = app.state.db.begin().await.expect("begin");
    let held = tenant_invitations::Entity::find()
        .filter(tenant_invitations::Column::Id.is_in(locked))
        .lock_exclusive()
        .all(&txn)
        .await
        .expect("lock rows");
    assert_eq!(held.len(), 2);
    let purged = tokio::time::timeout(std::time::Duration::from_secs(5), purge_once(&app.state.db))
        .await
        .expect("ロック中の行を待たない")
        .expect("purge");
    assert_eq!(purged, 2);
    for id in free {
        assert!(!invitation_exists(&app, id).await);
    }
    for id in locked {
        assert!(invitation_exists(&app, id).await);
    }

    txn.rollback().await.expect("rollback");
    assert_eq!(purge_once(&app.state.db).await.expect("purge again"), 2);
    for id in locked {
        assert!(!invitation_exists(&app, id).await);
    }
}

#[tokio::test]
async fn tenant_invitation_list_paginates() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let other_tenant = insert_tenant(&app.state.db, owner.id).await;
    let base = Utc::now() - Duration::hours(1);
    let expires_at = base + Duration::days(7);
    // 上限の 100 を 1 件越える。作成日時は 2 件ずつ同じにして、ID でも並ぶことを見る
    let mut rows = Vec::with_capacity(101);
    for i in 0..101 {
        let created_at = base + Duration::seconds(i / 2);
        // 最も新しい 1 件は期限切れにする（一覧には出る）
        let expires_at = if i == 100 {
            Utc::now() - Duration::days(1)
        } else {
            expires_at
        };
        let id = insert_invitation(
            &app,
            tenant_id,
            owner.id,
            &unique_email(),
            expires_at,
            created_at,
        )
        .await;
        rows.push((created_at, id));
    }
    rows.sort_unstable_by(|a, b| b.cmp(a));
    let expected: Vec<String> = rows.iter().map(|(_, id)| id.to_string()).collect();
    insert_invitation(
        &app,
        other_tenant,
        owner.id,
        &unique_email(),
        expires_at,
        base,
    )
    .await;

    login(&mut app, &owner).await;
    let path = invitations_path(tenant_id);
    let ids = |page: &Value| -> Vec<String> {
        page["invitations"]
            .as_array()
            .expect("invitations")
            .iter()
            .map(|i| i["id"].as_str().expect("id").to_string())
            .collect()
    };
    let get = async |query: &str| -> Value {
        let res = app.get_with_session(&format!("{path}?{query}")).await;
        assert_eq!(res.status(), StatusCode::OK, "{query}");
        res.json().await.expect("list json")
    };

    let first = get("limit=500").await;
    assert_eq!(ids(&first), expected[..100]);
    assert_eq!(first["total"], 101);
    let cursor = first["next_cursor"].as_str().expect("next cursor");
    let last = get(&format!("limit=500&cursor={cursor}")).await;
    assert_eq!(ids(&last), expected[100..]);
    assert_eq!(last["total"], 101);
    assert_eq!(last["next_cursor"], Value::Null);

    // 既定は 20 件。先頭が 1 件だけの日時なので、境目は同じ作成日時の 2 件の間に来る
    let default_page = get("").await;
    assert_eq!(ids(&default_page), expected[..20]);
    let cursor = default_page["next_cursor"].as_str().expect("next cursor");
    let second = get(&format!("cursor={cursor}")).await;
    assert_eq!(ids(&second), expected[20..40]);
    assert_eq!(ids(&get("limit=0").await), expected[..1]);

    for query in ["cursor=broken", "cursor=", "limit=invalid"] {
        let res = app.get_with_session(&format!("{path}?{query}")).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(
            res.json::<Value>().await.expect("error json")["message"],
            "bad-request"
        );
    }
}
