//! テナントのオーナーは `tenant_members` の `Owner` の行（TASK-702）。
//!
//! `Owner` の行はテナントの作成だけが作り、ほかの入口は作らず、消さず、ロールを変えない。
//! 拒否と、対照の成功を組にして確かめる。

use crate::common::{TestApp, TestUser, stop_inheriting};
use axum::http::StatusCode;
use entity::tenant_members::{self, TenantRole};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use uuid::Uuid;

struct Fixture {
    app: TestApp,
    owner: TestUser,
    admin: TestUser,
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

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app.login_session(&user.email, &user.password).await;
    }

    async fn role_of(&self, user: &TestUser) -> Option<TenantRole> {
        service::access::tenant_role(&self.app.state.db, self.tenant_id, user.id)
            .await
            .expect("tenant role")
    }
}

async fn message(res: reqwest::Response) -> Value {
    res.json::<Value>().await.expect("error body")["message"].clone()
}

async fn assert_not_assignable(res: reqwest::Response, what: &str) {
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{what}");
    assert_eq!(message(res).await, "owner-role-not-assignable", "{what}");
}

/// オーナーが API でテナントを作り、`Admin` と `Member` を 1 人ずつ足す。ログインはオーナーのまま返す
async fn fixture() -> Fixture {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let res = app
        .post_json_with_session(
            "/v1/tenants",
            json!({ "display_id": format!("own-{}", &Uuid::new_v4().to_string()[..8]), "name": "Owner Role" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED, "テナントの作成");
    let tenant: Value = res.json().await.expect("tenant json");
    assert_eq!(tenant["owner_id"], owner.id.to_string());
    let tenant_id = Uuid::parse_str(tenant["id"].as_str().expect("id")).expect("uuid");
    for (user, role) in [(&admin, "Admin"), (&member, "Member")] {
        let res = app
            .post_json_with_session(
                &format!("/v1/tenants/{tenant_id}/members"),
                json!({ "user_id": user.id, "role": role }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED, "メンバー追加 {role}");
    }
    Fixture {
        app,
        owner,
        admin,
        member,
        tenant_id,
    }
}

#[tokio::test]
async fn creating_a_tenant_makes_exactly_one_owner_row_listed_first() {
    let f = fixture().await;

    let owners = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(f.tenant_id))
        .filter(tenant_members::Column::Role.eq(TenantRole::Owner))
        .all(&f.app.state.db)
        .await
        .expect("owner rows");
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].user_id, f.owner.id);

    let res = f.app.get_with_session(&f.members_path()).await;
    assert_eq!(res.status(), StatusCode::OK);
    let members: Vec<Value> = res.json().await.expect("members json");
    assert_eq!(members.len(), 3, "合成行は無い: {members:?}");
    assert_eq!(members[0]["role"], "Owner");
    assert_eq!(members[0]["user_id"], f.owner.id.to_string());
    // id は利用者の id ではなく所属行の id
    assert_eq!(members[0]["id"], owners[0].id.to_string());
    let roles: Vec<&str> = members[1..]
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert!(
        roles.contains(&"Admin") && roles.contains(&"Member"),
        "{roles:?}"
    );
}

