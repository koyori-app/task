//! テナントの `Admin` を付ける・外すのはオーナーだけ（TASK-738）。
//!
//! 自分の `Admin` を降ろすことと、自分がテナントから抜けることは除く。
//! 拒否と、対照の成功を組にして確かめる。

use crate::common::{TestApp, TestUser};
use apalis::prelude::Data;
use axum::http::StatusCode;
use common::error::AppError;
use entity::scopes::Scope;
use entity::tenant_invitations;
use entity::tenant_members::{self, TenantRole};
use job::tenant_invitation_email::{TenantInvitationEmailJob, process};
use reqwest::Method;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, IntoActiveModel,
    QueryFilter, Statement, TransactionTrait,
};
use serde_json::{Value, json};
use service::tenant_invitations::{invitation_token, send_slot_key};
use std::time::Duration;
use uuid::Uuid;

struct Fixture {
    app: TestApp,
    owner: TestUser,
    admin: TestUser,
    other_admin: TestUser,
    member: TestUser,
    tenant_id: Uuid,
}

impl Fixture {
    fn members_path(&self) -> String {
        format!("/v1/tenants/{}/members", self.tenant_id)
    }

    fn member_path(&self, user: &TestUser) -> String {
        format!("{}/{}", self.members_path(), user.id)
    }

    fn invitations_path(&self) -> String {
        format!("/v1/tenants/{}/invitations", self.tenant_id)
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app.login_session(&user.email, &user.password).await;
    }

    async fn row(&self, user: &TestUser) -> Option<tenant_members::Model> {
        tenant_members::Entity::find()
            .filter(tenant_members::Column::TenantId.eq(self.tenant_id))
            .filter(tenant_members::Column::UserId.eq(user.id))
            .one(&self.app.state.db)
            .await
            .expect("find member row")
    }

    async fn role_of(&self, user: &TestUser) -> Option<TenantRole> {
        self.row(user).await.map(|row| row.role)
    }

    /// API を通さずにロールを書き換える
    async fn force_role(&self, user: &TestUser, role: TenantRole) {
        let mut row = self
            .row(user)
            .await
            .expect("member row")
            .into_active_model();
        row.role = Set(role);
        row.update(&self.app.state.db).await.expect("update role");
    }

    async fn add(&self, user: &TestUser, role: &str) -> StatusCode {
        self.app
            .post_json_with_session(
                &self.members_path(),
                json!({ "user_id": user.id, "role": role }),
            )
            .await
            .status()
    }

    async fn put(&self, user: &TestUser, body: Value) -> StatusCode {
        self.app
            .put_json_with_session(&self.member_path(user), body)
            .await
            .status()
    }

    async fn remove(&self, user: &TestUser) -> StatusCode {
        self.app
            .delete_with_session(&self.member_path(user))
            .await
            .status()
    }

    async fn invite(&self, email: &str, role: &str) -> reqwest::Response {
        self.app
            .post_json_with_session(
                &self.invitations_path(),
                json!({ "email": email, "role": role }),
            )
            .await
    }

    async fn invite_ok(&self, email: &str, role: &str) -> Uuid {
        let res = self.invite(email, role).await;
        assert_eq!(res.status(), StatusCode::CREATED, "{role} の招待");
        let body: Value = res.json().await.expect("invitation json");
        Uuid::parse_str(body["id"].as_str().expect("id")).expect("uuid")
    }

    async fn resend(&self, invitation_id: Uuid) -> StatusCode {
        self.app
            .post_json_with_session(
                &format!("{}/{invitation_id}/resend", self.invitations_path()),
                json!({}),
            )
            .await
            .status()
    }

    async fn invitation(&self, id: Uuid) -> tenant_invitations::Model {
        tenant_invitations::Entity::find_by_id(id)
            .one(&self.app.state.db)
            .await
            .expect("find invitation")
            .expect("invitation exists")
    }

