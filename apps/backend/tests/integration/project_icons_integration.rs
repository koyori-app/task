use crate::common::{TestApp, TestTenantProject, TestUser, ensure_tenant_member_for_project};
use axum::http::StatusCode;
use entity::scopes::Scope;
use reqwest::multipart::{Form, Part};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG: &[u8] = b"\xff\xd8\xff";

fn project_path(tp: &TestTenantProject) -> String {
    format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id)
}

fn icon_form(bytes: &[u8]) -> Form {
    Form::new().part("file", Part::bytes(bytes.to_vec()).file_name("icon.png"))
}

async fn upload_icon(app: &TestApp, tp: &TestTenantProject, bytes: &[u8]) -> reqwest::Response {
    app.session_client()
        .post(format!("{}{}/icon", app.base_url, project_path(tp)))
        .multipart(icon_form(bytes))
        .send()
        .await
        .unwrap()
}

async fn icon_url(response: reqwest::Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    let project: serde_json::Value = response.json().await.unwrap();
    assert!(project["icon_emoji"].is_null());
    project["icon_url"].as_str().unwrap().to_owned()
}

async fn status(url: &str) -> StatusCode {
    reqwest::Client::new()
        .get(url)
        .send()
        .await
        .unwrap()
        .status()
}

/// テナントのオーナーでログインし、絵文字を付けたプロジェクトを用意する。
async fn app_with_project() -> (TestApp, TestUser, TestTenantProject) {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;
    let response = app
        .put_json_with_session(
            &project_path(&tp),
            serde_json::json!({ "icon_emoji": "🦊" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    (app, owner, tp)
}

#[tokio::test]
async fn project_icon_is_public_and_replaced_objects_are_deleted() {
    let (app, _, tp) = app_with_project().await;
    let first = icon_url(upload_icon(&app, &tp, PNG).await).await;
    assert!(first.contains("/v1/project-icons/project-icon-"), "{first}");
    let response = reqwest::Client::new().get(&first).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.bytes().await.unwrap().as_ref(), PNG);

    let second = icon_url(upload_icon(&app, &tp, JPEG).await).await;
    assert_ne!(first, second);
    assert_eq!(status(&first).await, StatusCode::NOT_FOUND);
    let response = reqwest::Client::new().get(&second).send().await.unwrap();
    assert_eq!(response.headers()["content-type"], "image/jpeg");
    assert_eq!(response.bytes().await.unwrap().as_ref(), JPEG);

    // 一覧（サイドバー）にも画像の URL が載る
    let list: serde_json::Value = app
        .get_with_session(&format!("/v1/tenants/{}/projects", tp.tenant_id))
        .await
        .json()
        .await
        .unwrap();
    let listed = list
        .as_array()
        .unwrap()
        .iter()
        .find(|project| project["id"] == tp.project_id.to_string())
        .unwrap();
    assert_eq!(listed["icon_url"], second);

    // 配信はプロジェクトの形式のキーだけ。テナントアイコンの形式は 404
    let key = second.rsplit('/').next().unwrap();
    let tenant_key = key.replacen("project-icon-", "tenant-icon-", 1);
    assert_eq!(
        status(&format!("{}/v1/project-icons/{tenant_key}", app.base_url)).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn project_icon_rejects_missing_unsupported_and_oversize_images() {
    let (app, _, tp) = app_with_project().await;
    let url = format!("{}{}/icon", app.base_url, project_path(&tp));
    let missing = app
        .session_client()
        .post(&url)
        .multipart(Form::new().text("other", "missing"));
    assert_eq!(
        missing.send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    for bytes in [b"".as_slice(), b"not png", b"GIF89a"] {
        assert_eq!(
            upload_icon(&app, &tp, bytes).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    let mut limit = PNG.to_vec();
    limit.resize(2 * 1024 * 1024, 0);
    let current = icon_url(upload_icon(&app, &tp, &limit).await).await;
    limit.push(0);
    assert_eq!(
        upload_icon(&app, &tp, &limit).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let over_body = app
        .session_client()
        .post(&url)
        .multipart(icon_form(PNG).text("padding", "x".repeat(2 * 1024 * 1024 + 64 * 1024)));
    assert_eq!(
        over_body.send().await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let project: serde_json::Value = app
        .get_with_session(&project_path(&tp))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(project["icon_url"], current);
}

#[tokio::test]
async fn project_icon_requires_the_same_auth_as_project_settings() {
    let (mut app, owner, tp) = app_with_project().await;
    let post = format!("{}{}/icon", app.base_url, project_path(&tp));
    let client = reqwest::Client::new();

    assert_eq!(
        client
            .post(&post)
            .multipart(icon_form(PNG))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    // 設定の更新と同じく、write:project の PAT なら変えられる
    let read_only = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::ReadProject], None)
        .await;
    let writer = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::WriteProject], None)
        .await;
    for (token, expected) in [(read_only, StatusCode::FORBIDDEN), (writer, StatusCode::OK)] {
        let response = client
            .post(&post)
            .bearer_auth(token)
            .multipart(icon_form(PNG))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }

    // 別のテナントのパスからは見えない
    let other = app.insert_tenant_project(owner.id).await;
    let mismatched = TestTenantProject {
        tenant_id: other.tenant_id,
        project_id: tp.project_id,
    };
    assert_eq!(
        upload_icon(&app, &mismatched, PNG).await.status(),
        StatusCode::NOT_FOUND
    );

    // プロジェクトに入れるだけのテナントのメンバーは、名前と同じく変えられない
    let member = app.insert_user_default().await;
    ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    assert_eq!(
        upload_icon(&app, &tp, PNG).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.put_json_with_session(&project_path(&tp), serde_json::json!({ "name": "Denied" }))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn project_icon_update_and_delete_clean_up_owned_keys() {
    let (app, owner, tp) = app_with_project().await;
    let path = project_path(&tp);
    let first = icon_url(upload_icon(&app, &tp, PNG).await).await;

    // 名前だけの更新や同じ URL の指定では消さない
    for changes in [
        serde_json::json!({ "name": "Renamed" }),
        serde_json::json!({ "icon_url": first }),
        serde_json::json!({ "inherit_tenant_members": true }),
    ] {
        assert_eq!(
            icon_url(app.put_json_with_session(&path, changes).await).await,
            first
        );
        assert_eq!(status(&first).await, StatusCode::OK);
    }
    // 絵文字にして画像を外すと消す
    let response = app
        .put_json_with_session(
            &path,
            serde_json::json!({ "clear_icon_url": true, "icon_emoji": "🐱" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let project: serde_json::Value = response.json().await.unwrap();
    assert!(project["icon_url"].is_null());
    assert_eq!(project["icon_emoji"], "🐱");
    assert_eq!(status(&first).await, StatusCode::NOT_FOUND);

    // 外部の URL に替えても消す
    let second = icon_url(upload_icon(&app, &tp, JPEG).await).await;
    let external = "https://example.com/icon.png";
    assert_eq!(
        icon_url(
            app.put_json_with_session(&path, serde_json::json!({ "icon_url": external }))
                .await
        )
        .await,
        external
    );
    assert_eq!(status(&second).await, StatusCode::NOT_FOUND);

    // プロジェクトの削除で消す
    let third = icon_url(upload_icon(&app, &tp, PNG).await).await;
    assert_eq!(
        app.delete_with_session(&path).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(status(&third).await, StatusCode::NOT_FOUND);

    // テナントの削除（オーナー・システム管理者）で、配下のプロジェクトの画像も消す
    let own = app.insert_tenant_project(owner.id).await;
    let own_url = icon_url(upload_icon(&app, &own, PNG).await).await;
    let other = app.insert_tenant_project(owner.id).await;
    let other_url = icon_url(upload_icon(&app, &other, PNG).await).await;
    assert_eq!(
        app.delete_with_session(&format!("/v1/tenants/{}", own.tenant_id))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(status(&own_url).await, StatusCode::NOT_FOUND);
    assert_eq!(status(&other_url).await, StatusCode::OK);

    let mut app = app;
    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session_no_content(&admin.email, &admin.password)
        .await;
    assert_eq!(
        app.delete_with_session(&format!("/v1/admin/tenants/{}", other.tenant_id))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(status(&other_url).await, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn concurrent_project_icon_uploads_keep_only_the_final_object() {
    let (app, _, tp) = app_with_project().await;
    let (png, jpeg) = tokio::join!(upload_icon(&app, &tp, PNG), upload_icon(&app, &tp, JPEG));
    let png = icon_url(png).await;
    let jpeg = icon_url(jpeg).await;
    assert_ne!(png, jpeg);
    let current = icon_url(app.get_with_session(&project_path(&tp)).await).await;
    assert!(current == png || current == jpeg);
    for url in [png, jpeg] {
        let expected = if url == current {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(status(&url).await, expected);
    }
}
