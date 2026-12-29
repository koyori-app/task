use crate::common::{TestApp, TestTenantProject, TestUser, ensure_tenant_member_for_project};
use axum::http::StatusCode;
use entity::{scopes::Scope, tenants};
use reqwest::multipart::{Form, Part};
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use uuid::Uuid;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG: &[u8] = b"\xff\xd8\xff";

async fn upload_icon(app: &TestApp, id: Uuid, bytes: &[u8]) -> reqwest::Response {
    app.session_client()
        .post(format!("{}/v1/tenants/{id}/icon", app.base_url))
        .multipart(icon_form(bytes))
        .send()
        .await
        .unwrap()
}

fn icon_form(bytes: &[u8]) -> Form {
    Form::new().part("file", Part::bytes(bytes.to_vec()).file_name("icon.png"))
}

async fn icon_url(response: reqwest::Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    let tenant: serde_json::Value = response.json().await.unwrap();
    assert!(tenant["icon_emoji"].is_null());
    tenant["icon_url"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn tenant_icon_is_public_and_replaced_objects_are_deleted() {
    let (app, _owner, tp) = app_with_fox_tenant().await;
    let client = reqwest::Client::new();
    let first = icon_url(upload_icon(&app, tp.tenant_id, PNG).await).await;
    let response = client.get(&first).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(response.bytes().await.unwrap().as_ref(), PNG);
    let second = icon_url(upload_icon(&app, tp.tenant_id, JPEG).await).await;
    assert_ne!(first, second);
    assert_eq!(
        client.get(first).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let response = client.get(second).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/jpeg");
    assert_eq!(response.bytes().await.unwrap().as_ref(), JPEG);
}

#[tokio::test]
async fn tenant_icon_rejects_missing_unsupported_and_oversize_images() {
    let (app, _, tp) = app_with_fox_tenant().await;
    let url = format!("{}/v1/tenants/{}/icon", app.base_url, tp.tenant_id);
    let missing = app
        .session_client()
        .post(&url)
        .multipart(Form::new().text("other", "missing"));
    assert_eq!(
        missing.send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    for bytes in [
        b"".as_slice(),
        b"not png",
        b"GIF89a",
        b"RIFF\x00\x00\x00\x00WEBP",
    ] {
        assert_eq!(
            upload_icon(&app, tp.tenant_id, bytes).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    let mut limit = PNG.to_vec();
    limit.resize(2 * 1024 * 1024, 0);
    let current = icon_url(upload_icon(&app, tp.tenant_id, &limit).await).await;
    limit.push(0);
    assert_eq!(
        upload_icon(&app, tp.tenant_id, &limit).await.status(),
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
    let response = app
        .get_with_session(&format!("/v1/tenants/{}", tp.tenant_id))
        .await;
    let tenant: serde_json::Value = response.json().await.unwrap();
    assert_eq!(tenant["icon_url"], current);
}

#[tokio::test]
async fn tenant_icon_requires_the_same_auth_as_tenant_settings() {
    let (mut app, owner, tp) = app_with_fox_tenant().await;
    let id = tp.tenant_id;
    let path = format!("/v1/tenants/{id}");
    let put = format!("{}{path}", app.base_url);
    let post = format!("{put}/icon");
    let pat = app
        .insert_pat(owner.id, id, vec![Scope::WriteTenant], None)
        .await;
    let client = reqwest::Client::new();
    for token in [None, Some(pat)] {
        let mut put_req = client
            .put(&put)
            .json(&serde_json::json!({ "name": "Denied" }));
        let mut post_req = client.post(&post).multipart(icon_form(PNG));
        let expected = if let Some(token) = token {
            put_req = put_req.bearer_auth(&token);
            post_req = post_req.bearer_auth(&token);
            StatusCode::FORBIDDEN
        } else {
            StatusCode::UNAUTHORIZED
        };
        assert_eq!(put_req.send().await.unwrap().status(), expected);
        assert_eq!(post_req.send().await.unwrap().status(), expected);
    }

    let member = app.insert_user_default().await;
    ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    assert_eq!(
        upload_icon(&app, id, PNG).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.put_json_with_session(&path, serde_json::json!({ "name": "Denied" }))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    tenants::ActiveModel {
        id: Set(id),
        require_2fa: Set(true),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .unwrap();
    let put = app
        .put_json_with_session(&path, serde_json::json!({ "name": "Denied" }))
        .await;
    let post = upload_icon(&app, id, PNG).await;
    assert_eq!(put.status(), StatusCode::FORBIDDEN);
    assert_eq!(post.status(), put.status());
    assert_eq!(post.text().await.unwrap(), put.text().await.unwrap());
}

#[tokio::test]
async fn tenant_icon_update_and_delete_only_clean_up_owned_keys() {
    let (mut app, owner, tp) = app_with_fox_tenant().await;
    let path = format!("/v1/tenants/{}", tp.tenant_id);
    let other = app.insert_tenant_project(owner.id).await;
    let other_url = icon_url(upload_icon(&app, other.tenant_id, PNG).await).await;
    let first = icon_url(upload_icon(&app, tp.tenant_id, PNG).await).await;
    let public = reqwest::Client::new();

    for changes in [
        serde_json::json!({ "name": "Renamed" }),
        serde_json::json!({ "icon_url": first }),
    ] {
        assert_eq!(
            icon_url(app.put_json_with_session(&path, changes).await).await,
            first
        );
        assert_eq!(
            public.get(&first).send().await.unwrap().status(),
            StatusCode::OK
        );
    }
    let response = app
        .put_json_with_session(
            &path,
            serde_json::json!({
                "icon_url": "", "icon_emoji": "🐱"
            }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let tenant: serde_json::Value = response.json().await.unwrap();
    assert_eq!(tenant["icon_url"], serde_json::Value::Null);
    assert_eq!(tenant["icon_emoji"], "🐱");
    assert_eq!(
        public.get(first).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let own = icon_url(upload_icon(&app, tp.tenant_id, JPEG).await).await;
    // URL が別テナントの管理対象を指していても、そのテナントだけがキーを持つ。
    assert_eq!(
        icon_url(
            app.put_json_with_session(&path, serde_json::json!({ "icon_url": other_url }))
                .await
        )
        .await,
        other_url
    );
    assert_eq!(
        public.get(own).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.delete_with_session(&path).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        public.get(&other_url).send().await.unwrap().status(),
        StatusCode::OK
    );

    let own = app.insert_tenant_project(owner.id).await;
    let own_url = icon_url(upload_icon(&app, own.tenant_id, PNG).await).await;
    assert_eq!(
        app.delete_with_session(&format!("/v1/tenants/{}", own.tenant_id))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        public.get(own_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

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
    assert_eq!(
        public.get(other_url).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn concurrent_tenant_icon_uploads_keep_only_the_final_object() {
    let (app, _, tp) = app_with_fox_tenant().await;
    let id = tp.tenant_id;
    let (png, jpeg) = tokio::join!(upload_icon(&app, id, PNG), upload_icon(&app, id, JPEG));
    let png = icon_url(png).await;
    let jpeg = icon_url(jpeg).await;
    assert_ne!(png, jpeg);
    let current = icon_url(app.get_with_session(&format!("/v1/tenants/{id}")).await).await;
    assert!(current == png || current == jpeg);
    let client = reqwest::Client::new();
    for url in [png, jpeg] {
        let status = client.get(&url).send().await.unwrap().status();
        assert_eq!(
            status,
            if url == current {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            }
        );
    }
    let key = current.rsplit('/').next().unwrap();
    let avatar = key.replacen("tenant-icon-", "avatar-", 1);
    assert_eq!(
        client
            .get(format!("{}/v1/tenant-icons/{avatar}", app.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn updated_tenant_emoji_is_returned_in_the_tenant_list() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;
    let response = app
        .put_json_with_session(
            &format!("/v1/tenants/{}", tp.tenant_id),
            serde_json::json!({ "icon_emoji": "🦊" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = app.get_with_session("/v1/tenants").await;
    assert_eq!(response.status(), StatusCode::OK);
    let tenants: Vec<serde_json::Value> = response.json().await.unwrap();
    let tenant = tenants
        .iter()
        .find(|tenant| tenant["id"] == tp.tenant_id.to_string())
        .unwrap();
    assert_eq!(tenant["icon_emoji"], "🦊");
    assert_eq!(tenant["membership"], "Owner");
}

/// 一覧から対象のテナントの `icon_emoji` を読む。
async fn tenant_emoji_in_list(app: &TestApp, tenant_id: Uuid) -> serde_json::Value {
    let response = app.get_with_session("/v1/tenants").await;
    assert_eq!(response.status(), StatusCode::OK);
    let tenants: Vec<serde_json::Value> = response.json().await.unwrap();
    tenants
        .iter()
        .find(|tenant| tenant["id"] == tenant_id.to_string())
        .expect("tenant is listed")["icon_emoji"]
        .clone()
}

/// オーナーでログインし、絵文字 🦊 を持つテナントを用意する。
async fn app_with_fox_tenant() -> (TestApp, TestUser, TestTenantProject) {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;
    let response = app
        .put_json_with_session(
            &format!("/v1/tenants/{}", tp.tenant_id),
            serde_json::json!({ "icon_emoji": "🦊" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    (app, owner, tp)
}

#[tokio::test]
async fn clear_icon_emoji_removes_the_tenant_emoji() {
    let (app, _owner, tp) = app_with_fox_tenant().await;
    let response = app
        .put_json_with_session(
            &format!("/v1/tenants/{}", tp.tenant_id),
            serde_json::json!({ "clear_icon_emoji": true }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["icon_emoji"], serde_json::Value::Null);
    assert_eq!(
        tenant_emoji_in_list(&app, tp.tenant_id).await,
        serde_json::Value::Null
    );
}

/// `clear_icon_emoji: true` は同じ要求の `icon_emoji` より優先する。
#[tokio::test]
async fn clear_icon_emoji_wins_over_icon_emoji() {
    let (app, _owner, tp) = app_with_fox_tenant().await;
    let response = app
        .put_json_with_session(
            &format!("/v1/tenants/{}", tp.tenant_id),
            serde_json::json!({ "icon_emoji": "🐱", "clear_icon_emoji": true }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        tenant_emoji_in_list(&app, tp.tenant_id).await,
        serde_json::Value::Null
    );
}

/// 対照: `clear_icon_emoji` を省いた更新は絵文字に触れない。
#[tokio::test]
async fn update_without_clear_keeps_the_tenant_emoji() {
    let (app, _owner, tp) = app_with_fox_tenant().await;
    let response = app
        .put_json_with_session(
            &format!("/v1/tenants/{}", tp.tenant_id),
            serde_json::json!({ "name": "Renamed" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["name"], "Renamed");
    assert_eq!(tenant_emoji_in_list(&app, tp.tenant_id).await, "🦊");
}

/// 拒否: オーナーでないメンバーは絵文字を外せない。
#[tokio::test]
async fn non_owner_cannot_clear_the_tenant_emoji() {
    let (mut app, owner, tp) = app_with_fox_tenant().await;
    let member = app.insert_user_default().await;
    ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;

    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    let response = app
        .put_json_with_session(
            &format!("/v1/tenants/{}", tp.tenant_id),
            serde_json::json!({ "clear_icon_emoji": true }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    assert_eq!(tenant_emoji_in_list(&app, tp.tenant_id).await, "🦊");
}

/// `POST /v1/tenants` が `display_id` 重複で 409 Conflict を返すこと。
///
/// この回帰テストは #336 で OpenAPI に 409 を宣言する前提となる
/// 実行時契約を固定する。`CrudErrors` に 409 が無くても実行時は 409 が
/// 返っていたが、 spec に明示されない状態ではフロントが生ステータス比較に
/// 頼るしかなく、契約が型システムで追跡できなかった。
#[tokio::test]
async fn create_tenant_duplicate_display_id_returns_409() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;

    let display_id = format!("dup-{}", &Uuid::new_v4().to_string()[..8]);
    let body = serde_json::json!({
        "display_id": display_id,
        "name": "first tenant",
        "description": "",
        "icon_url": "",
    });

    // 1 件目は 201 で作成される
    let first = app
        .post_json_with_session("/v1/tenants", body.clone())
        .await;
    assert_eq!(
        first.status(),
        StatusCode::CREATED,
        "first create should succeed"
    );

    // 2 件目は display_id 重複で 409
    let second = app.post_json_with_session("/v1/tenants", body).await;
    assert_eq!(
        second.status(),
        StatusCode::CONFLICT,
        "duplicate display_id must return 409 Conflict"
    );

    app.cleanup_user(owner.id).await;
}

/// 画像の無いテナントの `icon_url` は空文字ではなく null。空文字を送っても null のまま
#[tokio::test]
async fn tenant_without_icon_has_null_icon_url() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;

    let display_id = format!("noicon-{}", &Uuid::new_v4().to_string()[..8]);
    let created = app
        .post_json_with_session(
            "/v1/tenants",
            serde_json::json!({
                "display_id": display_id, "name": "no icon", "description": "", "icon_url": ""
            }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: serde_json::Value = created.json().await.unwrap();
    assert_eq!(created["icon_url"], serde_json::Value::Null);
    let id = created["id"].as_str().unwrap().to_owned();

    let list: serde_json::Value = app
        .get_with_session("/v1/tenants")
        .await
        .json()
        .await
        .unwrap();
    let listed = list
        .as_array()
        .or_else(|| list["items"].as_array())
        .unwrap()
        .iter()
        .find(|t| t["id"] == id.as_str())
        .expect("listed");
    assert_eq!(listed["icon_url"], serde_json::Value::Null);

    let updated = app
        .put_json_with_session(
            &format!("/v1/tenants/{id}"),
            serde_json::json!({ "icon_url": "" }),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated: serde_json::Value = updated.json().await.unwrap();
    assert_eq!(updated["icon_url"], serde_json::Value::Null);

    app.cleanup_user(owner.id).await;
}

/// テナントが消え、監査ログ `tenant.delete` は 1 行だけで、そのテナントだけに結び付いた PAT は
/// 取り消されている（やり直しても二重にならない）
pub(crate) async fn assert_tenant_deleted_once(app: &TestApp, tenant_id: Uuid, token_owner: Uuid) {
    use entity::{audit_logs, personal_tokens};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    assert!(
        tenants::Entity::find_by_id(tenant_id)
            .one(&app.state.db)
            .await
            .expect("find tenant")
            .is_none()
    );
    let logs = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("tenant.delete"))
        .filter(audit_logs::Column::ResourceId.eq(tenant_id.to_string()))
        .all(&app.state.db)
        .await
        .expect("find audit logs");
    assert_eq!(logs.len(), 1, "監査ログは 1 行だけ");
    let tokens = personal_tokens::Entity::find()
        .filter(personal_tokens::Column::UserId.eq(token_owner))
        .all(&app.state.db)
        .await
        .expect("find tokens");
    assert_eq!(tokens.len(), 1);
    assert!(tokens[0].revoked, "束縛が尽きた PAT は取り消す");
}

/// オーナーによるテナントの削除も、タスクを保存中の相手に譲り、相手の保存を失敗させない（TASK-784）
#[tokio::test]
async fn deleting_a_tenant_yields_to_a_task_being_saved() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.insert_pat(owner.id, tp.tenant_id, vec![Scope::Api], None)
        .await;
    let task_id =
        crate::admin_tenants_integration::insert_task(&app, tp.project_id, owner.id, "保存中")
            .await;

    crate::projects_integration::delete_while_a_task_is_saved(
        &app,
        &format!("/v1/tenants/{}", tp.tenant_id),
        tp.project_id,
        task_id,
        owner.id,
    )
    .await;
    assert_tenant_deleted_once(&app, tp.tenant_id, owner.id).await;
    app.cleanup_user(owner.id).await;
}

/// 名前は 255 文字、説明は 10,000 文字まで。修正前は上限が無く、超えても通る。
#[tokio::test]
async fn tenant_name_and_description_are_limited() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;

    for (name, description, accepted) in [
        (256, 0, false),
        (1, 10_001, false),
        (255, 0, true),
        (1, 10_000, true),
    ] {
        let mut body = serde_json::json!({
            "name": "あ".repeat(name),
            "description": "あ".repeat(description),
        });
        let updated = app
            .put_json_with_session(&format!("/v1/tenants/{}", tp.tenant_id), body.clone())
            .await;
        body["display_id"] = format!("limit-{}", Uuid::new_v4()).into();
        let created = app.post_json_with_session("/v1/tenants", body).await;
        let (create, update) = if accepted {
            (StatusCode::CREATED, StatusCode::OK)
        } else {
            (StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST)
        };
        assert_eq!(created.status(), create, "作成 {name}/{description}");
        assert_eq!(updated.status(), update, "更新 {name}/{description}");
    }
}
