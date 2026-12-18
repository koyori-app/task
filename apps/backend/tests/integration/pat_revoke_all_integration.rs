use crate::common::{TestApp, insert_passkey};
use axum::http::StatusCode;
use entity::scopes::Scope;
use entity::tenant_members::{self, TenantRole};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter,
};
use uuid::Uuid;

// revoke-all（DELETE /v1/personal_tokens/revoke-all）の認可。
//
// テナント配下の他人の鍵まで失効させる。通すのはオーナーとテナント Admin のセッションだけで、
// 2FA を強制するテナントでは、オーナーも 2FA を満たす必要がある（TASK-735）。
// 直近の本人確認は tenant_reauth_integration.rs が見る。

const PATH: &str = "/v1/personal_tokens/revoke-all";

async fn insert_member(db: &DatabaseConnection, tenant_id: Uuid, user_id: Uuid, role: TenantRole) {
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(user_id),
        role: Set(role),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(db)
    .await
    .expect("insert member");
}

async fn live_token_count(db: &DatabaseConnection, tenant_id: Uuid) -> u64 {
    use sea_orm::PaginatorTrait;
    entity::personal_tokens::Entity::find()
        .filter(
            entity::personal_tokens::Column::Id
                .in_subquery(backend::utils::auth::token_ids_bound_to(tenant_id)),
        )
        .filter(entity::personal_tokens::Column::Revoked.eq(false))
        .count(db)
        .await
        .expect("count tokens")
}

#[tokio::test]
async fn revoke_all_allows_owner_and_admin_and_rejects_member() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let tenant_id = app.insert_tenant_project(owner.id).await.tenant_id;
    let db = app.state.db.clone();
    insert_member(&db, tenant_id, admin.id, TenantRole::Admin).await;
    insert_member(&db, tenant_id, member.id, TenantRole::Member).await;
    let body = serde_json::json!({ "confirm_tenant_id": tenant_id });

    // 強制していないテナントでは、2FA の無いオーナーと Admin が通る
    for (user, expected) in [
        (&member, StatusCode::FORBIDDEN),
        (&admin, StatusCode::NO_CONTENT),
        (&owner, StatusCode::NO_CONTENT),
    ] {
        // 失効の対象になる鍵を 2 人分置く（他人の鍵にも及ぶ）
        for holder in [&owner, &admin] {
            app.insert_pat(holder.id, tenant_id, vec![Scope::ReadTask], None)
                .await;
        }
        let before = live_token_count(&db, tenant_id).await;
        app.reset_session_client();
        app.login_session(&user.email, &user.password).await;
        let res = app.delete_json_with_session(PATH, body.clone()).await;
        assert_eq!(res.status(), expected);
        let left = if expected == StatusCode::NO_CONTENT {
            0
        } else {
            before
        };
        assert_eq!(live_token_count(&db, tenant_id).await, left, "{expected}");
    }

    // セッション専用。オーナーの PAT でも通らない
    let pat = app
        .insert_pat(owner.id, tenant_id, vec![Scope::Api], None)
        .await;
    let res = app
        .client()
        .delete(format!("{}{PATH}", app.base_url()))
        .bearer_auth(&pat)
        .json(&body)
        .send()
        .await
        .expect("delete with bearer");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(live_token_count(&db, tenant_id).await, 1);

    for user in [&owner, &admin, &member] {
        app.cleanup_user(user.id).await;
    }
}

/// 強制下のテナントでは、2FA を満たさないオーナーと Admin のどちらも失効できない。
#[tokio::test]
async fn revoke_all_requires_2fa_under_enforcement() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let admin = app.insert_user(false, false).await;
    let tenant_id = app.insert_tenant_project(owner.id).await.tenant_id;
    let db = app.state.db.clone();
    insert_member(&db, tenant_id, admin.id, TenantRole::Admin).await;
    // 強制を掛けた後のログインは半認証で止まるので、先に本認証のセッションを得ておく
    let mut sessions = Vec::new();
    for user in [&owner, &admin] {
        app.reset_session_client();
        app.login_session_no_content(&user.email, &user.password)
            .await;
        sessions.push((user.id, app.session_client()));
    }
    let mut tenant = entity::tenants::Entity::find_by_id(tenant_id)
        .one(&db)
        .await
        .expect("find tenant")
        .expect("tenant exists")
        .into_active_model();
    tenant.require_2fa = Set(true);
    tenant.update(&db).await.expect("enable require_2fa");
    let body = serde_json::json!({ "confirm_tenant_id": tenant_id });

    for (user_id, session) in sessions {
        app.insert_pat(owner.id, tenant_id, vec![Scope::ReadTask], None)
            .await;
        app.use_session_client(session);
        let res = app.delete_json_with_session(PATH, body.clone()).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        let error: serde_json::Value = res.json().await.expect("error json");
        assert_eq!(error["message"], "2fa-setup-required");
        assert_eq!(live_token_count(&db, tenant_id).await, 1);

        // 対照: パスキーを足せば、同じセッションで通る
        insert_passkey(&db, user_id).await;
        let res = app.delete_json_with_session(PATH, body.clone()).await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert_eq!(live_token_count(&db, tenant_id).await, 0);
    }

    app.cleanup_user(owner.id).await;
    app.cleanup_user(admin.id).await;
}

/// revoke-all は、そのテナントの束縛だけを外す。ほかのテナントにも結び付いたトークンは
/// そちらで使い続けられ、束縛が無くなったトークンだけが使えなくなる。
#[tokio::test]
async fn revoke_all_unbinds_only_that_tenant() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let stranger = app.insert_user(false, false).await;
    let a = app.insert_tenant_project(owner.id).await.tenant_id;
    let b = app.insert_tenant_project(owner.id).await.tenant_id;
    let both = app
        .insert_pat_in_tenants(owner.id, &[a, b], vec![Scope::Api], None)
        .await;
    let only_a = app.insert_pat(owner.id, a, vec![Scope::Api], None).await;
    let projects = |t: Uuid| format!("/v1/tenants/{t}/projects");
    let body = serde_json::json!({ "confirm_tenant_id": a });

    // A のオーナーでない利用者は 403。束縛は変わらない
    app.reset_session_client();
    app.login_session(&stranger.email, &stranger.password).await;
    let res = app
        .delete_json_with_session("/v1/personal_tokens/revoke-all", body.clone())
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(live_token_count(&app.state.db, a).await, 2);
    assert_eq!(
        app.get_with_bearer(&projects(a), &only_a).await.status(),
        StatusCode::OK
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let res = app
        .delete_json_with_session("/v1/personal_tokens/revoke-all", body)
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    assert_eq!(
        app.get_with_bearer(&projects(b), &both).await.status(),
        StatusCode::OK,
        "もう 1 つのテナントでは使い続けられる"
    );
    assert_eq!(
        app.get_with_bearer(&projects(a), &both).await.status(),
        StatusCode::FORBIDDEN,
        "外したテナントでは使えない"
    );
    assert_eq!(
        app.get_with_bearer(&projects(a), &only_a).await.status(),
        StatusCode::UNAUTHORIZED,
        "束縛が無くなったトークンは取り消される"
    );
    assert_eq!(live_token_count(&app.state.db, a).await, 0);
    assert_eq!(live_token_count(&app.state.db, b).await, 1);

    app.cleanup_user(owner.id).await;
    app.cleanup_user(stranger.id).await;
}
