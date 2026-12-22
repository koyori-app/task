use crate::common::TestApp;
use axum::http::StatusCode;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use entity::audit_logs;
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use uuid::Uuid;

async fn insert_log(
    app: &TestApp,
    actor_id: Option<Uuid>,
    action: &str,
    resource_type: &str,
    created_at: DateTime<Utc>,
) -> Uuid {
    let id = Uuid::new_v4();
    audit_logs::ActiveModel {
        id: Set(id),
        actor_id: Set(actor_id),
        actor_type: Set(audit_logs::ActorType::User),
        action: Set(action.into()),
        resource_type: Set(resource_type.into()),
        resource_id: Set("x".into()),
        tenant_id: Set(None),
        metadata: Set(None),
        ip_address: Set(None),
        user_agent: Set(None),
        created_at: Set(created_at.into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert audit log");
    id
}

async fn list_ids(app: &TestApp, query: &str) -> Vec<String> {
    let response = app
        .get_with_session(&format!("/v1/admin/audit-logs?{query}"))
        .await;
    assert_eq!(response.status(), StatusCode::OK, "query: {query}");
    let body: serde_json::Value = response.json().await.expect("json body");
    body["logs"]
        .as_array()
        .expect("logs array")
        .iter()
        .map(|l| l["id"].as_str().expect("id").to_owned())
        .collect()
}

fn rfc3339(at: DateTime<Utc>) -> String {
    // `+00:00` の `+` はクエリで空白に読まれるので `Z` で出す
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// 頁の大きさ（2）を越える 5 行を、カーソルで最後まで辿る。新しい順（同じ時刻は ID の降順）に
/// 重複も欠けもなく返り、最後の頁には `next_cursor` が無い。絞り込みは当たる行だけを返す。
#[tokio::test]
async fn admin_pages_and_filters_audit_logs() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    let other = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;

    // ほかの試験やログインの行と混ざらないよう、この試験だけの resource_type で絞る
    let rt = format!("test-{}", Uuid::new_v4());
    let base = DateTime::<Utc>::from_timestamp(Utc::now().timestamp(), 0).expect("timestamp");
    let at = |secs: i64| base - Duration::seconds(secs);

    let mut rows = [
        (
            insert_log(&app, Some(admin.id), "alpha.one", &rt, at(1)).await,
            at(1),
        ),
        (
            insert_log(&app, Some(other.id), "alpha.two", &rt, at(2)).await,
            at(2),
        ),
        (
            insert_log(&app, Some(admin.id), "beta.one", &rt, at(3)).await,
            at(3),
        ),
        (
            insert_log(&app, None, "beta.two", &rt, at(10)).await,
            at(10),
        ),
        (
            insert_log(&app, None, "beta.three", &rt, at(10)).await,
            at(10),
        ),
    ];
    let other_rt = format!("test-{}", Uuid::new_v4());
    let outside = insert_log(&app, Some(admin.id), "alpha.one", &other_rt, at(1)).await;

    rows.sort_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
    let expected: Vec<String> = rows.iter().map(|(id, _)| id.to_string()).collect();

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut path = format!("/v1/admin/audit-logs?resource_type={rt}&limit=2");
        if let Some(c) = &cursor {
            path.push_str(&format!("&cursor={c}"));
        }
        let response = app.get_with_session(&path).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.expect("json body");
        let logs = body["logs"].as_array().expect("logs array");
        assert!(logs.len() <= 2, "page must not exceed the limit");
        seen.extend(
            logs.iter()
                .map(|l| l["id"].as_str().expect("id").to_owned()),
        );
        pages += 1;
        match body.get("next_cursor").and_then(|c| c.as_str()) {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
        assert!(pages < 10, "cursor must terminate");
    }
    assert_eq!(pages, 3);
    assert_eq!(seen, expected);
    assert!(!seen.contains(&outside.to_string()));

    // action は前方一致
    assert_eq!(
        list_ids(&app, &format!("resource_type={rt}&action=alpha")).await,
        expected[0..2]
    );
    // actor_id
    assert_eq!(
        list_ids(&app, &format!("resource_type={rt}&actor_id={}", other.id)).await,
        expected[1..2]
    );
    // from / to は両端を含む
    assert_eq!(
        list_ids(
            &app,
            &format!(
                "resource_type={rt}&from={}&to={}",
                rfc3339(at(3)),
                rfc3339(at(2))
            )
        )
        .await,
        expected[1..3]
    );
    // resource_type が違う行は別の絞り込みでだけ返る
    assert_eq!(
        list_ids(&app, &format!("resource_type={other_rt}")).await,
        vec![outside.to_string()]
    );

    app.cleanup_user(other.id).await;
    app.cleanup_user(admin.id).await;
}

/// 読めない `cursor` と RFC 3339 でない `from` は 400。管理者でなければ 403、未ログインは 401。
#[tokio::test]
async fn audit_logs_rejects_bad_input_and_non_admins() {
    let mut app = TestApp::new().await;

    let unauthenticated = app.get("/v1/admin/audit-logs").await;
    assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

    let user = app.insert_user(false, false).await;
    app.login_session(&user.email, &user.password).await;
    let forbidden = app.get_with_session("/v1/admin/audit-logs").await;
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;

    // 対照: 同じ管理者の素の呼び出しは通る
    let ok = app.get_with_session("/v1/admin/audit-logs").await;
    assert_eq!(ok.status(), StatusCode::OK);

    let bad_cursor = app
        .get_with_session("/v1/admin/audit-logs?cursor=not-a-cursor")
        .await;
    assert_eq!(bad_cursor.status(), StatusCode::BAD_REQUEST);
    let bad_from = app
        .get_with_session("/v1/admin/audit-logs?from=yesterday")
        .await;
    assert_eq!(bad_from.status(), StatusCode::BAD_REQUEST);

    app.cleanup_user(user.id).await;
    app.cleanup_user(admin.id).await;
}

/// `action` の前方一致は `%` `_` `\` をワイルドカードやエスケープとして解釈しない。
#[tokio::test]
async fn admin_action_prefix_is_literal() {
    let mut app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session(&admin.email, &admin.password).await;

    let rt = format!("test-{}", Uuid::new_v4());
    let base = DateTime::<Utc>::from_timestamp(Utc::now().timestamp(), 0).expect("timestamp");
    let at = |secs: i64| base - Duration::seconds(secs);

    let underscore = insert_log(&app, Some(admin.id), "member_role", &rt, at(1)).await;
    let percent = insert_log(&app, Some(admin.id), "member%role", &rt, at(2)).await;
    let backslash = insert_log(&app, Some(admin.id), r"member\role", &rt, at(3)).await;
    let plain = insert_log(&app, Some(admin.id), "memberXrole", &rt, at(4)).await;

    assert_eq!(
        list_ids(&app, &format!("resource_type={rt}&action=member_")).await,
        vec![underscore.to_string()]
    );
    assert_eq!(
        list_ids(&app, &format!("resource_type={rt}&action=member%25")).await,
        vec![percent.to_string()]
    );
    assert_eq!(
        list_ids(&app, &format!("resource_type={rt}&action=member%5C")).await,
        vec![backslash.to_string()]
    );

    let expected_all = vec![
        underscore.to_string(),
        percent.to_string(),
        backslash.to_string(),
        plain.to_string(),
    ];
    let omitted = list_ids(&app, &format!("resource_type={rt}")).await;
    let empty = list_ids(&app, &format!("resource_type={rt}&action=")).await;
    assert_eq!(omitted, expected_all);
    assert_eq!(empty, omitted);

    app.cleanup_user(admin.id).await;
}
