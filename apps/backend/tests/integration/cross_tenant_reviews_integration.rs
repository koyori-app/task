use std::collections::HashSet;

use crate::common::{TestApp, ensure_tenant_member_for_project, insert_extra_project, json_body};
use axum::http::StatusCode;
use chrono::Utc;
use entity::project_members::ProjectRole;
use entity::review_findings::{FindingSeverity, FindingState};
use entity::scopes::Scope;
use entity::{
    forge_pull_requests, project_members, projects, review_findings, reviews, tenant_members,
    tenants,
};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use uuid::Uuid;

const PATH: &str = "/v1/users/me/reviews/pull-requests";
const HEAD: &str = "60cdd77a1b2c3d4e5f60718293a4b5c6d7e8f901";

/// 連携の無いプロジェクトのラウンド（空のリポジトリの PR 行を指す）
pub(super) async fn review(
    db: &sea_orm::DatabaseConnection,
    project_id: Uuid,
    reviewer_id: Uuid,
    pr_number: i32,
) -> reviews::ActiveModel {
    review_in(db, project_id, reviewer_id, ["", "", "", ""], pr_number).await
}

/// `[host, host_url, owner, name]` のリポジトリの PR を指すラウンド
async fn review_in(
    db: &sea_orm::DatabaseConnection,
    project_id: Uuid,
    reviewer_id: Uuid,
    [host, host_url, owner, name]: [&str; 4],
    pr_number: i32,
) -> reviews::ActiveModel {
    let pull_request_id =
        crate::common::review_pull_request(db, project_id, host, host_url, owner, name, pr_number)
            .await;
    reviews::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        pull_request_id: Set(pull_request_id),
        reviewer_id: Set(reviewer_id),
        round: Set(1),
        head_sha: Set(HEAD.into()),
        summary: Set(String::new()),
        created_at: Set(Utc::now().into()),
        ..Default::default()
    }
}

async fn listing(app: &TestApp, token: &str, query: &str) -> Value {
    let response = app.get_with_bearer(&format!("{PATH}{query}"), token).await;
    let status = response.status();
    let body = json_body(response).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn listed_projects(body: &Value) -> HashSet<Uuid> {
    body["pull_requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            assert_eq!(row["tenant"].as_object().unwrap().len(), 3, "{row}");
            Uuid::parse_str(row["project"]["id"].as_str().unwrap()).unwrap()
        })
        .collect()
}