    /// 今の世代のトークン
    async fn token(&self, id: Uuid) -> String {
        invitation_token(
            id,
            self.invitation(id).await.generation,
            &self.app.state.settings.personal_token_secret,
        )
        .expect("token")
    }

    async fn accept(&self, token: &str) -> reqwest::Response {
        self.app
            .post_json_with_session("/v1/invitations/accept", json!({ "token": token }))
            .await
    }

    async fn clear_send_slot(&self, email: &str) {
        let mut conn = self
            .app
            .state
            .redis_client
            .conn
            .acquire()
            .await
            .expect("redis acquire");
        let _: () = redis::cmd("DEL")
            .arg(send_slot_key(self.tenant_id, email))
            .query_async(&mut conn)
            .await
            .expect("redis DEL");
    }

    /// 今の世代の送信ジョブを回し、その宛先へ届いたメールの数を返す
    async fn mails_after_job(&self, invitation_id: Uuid, email: &str) -> usize {
        let state = job::JobState {
            settings: self.app.state.settings.clone(),
            db: self.app.state.db.clone(),
            redis_client: self.app.state.redis_client.clone(),
            smtp_client: self.app.state.smtp_client.clone(),
            http_client: self.app.state.http_client.clone(),
            review_summary_storage: self.app.state.review_summary_storage.clone(),
            github_issue_sync_storage: self.app.state.github_issue_sync_storage.clone(),
            pg_pool: self.app.state.pg_pool.clone(),
            oauth_settings: self.app.state.oauth_settings.clone(),
        };
        let generation = self.invitation(invitation_id).await.generation;
        process(
            TenantInvitationEmailJob::new(invitation_id, generation),
            Data::new(state),
        )
        .await
        .expect("invitation email job");
        self.app
            .sent_mails()
            .iter()
            .filter(|mail| mail.to == email)
            .count()
    }
}