#[tokio::test]
async fn nobody_can_add_or_invite_an_owner() {
    let mut f = fixture().await;
    let extra = f.app.insert_user(false, false).await;
    let invitations = format!("/v1/tenants/{}/invitations", f.tenant_id);

    for actor in [f.owner.clone(), f.admin.clone()] {
        f.login(&actor).await;
        let res = f
            .app
            .post_json_with_session(
                &f.members_path(),
                json!({ "user_id": extra.id, "role": "Owner" }),
            )
            .await;
        assert_not_assignable(res, "Owner での追加").await;
        let res = f
            .app
            .post_json_with_session(
                &invitations,
                json!({ "email": "owner-invite@example.com", "role": "Owner" }),
            )
            .await;
        assert_not_assignable(res, "Owner での招待").await;
    }
    assert_eq!(f.role_of(&extra).await, None);

    // 対照: Admin は Member として追加でき、Member として招待できる
    let res = f
        .app
        .post_json_with_session(
            &f.members_path(),
            json!({ "user_id": extra.id, "role": "Member" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let res = f
        .app
        .post_json_with_session(
            &invitations,
            json!({ "email": "member-invite@example.com", "role": "Member" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);

    // オーナーは既に行を持つので、追加し直すと重複になる
    let res = f
        .app
        .post_json_with_session(
            &f.members_path(),
            json!({ "user_id": f.owner.id, "role": "Member" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(f.role_of(&f.owner).await, Some(TenantRole::Owner));
}

#[tokio::test]
async fn an_admin_cannot_touch_the_owner_row() {
    let mut f = fixture().await;
    let (admin, owner, member) = (f.admin.clone(), f.owner.clone(), f.member.clone());

    f.login(&admin).await;
    for body in [
        json!({ "department": "乗っ取り" }),
        json!({ "role": "Member" }),
        json!({ "role": "Owner", "team": "x" }),
    ] {
        let res = f
            .app
            .put_json_with_session(&f.member_path(&owner), body.clone())
            .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{body}");
    }
    let res = f.app.delete_with_session(&f.member_path(&owner)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let row = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(f.tenant_id))
        .filter(tenant_members::Column::UserId.eq(owner.id))
        .one(&f.app.state.db)
        .await
        .expect("find owner row")
        .expect("オーナーの行は残る");
    assert_eq!(row.role, TenantRole::Owner);
    assert_eq!((row.department, row.team), (None, None));

    // Admin は Member を Owner に上げられない
    let res = f
        .app
        .put_json_with_session(&f.member_path(&member), json!({ "role": "Owner" }))
        .await;
    assert_not_assignable(res, "Member を Owner へ").await;
    assert_eq!(f.role_of(&member).await, Some(TenantRole::Member));

    // 対照: Admin は Member の行を変えられ、外せる
    let res = f
        .app
        .put_json_with_session(
            &f.member_path(&member),
            json!({ "role": "Viewer", "department": "開発" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(
        (&body["role"], &body["department"]),
        (&json!("Viewer"), &json!("開発"))
    );
    let res = f.app.delete_with_session(&f.member_path(&member)).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn the_owner_edits_only_the_profile_of_the_owner_row() {
    let f = fixture().await;
    let path = f.member_path(&f.owner);

    // 自分のロールは下げられず、自分の行も外せない
    let res = f
        .app
        .put_json_with_session(&path, json!({ "role": "Admin" }))
        .await;
    assert_not_assignable(res, "オーナーの降格").await;
    let res = f.app.delete_with_session(&path).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.role_of(&f.owner).await, Some(TenantRole::Owner));

    // 対照: 所属は変えられる。role に Owner を送り返しても通る
    let res = f
        .app
        .put_json_with_session(&path, json!({ "department": " 経営企画 " }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let res = f
        .app
        .put_json_with_session(&path, json!({ "role": "Owner", "team": "役員" }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["role"], "Owner");
    assert_eq!(body["department"], "経営企画");
    assert_eq!(body["team"], "役員");

    // プロフィールにも同じ所属が出る
    let res = f
        .app
        .get_with_session(&format!("/v1/tenants/{}/users/{}", f.tenant_id, f.owner.id))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let profile: Value = res.json().await.unwrap();
    assert_eq!(profile["membership"], "Owner");
    assert_eq!(profile["department"], "経営企画");
}

#[tokio::test]
async fn the_owner_keeps_owner_only_powers_and_unconditional_project_access() {
    let mut f = fixture().await;
    let (admin, owner, member) = (f.admin.clone(), f.owner.clone(), f.member.clone());
    let tenant_path = format!("/v1/tenants/{}", f.tenant_id);

    // 継承しないプロジェクト（明示の指定なし）と、Member の個人プロジェクト
    let res = f
        .app
        .post_json_with_session(
            &format!("{tenant_path}/projects"),
            json!({ "name": "closed" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let closed: Value = res.json().await.unwrap();
    let closed_id = Uuid::parse_str(closed["id"].as_str().unwrap()).unwrap();
    stop_inheriting(&f.app.state.db, closed_id).await;
    f.login(&member).await;
    let res = f
        .app
        .get_with_session(&format!("{tenant_path}/users/me/personal-project"))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let personal: Value = res.json().await.unwrap();
    let projects = [
        format!("{tenant_path}/projects/{closed_id}"),
        format!(
            "{tenant_path}/projects/{}",
            personal["id"].as_str().unwrap()
        ),
    ];

    // Admin は閉じた共有プロジェクトに入れるが、他人の個人プロジェクトには入れず、テナントの削除もできない
    f.login(&admin).await;
    for (path, expected) in projects.iter().zip([StatusCode::OK, StatusCode::FORBIDDEN]) {
        let res = f.app.get_with_session(path).await;
        assert_eq!(res.status(), expected, "{path}");
    }
    let res = f.app.delete_with_session(&tenant_path).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    // 再認証の不足（reauth-required）ではなく、ロールで断られている
    assert_eq!(message(res).await, "forbidden");
    let res = f.app.get_with_session("/v1/tenants").await;
    let items: Vec<Value> = res.json().await.unwrap();
    let item = &items[0];
    assert_eq!(
        (&item["membership"], &item["member_role"], &item["owner_id"]),
        (
            &json!("Member"),
            &json!("Admin"),
            &json!(owner.id.to_string())
        )
    );

    // 対照: オーナーは所属行を持っていても公開規則を通らずに入れ、テナントを更新できる
    f.login(&owner).await;
    for path in &projects {
        let res = f.app.get_with_session(path).await;
        assert_eq!(res.status(), StatusCode::OK, "{path}");
    }
    let res = f
        .app
        .put_json_with_session(&tenant_path, json!({ "name": "by owner" }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["owner_id"], owner.id.to_string());
    let res = f.app.get_with_session("/v1/tenants").await;
    let items: Vec<Value> = res.json().await.unwrap();
    let item = &items[0];
    assert_eq!(
        (&item["membership"], &item["member_role"], &item["owner_id"]),
        (&json!("Owner"), &Value::Null, &json!(owner.id.to_string()))
    );
}

#[tokio::test]
async fn deleting_the_owners_account_keeps_the_owner_row() {
    let mut f = fixture().await;
    let owner = f.owner.clone();
    // オーナーは別のテナントでは Member
    let other_owner = f.app.insert_user(false, false).await;
    let other = f.app.insert_tenant_project(other_owner.id).await;
    crate::common::ensure_tenant_member_for_project(&f.app.state.db, other.project_id, owner.id)
        .await;
    let role_in_other = |app: &TestApp| {
        let db = app.state.db.clone();
        async move {
            service::access::tenant_role(&db, other.tenant_id, owner.id)
                .await
                .expect("role")
        }
    };
    assert_eq!(role_in_other(&f.app).await, Some(TenantRole::Member));

    let sysadmin = f.app.insert_user(true, false).await;
    f.login(&sysadmin).await;
    let res = f
        .app
        .delete_with_session(&format!("/v1/admin/users/{}", owner.id))
        .await;
    assert!(res.status().is_success(), "{}", res.status());

    assert_eq!(f.role_of(&owner).await, Some(TenantRole::Owner));
    assert_eq!(role_in_other(&f.app).await, None);
    let res = f
        .app
        .get_with_session(&format!("/v1/admin/tenants/{}", f.tenant_id))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let tenant: Value = res.json().await.unwrap();
    assert_eq!(tenant["owner_id"], owner.id.to_string());
}

/// `Owner` の行が欠けたテナント（`users` の行を DB から直に消すと CASCADE で起きる）が 1 つあっても、
/// 一覧は 500 にならず、ほかのテナントは載る
#[tokio::test]
async fn a_tenant_without_an_owner_row_does_not_break_the_lists() {
    let mut f = fixture().await;
    let (admin, tenant_id) = (f.admin.clone(), f.tenant_id);
    // 対照のテナント: admin は別のテナントのオーナーでもある
    let other = f.app.insert_tenant_project(admin.id).await;
    tenant_members::Entity::delete_many()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::Role.eq(TenantRole::Owner))
        .exec(&f.app.state.db)
        .await
        .expect("delete owner row");

    f.login(&admin).await;
    let res = f.app.get_with_session("/v1/tenants").await;
    assert_eq!(res.status(), StatusCode::OK);
    let items: Vec<Value> = res.json().await.unwrap();
    let owner_of = |id: Uuid| {
        items
            .iter()
            .find(|item| item["id"] == id.to_string())
            .map(|item| item["owner_id"].clone())
    };
    assert_eq!(owner_of(tenant_id), Some(Value::Null));
    assert_eq!(owner_of(other.tenant_id), Some(json!(admin.id.to_string())));

    let sysadmin = f.app.insert_user(true, false).await;
    f.login(&sysadmin).await;
    let res = f.app.get_with_session("/v1/admin/tenants").await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    let ids: Vec<&Value> = body["tenants"]
        .as_array()
        .expect("tenants")
        .iter()
        .map(|tenant| &tenant["id"])
        .collect();
    assert!(ids.contains(&&json!(other.tenant_id.to_string())));
    assert!(!ids.contains(&&json!(tenant_id.to_string())));
}