async fn set_project_membership(app: &TestApp, id: Uuid, personal_owner: Option<Uuid>) {
    let mut project: projects::ActiveModel = projects::Entity::find_by_id(id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    project.inherit_tenant_members = Set(false);
    project.is_personal = Set(personal_owner.is_some());
    project.personal_owner_id = Set(personal_owner);
    project.update(&app.state.db).await.unwrap();
}

async fn name_member(app: &TestApp, project_id: Uuid, user_id: Uuid) {
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(ProjectRole::Member),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn cross_tenant_reviews_returns_empty_for_authenticated_user() {
    let mut app = TestApp::new().await;
    assert_eq!(
        app.get_with_bearer(PATH, "invalid").await.status(),
        StatusCode::UNAUTHORIZED
    );

    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let response = app.get_with_session(PATH).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = json_body(response).await;
    assert_eq!(body, json!({ "pull_requests": [], "total": 0 }));

    app.enable_2fa(&user).await;
    app.login_half_authed(&user).await;
    assert_eq!(
        app.get_with_session(PATH).await.status(),
        StatusCode::FORBIDDEN
    );

    let suspended = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(suspended.id).await;
    let pat = app
        .insert_pat(suspended.id, tp.tenant_id, vec![Scope::ReadReview], None)
        .await;
    let mut account: entity::users::ActiveModel = entity::users::Entity::find_by_id(suspended.id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    account.is_suspended = Set(true);
    account.update(&app.state.db).await.unwrap();
    let res = app.get_with_bearer(PATH, &pat).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(res).await["message"], "account-suspended");
}

#[tokio::test]
async fn cross_tenant_reviews_respects_membership_and_token_bindings() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let other = app.insert_user_default().await;
    let owned = app.insert_tenant_project(user.id).await;
    let member = app.insert_tenant_project(other.id).await;
    let guest = app.insert_tenant_project(other.id).await;
    let owned_private = insert_extra_project(&app, owned.tenant_id).await;
    let member_private = insert_extra_project(&app, member.tenant_id).await;
    let guest_unlisted = insert_extra_project(&app, guest.tenant_id).await;
    let former_inbox = insert_extra_project(&app, member.tenant_id).await;
    for id in [owned_private, member_private] {
        set_project_membership(&app, id, None).await;
    }
    set_project_membership(&app, former_inbox, Some(user.id)).await;
    ensure_tenant_member_for_project(&app.state.db, member.project_id, user.id).await;
    name_member(&app, guest.project_id, user.id).await;
    name_member(&app, former_inbox, user.id).await;

    for id in [
        owned.project_id,
        owned_private,
        member.project_id,
        member_private,
        guest.project_id,
        guest_unlisted,
        former_inbox,
    ] {
        review(&app.state.db, id, user.id, 1)
            .await
            .insert(&app.state.db)
            .await
            .unwrap();
    }
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let expected = HashSet::from([
        owned.project_id,
        owned_private,
        member.project_id,
        guest.project_id,
        former_inbox,
    ]);
    let res = app.get_with_session(PATH).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(listed_projects(&json_body(res).await), expected);

    let (device, _) = service::desktop_auth::create_device_token(
        &app.state.db,
        &app.state.settings.personal_token_secret,
        user.id,
        "test".into(),
        Utc::now(),
    )
    .await
    .unwrap();
    assert_eq!(listed_projects(&listing(&app, &device, "").await), expected);

    let pat = app
        .insert_pat_in_tenants(
            user.id,
            &[owned.tenant_id, member.tenant_id],
            vec![Scope::ReadReview],
            None,
        )
        .await;
    assert_eq!(
        listed_projects(&listing(&app, &pat, "").await),
        HashSet::from([
            owned.project_id,
            owned_private,
            member.project_id,
            former_inbox
        ])
    );
    let findings_path = format!(
        "/v1/tenants/{}/projects/{}/review-findings?pr=1",
        member.tenant_id, member.project_id
    );
    assert_eq!(
        app.get_with_bearer(&findings_path, &pat).await.status(),
        StatusCode::OK
    );
    let project_pat = app
        .insert_pat(
            user.id,
            owned.tenant_id,
            vec![Scope::ReadReview],
            Some(vec![owned.project_id]),
        )
        .await;
    assert_eq!(
        listed_projects(&listing(&app, &project_pat, "").await),
        HashSet::from([owned.project_id])
    );
    for query in [
        format!("?tenant_id={}", guest.tenant_id),
        format!("?project_id={member_private}"),
        format!("?tenant_id={}", Uuid::new_v4()),
    ] {
        assert_eq!(listing(&app, &pat, &query).await["total"], 0);
    }

    tenant_members::Entity::delete_many()
        .filter(tenant_members::Column::TenantId.eq(member.tenant_id))
        .filter(tenant_members::Column::UserId.eq(user.id))
        .exec(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        listed_projects(&listing(&app, &pat, "").await),
        HashSet::from([owned.project_id, owned_private])
    );
    assert_eq!(
        listed_projects(&listing(&app, &device, "").await),
        HashSet::from([owned.project_id, owned_private, guest.project_id])
    );

    let task_pat = app
        .insert_pat(user.id, owned.tenant_id, vec![Scope::ReadTask], None)
        .await;
    let denied = app.get_with_bearer(PATH, &task_pat).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(json_body(denied).await["message"], "forbidden");
}

#[tokio::test]
async fn cross_tenant_reviews_rechecks_tenant_2fa() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let first = app.insert_tenant_project(user.id).await;
    let second = app.insert_tenant_project(user.id).await;
    for project in [&first, &second] {
        review(&app.state.db, project.project_id, user.id, 1)
            .await
            .insert(&app.state.db)
            .await
            .unwrap();
    }
    let pat = app
        .insert_pat_in_tenants(
            user.id,
            &[first.tenant_id, second.tenant_id],
            vec![Scope::ReadReview],
            None,
        )
        .await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let response = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/bots", second.tenant_id),
            json!({"username": "review-bot", "role": "Member"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let bot = Uuid::parse_str(json_body(response).await["id"].as_str().unwrap()).unwrap();
    let bot_pat = app
        .insert_pat(bot, second.tenant_id, vec![Scope::ReadReview], None)
        .await;
    let mut tenant: tenants::ActiveModel = tenants::Entity::find_by_id(second.tenant_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    tenant.require_2fa = Set(true);
    tenant.update(&app.state.db).await.unwrap();

    assert_eq!(
        listed_projects(&listing(&app, &pat, "").await),
        HashSet::from([first.project_id])
    );
    assert_eq!(
        listed_projects(&listing(&app, &bot_pat, "").await),
        HashSet::from([second.project_id])
    );
    crate::common::insert_passkey(&app.state.db, user.id).await;
    assert_eq!(
        listed_projects(&listing(&app, &pat, "").await),
        HashSet::from([first.project_id, second.project_id])
    );
}

#[tokio::test]
async fn cross_tenant_reviews_filters_current_repository_and_pages_aggregates() {
    let app = TestApp::new().await;
    let user = app.insert_user_default().await;
    let tp = app.insert_tenant_project(user.id).await;
    let pat = app
        .insert_pat(user.id, tp.tenant_id, vec![Scope::ReadReview], None)
        .await;
    let db = &app.state.db;
    crate::common::insert_github_integration(
        db,
        tp.project_id,
        crate::common::unique_installation_id(),
        "acme",
        "current",
        user.id,
    )
    .await;

    let now = Utc::now();
    let mut rounds = Vec::new();
    for pr in 1..=205 {
        let repo = ["github", "https://github.com", "acme", "current"];
        let mut row = review_in(db, tp.project_id, user.id, repo, pr).await;
        row.created_at = Set(now.into());
        if pr == 1 {
            row.carried_by = Set(Some(user.id));
        }
        rounds.push(row);
    }
    let carried_id = *rounds[0].id.as_ref();
    let old_repo = ["github", "https://github.com", "acme", "old"];
    rounds.push(review_in(db, tp.project_id, user.id, old_repo, 206).await);
    reviews::Entity::insert_many(rounds).exec(db).await.unwrap();
    review_findings::ActiveModel {
        id: Set(Uuid::new_v4()),
        review_id: Set(carried_id),
        severity: Set(FindingSeverity::High),
        state: Set(FindingState::Fixed),
        title: Set("塞ぐ指摘".into()),
        body: Set("本文".into()),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    // ラウンドが指す PR 行（review_in が作った）に、webhook が入れる状態と作者を書く
    for (repo, state, author) in [
        (
            "current",
            forge_pull_requests::PullRequestState::Open,
            "Alice",
        ),
        ("old", forge_pull_requests::PullRequestState::Closed, ""),
    ] {
        let id = crate::common::review_pull_request(
            db,
            tp.project_id,
            "github",
            "https://github.com",
            "acme",
            repo,
            1,
        )
        .await;
        forge_pull_requests::ActiveModel {
            id: Set(id),
            state: Set(state),
            author_handle: Set(author.into()),
            ..Default::default()
        }
        .update(db)
        .await
        .unwrap();
    }

    let default = listing(&app, &pat, "").await;
    assert_eq!(default["total"], 205);
    assert_eq!(default["pull_requests"].as_array().unwrap().len(), 50);
    assert_eq!(default["pull_requests"][0]["pr_number"], 205);
    assert_eq!(default["pull_requests"][0]["latest_head_sha"], HEAD);
    assert_eq!(
        listing(&app, &pat, "?offset=50").await["pull_requests"][0]["pr_number"],
        155
    );
    let max = listing(&app, &pat, "?limit=205").await;
    assert_eq!(max["pull_requests"].as_array().unwrap().len(), 200);
    assert_eq!(
        listing(&app, &pat, "?offset=200").await["pull_requests"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(
        listing(&app, &pat, "?limit=0").await["pull_requests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        listing(&app, &pat, "?offset=18446744073709551615").await["pull_requests"],
        json!([])
    );
    assert_eq!(
        listing(&app, &pat, "?state=unknown&unresolved=false").await["total"],
        204
    );

    let found = listing(
        &app,
        &pat,
        &format!(
            "?state=open,unknown&author=%20aLiCe%20&unresolved=true&tenant_id={}&project_id={}",
            tp.tenant_id, tp.project_id
        ),
    )
    .await;
    assert_eq!(found["total"], 1);
    let row = &found["pull_requests"][0];
    assert_eq!(row["pr_number"], 1);
    assert_eq!(row["rounds"], 0);
    assert_eq!(row["last_reviewed_at"], Value::Null);
    assert_eq!(row["latest_head_sha"], Value::Null);
    assert_eq!(row["unresolved"], 1);
    assert_eq!(row["blocking"], 1);
    assert_eq!(row["unresolved_fixed"], 1);
    assert_eq!(row["blocking_fixed"], 1);
    assert_eq!(row["state"], "open");
    assert_eq!(row["html_url"], Value::Null);

    let project_path = format!(
        "/v1/tenants/{}/projects/{}/reviews/pull-requests",
        tp.tenant_id, tp.project_id
    );
    let response = app.get_with_bearer(&project_path, &pat).await;
    assert_eq!(response.status(), StatusCode::OK);
    let single_project = json_body(response).await;
    let mut cross_tenant = row.as_object().unwrap().clone();
    for field in ["tenant", "project", "latest_head_sha"] {
        cross_tenant.remove(field);
    }
    assert_eq!(
        single_project.as_array().unwrap().last(),
        Some(&Value::Object(cross_tenant))
    );

    let response = app
        .get_with_bearer(&format!("{PATH}?state=bogus"), &pat)
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        json_body(response).await["message"],
        "state に未知の値があります（受け取った値: bogus）"
    );
}