/// オーナーがテナントを作り、`Admin` 2 人と `Member` 1 人を足す。ログインはオーナーのまま返す
async fn fixture() -> Fixture {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let other_admin = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let res = app
        .post_json_with_session(
            "/v1/tenants",
            json!({ "display_id": format!("adm-{}", &Uuid::new_v4().to_string()[..8]), "name": "Admin Role" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED, "テナントの作成");
    let tenant: Value = res.json().await.expect("tenant json");
    let f = Fixture {
        app,
        owner,
        admin,
        other_admin,
        member,
        tenant_id: Uuid::parse_str(tenant["id"].as_str().expect("id")).expect("uuid"),
    };
    for (user, role) in [
        (&f.admin, "Admin"),
        (&f.other_admin, "Admin"),
        (&f.member, "Member"),
    ] {
        assert_eq!(f.add(user, role).await, StatusCode::CREATED, "{role} 追加");
    }
    f
}

fn unique_email() -> String {
    format!("admin-role-{}@example.com", Uuid::new_v4())
}

#[tokio::test]
async fn an_admin_cannot_demote_or_remove_another_admin() {
    let mut f = fixture().await;
    let (admin, target) = (f.admin.clone(), f.other_admin.clone());
    f.login(&admin).await;

    for body in [
        json!({ "role": "Member" }),
        json!({ "role": "Viewer", "department": "左遷" }),
    ] {
        assert_eq!(
            f.put(&target, body.clone()).await,
            StatusCode::FORBIDDEN,
            "{body}"
        );
    }
    assert_eq!(f.remove(&target).await, StatusCode::FORBIDDEN);

    let row = f.row(&target).await.expect("行は残る");
    assert_eq!(row.role, TenantRole::Admin);
    assert_eq!(row.department, None, "断った PUT の所属も保存しない");

    // 対照: ロールが動かない更新は、他の Admin の行でも通る
    for body in [
        json!({ "department": "開発" }),
        json!({ "role": "Admin", "team": "基盤" }),
    ] {
        assert_eq!(f.put(&target, body.clone()).await, StatusCode::OK, "{body}");
    }
    let row = f.row(&target).await.expect("member row");
    assert_eq!(row.role, TenantRole::Admin);
    assert_eq!(row.department.as_deref(), Some("開発"));
    assert_eq!(row.team.as_deref(), Some("基盤"));
}

#[tokio::test]
async fn an_admin_cannot_make_another_admin() {
    let mut f = fixture().await;
    let (admin, member) = (f.admin.clone(), f.member.clone());
    let extra = f.app.insert_user(false, false).await;
    f.login(&admin).await;

    assert_eq!(
        f.put(&member, json!({ "role": "Admin", "team": "x" }))
            .await,
        StatusCode::FORBIDDEN
    );
    let row = f.row(&member).await.expect("member row");
    assert_eq!((row.role, row.team), (TenantRole::Member, None));

    assert_eq!(f.add(&extra, "Admin").await, StatusCode::FORBIDDEN);
    assert_eq!(f.role_of(&extra).await, None);
}

#[tokio::test]
async fn an_admin_cannot_issue_or_resend_an_admin_invitation() {
    let mut f = fixture().await;
    let (owner, admin) = (f.owner.clone(), f.admin.clone());
    let (refused, pending) = (unique_email(), unique_email());

    f.login(&admin).await;
    assert_eq!(
        f.invite(&refused, "Admin").await.status(),
        StatusCode::FORBIDDEN
    );
    let rows = tenant_invitations::Entity::find()
        .filter(tenant_invitations::Column::TenantId.eq(f.tenant_id))
        .all(&f.app.state.db)
        .await
        .expect("invitations");
    assert!(rows.is_empty(), "{rows:?}");
    // 断った招待は送信の枠を使わないので、直後の招待が 429 にならない
    f.invite_ok(&refused, "Member").await;

    f.login(&owner).await;
    let id = f.invite_ok(&pending, "Admin").await;
    let before = f.invitation(id).await;
    f.clear_send_slot(&pending).await;
    f.login(&admin).await;
    assert_eq!(f.resend(id).await, StatusCode::FORBIDDEN);
    let after = f.invitation(id).await;
    assert_eq!(
        (after.generation, after.invited_by),
        (before.generation, owner.id)
    );

    // 対照: Member の招待は、Admin も再送できる
    f.login(&owner).await;
    let email = unique_email();
    let id = f.invite_ok(&email, "Member").await;
    f.clear_send_slot(&email).await;
    f.login(&admin).await;
    assert_eq!(f.resend(id).await, StatusCode::OK);
}

/// この変更より前に Admin が出した `Admin` の招待は使えない。オーナーが再送すれば使える。
#[tokio::test]
async fn an_admin_invitation_from_a_non_owner_is_dead_until_the_owner_resends_it() {
    let mut f = fixture().await;
    let owner = f.owner.clone();
    let recipient = f.app.insert_user(false, false).await;
    let email = recipient.email.clone();

    let id = f.invite_ok(&email, "Admin").await;
    let mut row = f.invitation(id).await.into_active_model();
    row.invited_by = Set(f.admin.id);
    row.update(&f.app.state.db).await.expect("swap inviter");
    let token = f.token(id).await;

    assert_eq!(f.mails_after_job(id, &email).await, 0, "メールを送らない");
    f.login(&recipient).await;
    let preview = f
        .app
        .post_json("/v1/invitations/preview", json!({ "token": token }))
        .await;
    assert_eq!(preview.status(), StatusCode::NOT_FOUND);
    assert_eq!(f.accept(&token).await.status(), StatusCode::NOT_FOUND);
    let by_id = f
        .app
        .post_json_with_session(&format!("/v1/invitations/{id}/accept"), json!(null))
        .await;
    assert_eq!(by_id.status(), StatusCode::NOT_FOUND);
    let list = f.app.get_with_session("/v1/invitations").await;
    assert_eq!(list.status(), StatusCode::OK);
    let list: Value = list.json().await.expect("list json");
    assert_eq!(
        (&list["invitations"], &list["total"]),
        (&json!([]), &json!(0))
    );
    assert_eq!(f.role_of(&recipient).await, None);

    f.clear_send_slot(&email).await;
    f.login(&owner).await;
    assert_eq!(f.resend(id).await, StatusCode::OK);
    assert_eq!(f.mails_after_job(id, &email).await, 1);
    let token = f.token(id).await;
    f.login(&recipient).await;
    let list = f.app.get_with_session("/v1/invitations").await;
    let list: Value = list.json().await.expect("list json");
    assert_eq!(list["invitations"][0]["id"], id.to_string());
    assert_eq!(f.accept(&token).await.status(), StatusCode::CREATED);
    assert_eq!(f.role_of(&recipient).await, Some(TenantRole::Admin));
}

#[tokio::test]
async fn the_owner_promotes_demotes_removes_adds_and_invites_admins() {
    let mut f = fixture().await;
    let (member, admin) = (f.member.clone(), f.admin.clone());
    let extra = f.app.insert_user(false, false).await;
    let recipient = f.app.insert_user(false, false).await;

    assert_eq!(
        f.put(&member, json!({ "role": "Admin" })).await,
        StatusCode::OK
    );
    assert_eq!(f.role_of(&member).await, Some(TenantRole::Admin));
    assert_eq!(
        f.put(&member, json!({ "role": "Viewer" })).await,
        StatusCode::OK
    );
    assert_eq!(f.role_of(&member).await, Some(TenantRole::Viewer));
    assert_eq!(f.remove(&admin).await, StatusCode::NO_CONTENT);
    assert_eq!(f.role_of(&admin).await, None);
    assert_eq!(f.add(&extra, "Admin").await, StatusCode::CREATED);

    let id = f.invite_ok(&recipient.email, "Admin").await;
    let token = f.token(id).await;
    f.login(&recipient).await;
    assert_eq!(f.accept(&token).await.status(), StatusCode::CREATED);
    assert_eq!(f.role_of(&recipient).await, Some(TenantRole::Admin));
}

#[tokio::test]
async fn an_admin_still_manages_members_and_viewers() {
    let mut f = fixture().await;
    let admin = f.admin.clone();
    let first = f.app.insert_user(false, false).await;
    let second = f.app.insert_user(false, false).await;
    f.login(&admin).await;

    assert_eq!(f.add(&first, "Member").await, StatusCode::CREATED);
    assert_eq!(f.add(&second, "Viewer").await, StatusCode::CREATED);
    assert_eq!(
        f.put(&first, json!({ "role": "Viewer" })).await,
        StatusCode::OK
    );
    assert_eq!(
        f.put(&second, json!({ "role": "Member" })).await,
        StatusCode::OK
    );
    assert_eq!(f.role_of(&first).await, Some(TenantRole::Viewer));
    assert_eq!(f.role_of(&second).await, Some(TenantRole::Member));
    for user in [&first, &second] {
        assert_eq!(f.remove(user).await, StatusCode::NO_CONTENT);
    }
    for role in ["Member", "Viewer"] {
        f.invite_ok(&unique_email(), role).await;
    }
}

#[tokio::test]
async fn an_admin_can_step_down_and_leave() {
    let mut f = fixture().await;
    let (admin, other) = (f.admin.clone(), f.other_admin.clone());

    f.login(&admin).await;
    assert_eq!(
        f.put(&admin, json!({ "role": "Member" })).await,
        StatusCode::OK
    );
    assert_eq!(f.role_of(&admin).await, Some(TenantRole::Member));

    f.login(&other).await;
    assert_eq!(f.remove(&other).await, StatusCode::NO_CONTENT);
    assert_eq!(f.role_of(&other).await, None);
}

#[tokio::test]
async fn personal_tokens_follow_the_same_rule() {
    let f = fixture().await;
    let extra = f.app.insert_user(false, false).await;
    let admin_pat = f
        .app
        .insert_pat(f.admin.id, f.tenant_id, vec![Scope::WriteTenant], None)
        .await;
    let owner_pat = f
        .app
        .insert_pat(f.owner.id, f.tenant_id, vec![Scope::WriteTenant], None)
        .await;

    for (pat, target, role, expected) in [
        (&admin_pat, &f.other_admin, "Member", StatusCode::FORBIDDEN),
        (&admin_pat, &f.member, "Viewer", StatusCode::OK),
        // Admin を付ける操作は本人確認の要るセッション専用（TASK-734）。外すのは PAT でもできる
        (&owner_pat, &f.member, "Admin", StatusCode::FORBIDDEN),
        (&owner_pat, &f.other_admin, "Member", StatusCode::OK),
    ] {
        let res = f
            .app
            .put_json_with_bearer(&f.member_path(target), json!({ "role": role }), pat)
            .await;
        assert_eq!(res.status(), expected, "{role}");
    }
    let res = f
        .app
        .post_json_with_bearer(
            &f.members_path(),
            json!({ "user_id": extra.id, "role": "Admin" }),
            &admin_pat,
        )
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.role_of(&f.other_admin).await, Some(TenantRole::Member));
    assert_eq!(f.role_of(&f.member).await, Some(TenantRole::Viewer));
    assert_eq!(f.role_of(&extra).await, None);
}

/// オーナーの昇格と並んだ降格・除名は、昇格の確定を待ってから判定する。
/// 待たずに読むと、古い `Member` の判定のまま、できたばかりの Admin を外せる。
#[tokio::test]
async fn demoting_or_removing_waits_for_a_concurrent_promotion() {
    let mut f = fixture().await;
    let (admin, target) = (f.admin.clone(), f.member.clone());
    f.login(&admin).await;

    for method in [Method::PUT, Method::DELETE] {
        f.force_role(&target, TenantRole::Member).await;
        let promoting = f.app.state.db.begin().await.expect("begin promote");
        let mut row = f.row(&target).await.expect("row").into_active_model();
        row.role = Set(TenantRole::Admin);
        row.update(&promoting).await.expect("promote");
        let blocker: i32 = promoting
            .query_one_raw(Statement::from_string(
                promoting.get_database_backend(),
                "SELECT pg_backend_pid()",
            ))
            .await
            .expect("pid query")
            .expect("pid row")
            .try_get_by_index(0)
            .expect("pid");

        let mut request = f.app.session_client().request(
            method.clone(),
            format!("{}{}", f.app.base_url, f.member_path(&target)),
        );
        if method == Method::PUT {
            request = request.json(&json!({ "role": "Viewer" }));
        }
        let pending = tokio::spawn(async move { request.send().await.expect("response") });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !common::db::query_one_bool(
                &f.app.state.db,
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                    WHERE datname = current_database() AND ? = ANY(pg_blocking_pids(pid)))",
                vec![blocker.into()],
            )
            .await
            .expect("blocking query")
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("要求は昇格の行ロックを待つ");
        promoting.commit().await.expect("commit promote");

        let res = pending.await.expect("join");
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method}");
        assert_eq!(
            f.role_of(&target).await,
            Some(TenantRole::Admin),
            "{method}"
        );
    }
}

/// handler の `require_tenant_admin` を通り過ぎた後に降格された人は、自分を Admin に戻せない。
/// 本人の例外は、ロールを手放す側だけに効く。
#[tokio::test]
async fn a_demoted_admin_cannot_restore_themselves_with_an_in_flight_request() {
    let f = fixture().await;
    f.force_role(&f.admin, TenantRole::Member).await;

    let result = service::tenant_members::update_member(
        &f.app.state.db,
        f.tenant_id.into(),
        f.admin.id,
        f.admin.id,
        serde_json::from_value(json!({ "role": "Admin" })).expect("request body"),
        service::audit::AuditOrigin {
            ip_address: None,
            user_agent: None,
        },
    )
    .await;
    assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
    assert_eq!(f.role_of(&f.admin).await, Some(TenantRole::Member));
}
