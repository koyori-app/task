// テストケースの一覧（docs/dev/features/account-settings.md から移した）
// - アップロードで `avatar_url` と `avatar_storage_key` が入ること、認証なしの配信（`Content-Type` / `Cache-Control`）
// - 2 MiB ちょうどは通り超えると 413、画像でない・空のバイト列の 400
// - 再アップロード・`clear_avatar_url`・外部 URL への変更・管理者の利用者削除で旧画像が 404 になること（アバター以外の更新では残る対照込み）
// - アップロードと同時の `PATCH /v1/auth/me` が書き終わりを待って 500 にならないこと、同時の 2 アップロードで残る画像が最後の 1 枚だけのこと
// - COMMIT の失敗では新旧の画像を残し、トランザクションの中の失敗と停止中の利用者では新しい画像を消すこと
// - Bearer 拒否、不正なキー形式・存在しないキーの 404
//
//! アバター画像のアップロード（POST /v1/auth/me/avatar）と配信（GET /v1/avatars/{key}）。

use crate::common::{TestApp, TestUser};
use axum::http::{StatusCode, header};
use entity::scopes::Scope;
use entity::{audit_logs, users};
use reqwest::multipart::{Form, Part};
use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, QueryFilter, Statement};

const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n";
const MAX_BYTES: usize = 2 * 1024 * 1024;

/// 先頭だけ PNG の署名にした指定サイズのバイト列（中身の妥当性は検査しない）。
fn png_of_size(len: usize) -> Vec<u8> {
    let mut bytes = PNG_HEADER.to_vec();
    bytes.resize(len, 0);
    bytes
}

fn avatar_form(bytes: Vec<u8>) -> Form {
    Form::new().part(
        "file",
        Part::bytes(bytes)
            .file_name("avatar.png")
            .mime_str("image/png")
            .expect("mime"),
    )
}

async fn upload(app: &TestApp, bytes: Vec<u8>) -> reqwest::Response {
    app.session_client()
        .post(format!("{}/v1/auth/me/avatar", app.base_url()))
        .multipart(avatar_form(bytes))
        .send()
        .await
        .expect("upload request")
}

async fn login(app: &mut TestApp) -> TestUser {
    let user = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
    user
}

async fn stored_key(app: &TestApp, user: &TestUser) -> Option<String> {
    users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("user row")
        .avatar_storage_key
}

async fn profile_audit_logs(app: &TestApp, user: &TestUser) -> Vec<audit_logs::Model> {
    audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("user.profile.update"))
        .filter(audit_logs::Column::ActorId.eq(Some(user.id)))
        .all(&app.state.db)
        .await
        .expect("query audit logs")
}

/// 認証なし（Cookie を持たないクライアント）で配信 URL を叩く。
async fn get_public(app: &TestApp, key: &str) -> reqwest::Response {
    reqwest::get(format!("{}/v1/avatars/{key}", app.base_url()))
        .await
        .expect("avatar get")
}

#[tokio::test]
async fn upload_sets_self_hosted_url_and_serves_without_auth() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    let res = upload(&app, png_of_size(64)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("body");

    let key = stored_key(&app, &user).await.expect("avatar_storage_key");
    let url = body["avatar_url"].as_str().expect("avatar_url");
    assert_eq!(url, format!("{}/v1/avatars/{key}", app.base_url()));
    assert!(key.starts_with("avatar-") && key.ends_with(".png"), "{key}");

    let served = get_public(&app, &key).await;
    assert_eq!(served.status(), StatusCode::OK);
    assert_eq!(served.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        served.headers()[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(served.headers()[header::CONTENT_DISPOSITION], "inline");
    assert_eq!(
        served.bytes().await.expect("bytes").to_vec(),
        png_of_size(64)
    );

    // update_me と同じ監査ログを残す
    let me = app
        .get_me()
        .await
        .json::<serde_json::Value>()
        .await
        .expect("me");
    assert_eq!(me["avatar_url"], url);

    app.cleanup_user(user.id).await;
}

/// 2 MiB ちょうどは通り、1 バイトでも超えると 413。本文上限の層を越える大きさも 413。
#[tokio::test]
async fn enforces_two_mib_limit() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    let exact = upload(&app, png_of_size(MAX_BYTES)).await;
    assert_eq!(exact.status(), StatusCode::OK, "2 MiB ちょうどは受け付ける");
    let key_after_exact = stored_key(&app, &user).await;

    let over = upload(&app, png_of_size(MAX_BYTES + 1)).await;
    assert_eq!(over.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let far_over = upload(&app, png_of_size(3 * 1024 * 1024)).await;
    assert_eq!(far_over.status(), StatusCode::PAYLOAD_TOO_LARGE);

    assert_eq!(
        stored_key(&app, &user).await,
        key_after_exact,
        "拒否されたアップロードは保存先を変えない"
    );

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn rejects_non_image_bytes() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    // content-type を image/png と偽っても先頭バイトで判定する
    let res = upload(
        &app,
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let empty = upload(&app, Vec::new()).await;
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    assert_eq!(stored_key(&app, &user).await, None);
    assert!(profile_audit_logs(&app, &user).await.is_empty());

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn reupload_removes_previous_object() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    assert_eq!(upload(&app, png_of_size(32)).await.status(), StatusCode::OK);
    let first = stored_key(&app, &user).await.expect("first key");
    assert_eq!(upload(&app, png_of_size(48)).await.status(), StatusCode::OK);
    let second = stored_key(&app, &user).await.expect("second key");

    assert_ne!(first, second);
    assert_eq!(
        get_public(&app, &first).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(get_public(&app, &second).await.status(), StatusCode::OK);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn clearing_or_replacing_with_url_removes_uploaded_object() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    upload(&app, png_of_size(32)).await;
    let key = stored_key(&app, &user).await.expect("key");
    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "clear_avatar_url": true }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(stored_key(&app, &user).await, None);
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::NOT_FOUND);

    upload(&app, png_of_size(32)).await;
    let key = stored_key(&app, &user).await.expect("key");
    let res = app
        .patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "avatar_url": "https://example.com/a.png" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(stored_key(&app, &user).await, None);
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::NOT_FOUND);

    // アバター以外の更新では消さない（対照）
    upload(&app, png_of_size(32)).await;
    let key = stored_key(&app, &user).await.expect("key");
    let res = app
        .patch_json_with_session("/v1/auth/me", serde_json::json!({ "bio": "変更" }))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(stored_key(&app, &user).await.as_deref(), Some(key.as_str()));
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::OK);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn admin_delete_user_removes_uploaded_object() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;
    upload(&app, png_of_size(32)).await;
    let key = stored_key(&app, &user).await.expect("key");

    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session_no_content(&admin.email, &admin.password)
        .await;
    let res = app
        .delete_with_session(&format!("/v1/admin/users/{}", user.id))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::NOT_FOUND);
    let row = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("tombstone row");
    assert_eq!((row.avatar_url, row.avatar_storage_key), (None, None));

    app.cleanup_user(admin.id).await;
}

/// 強制削除は、移行が `table_name = 'users'` で退避したキーには触れない
/// （移行のキーは URL の参照を確かめてから消す決まりで、強制削除はその確認をしない）。
#[tokio::test]
async fn admin_delete_user_leaves_migrated_retired_keys() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;
    upload(&app, png_of_size(32)).await;
    let migrated_key = "migrated-key-that-another-row-points-at";
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "INSERT INTO retired_storage_keys (table_name, row_id, storage_key, url)              VALUES ('users', $1, $2, $3)",
            [
                user.id.into(),
                migrated_key.into(),
                "/v1/avatars/migrated-key-that-another-row-points-at".into(),
            ],
        ))
        .await
        .expect("insert migrated key");

    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session_no_content(&admin.email, &admin.password)
        .await;
    let res = app
        .delete_with_session(&format!("/v1/admin/users/{}", user.id))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    let remaining: Vec<String> = app
        .state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT storage_key FROM retired_storage_keys WHERE table_name = 'users' AND row_id = $1",
            [user.id.into()],
        ))
        .await
        .expect("remaining keys")
        .into_iter()
        .map(|row| row.try_get("", "storage_key").expect("storage_key"))
        .collect();
    assert_eq!(remaining, vec![migrated_key.to_string()]);
    app.cleanup_user(admin.id).await;
}

/// 削除待ちの表に残った、`user` のアバターのキー。
async fn retired_avatar_keys(app: &TestApp, user: &TestUser) -> Vec<String> {
    app.state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT storage_key FROM retired_storage_keys WHERE table_name = 'users_deleted' AND row_id = $1",
            [user.id.into()],
        ))
        .await
        .expect("retired keys")
        .into_iter()
        .map(|row| row.try_get("", "storage_key").expect("storage_key"))
        .collect()
}

/// 画像を消せなかった強制削除は 500 を返してキーを削除待ちに残し、やり直すと画像を消して表から外す。
#[tokio::test]
async fn admin_delete_user_retries_removing_uploaded_object() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;
    let bytes = unique_png();
    upload(&app, bytes.clone()).await;
    let key = stored_key(&app, &user).await.expect("key");
    let [path] = stored_objects(&bytes)
        .try_into()
        .expect("one stored object");

    // 実体を、中身のあるディレクトリに置き換えて消せなくする（NotFound ではない失敗）
    std::fs::remove_file(&path).expect("remove object");
    std::fs::create_dir(&path).expect("create dir");
    std::fs::write(path.join("keep"), b"x").expect("fill dir");

    let admin = app.insert_user(true, false).await;
    app.reset_session_client();
    app.login_session_no_content(&admin.email, &admin.password)
        .await;
    let delete = format!("/v1/admin/users/{}", user.id);
    let res = app.delete_with_session(&delete).await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let row = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("tombstone row");
    assert!(row.is_tombstone());
    assert_eq!((row.avatar_url, row.avatar_storage_key), (None, None));
    assert_eq!(
        retired_avatar_keys(&app, &user).await,
        std::slice::from_ref(&key)
    );

    std::fs::remove_dir_all(&path).expect("remove dir");
    std::fs::write(&path, &bytes).expect("restore object");
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::OK);
    let res = app.delete_with_session(&delete).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::NOT_FOUND);
    assert!(retired_avatar_keys(&app, &user).await.is_empty());

    app.cleanup_user(admin.id).await;
}

/// update_me と同じく PAT では使えない（認証方式の不一致なので 403）。
#[tokio::test]
async fn rejects_personal_access_token() {
    let app = TestApp::new().await;
    let user = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(user.id).await;
    let pat = app
        .insert_pat(user.id, tp.tenant_id, vec![Scope::Api], None)
        .await;

    let res = reqwest::Client::new()
        .post(format!("{}/v1/auth/me/avatar", app.base_url()))
        .bearer_auth(&pat)
        .multipart(avatar_form(png_of_size(32)))
        .send()
        .await
        .expect("upload with bearer");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(stored_key(&app, &user).await, None);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn malformed_key_is_not_found() {
    let app = TestApp::new().await;
    for key in [
        "avatar-0f8fad5b-d9cb-469f-a165-70867728950e.svg",
        "avatar-0F8FAD5B-D9CB-469F-A165-70867728950E.png",
        "0f8fad5b-d9cb-469f-a165-70867728950e",
        "..%2Fsecret.png",
    ] {
        assert_eq!(
            get_public(&app, key).await.status(),
            StatusCode::NOT_FOUND,
            "{key}"
        );
    }
    // 形式は正しいが存在しないキー
    assert_eq!(
        get_public(&app, "avatar-0f8fad5b-d9cb-469f-a165-70867728950e.png")
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn profile_update_waits_for_a_concurrent_avatar_write() {
    use sea_orm::{ActiveModelTrait, QuerySelect, Set, TransactionTrait};

    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    // アップロードが利用者の行をロックして書いている最中を作る
    let holder = app.state.db.begin().await.expect("begin");
    let row = users::Entity::find_by_id(user.id)
        .lock_exclusive()
        .one(&holder)
        .await
        .expect("lock")
        .expect("user row");
    let pid = holder
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DatabaseBackend::Postgres,
            "SELECT pg_backend_pid() AS pid",
        ))
        .await
        .expect("pid")
        .expect("pid row")
        .try_get::<i32>("", "pid")
        .expect("pid value");
    let key = service::avatar::new_avatar_key("png");

    let commit_upload = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let blocked = app.state.db.query_one_raw(sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))) AS blocked",
                    [pid.into()],
                )).await.unwrap().unwrap().try_get::<bool>("", "blocked").unwrap();
                if blocked {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("PATCH waits for the user row");
        let mut active: users::ActiveModel = row.into();
        active.avatar_url = Set(Some(service::avatar::avatar_url(app.base_url(), &key)));
        active.avatar_storage_key = Set(Some(key.clone()));
        active.update(&holder).await.expect("upload write");
        holder.commit().await.expect("commit");
    };
    let (res, ()) = tokio::join!(
        app.patch_json_with_session(
            "/v1/auth/me",
            serde_json::json!({ "avatar_url": "https://example.com/a.png" }),
        ),
        commit_upload,
    );

    assert_eq!(res.status(), StatusCode::OK);
    let row = users::Entity::find_by_id(user.id)
        .one(&app.state.db)
        .await
        .expect("find user")
        .expect("user row");
    assert_eq!(row.avatar_url.as_deref(), Some("https://example.com/a.png"));
    assert_eq!(row.avatar_storage_key, None);

    app.cleanup_user(user.id).await;
}

#[tokio::test]
async fn concurrent_avatar_uploads_keep_only_the_final_object() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    let (a, b) = tokio::join!(upload(&app, png_of_size(32)), upload(&app, png_of_size(64)));
    assert_eq!(a.status(), StatusCode::OK);
    assert_eq!(b.status(), StatusCode::OK);
    let a: serde_json::Value = a.json().await.expect("body a");
    let b: serde_json::Value = b.json().await.expect("body b");
    let key_of = |body: &serde_json::Value| {
        let url = body["avatar_url"].as_str().expect("avatar_url");
        url.rsplit('/').next().expect("key").to_string()
    };
    let (a, b) = (key_of(&a), key_of(&b));
    assert_ne!(a, b);

    let current = stored_key(&app, &user).await.expect("avatar_storage_key");
    assert!(current == a || current == b);
    for key in [a, b] {
        let expected = if key == current {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(get_public(&app, &key).await.status(), expected, "{key}");
    }

    app.cleanup_user(user.id).await;
}

/// アップロードは、update_me と同じ形の監査ログの全部の列（IP と User-Agent を含む）を埋める。
#[tokio::test]
async fn upload_records_the_whole_audit_row() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;

    let res = app
        .session_client()
        .post(format!("{}/v1/auth/me/avatar", app.base_url()))
        .header("x-forwarded-for", "203.0.113.42")
        .header(header::USER_AGENT, "ProfileAuditTest/1.0")
        .multipart(avatar_form(png_of_size(64)))
        .send()
        .await
        .expect("upload request");
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.expect("body");

    let logs = profile_audit_logs(&app, &user).await;
    assert_eq!(logs.len(), 1);
    let log = &logs[0];
    assert_eq!(log.actor_id, Some(user.id));
    assert_eq!(log.actor_type, audit_logs::ActorType::User);
    assert_eq!(log.action, "user.profile.update");
    assert_eq!(log.resource_type, "user");
    assert_eq!(log.resource_id, user.id.to_string());
    assert_eq!(log.tenant_id, None);
    assert_eq!(
        log.metadata,
        Some(serde_json::json!({
            "changed_fields": ["avatar_url"],
            "username": { "before": body["username"], "after": body["username"] },
        }))
    );
    assert_eq!(log.ip_address.as_deref(), Some("203.0.113.42"));
    assert_eq!(log.user_agent.as_deref(), Some("ProfileAuditTest/1.0"));

    app.cleanup_user(user.id).await;
}

/// 他のテストと重ならない中身の PNG。保存先のファイルを中身で探すのに使う。
fn unique_png() -> Vec<u8> {
    [PNG_HEADER, uuid::Uuid::new_v4().as_bytes()].concat()
}

/// ローカルストレージにある、中身が `bytes` と一致するアバターのファイル。
fn stored_objects(bytes: &[u8]) -> Vec<std::path::PathBuf> {
    let dir = std::env::var("LOCAL_UPLOAD_DIR").unwrap_or_else(|_| "./uploads".into());
    std::fs::read_dir(dir)
        .expect("upload dir")
        .map(|entry| entry.expect("dir entry"))
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("avatar-"))
        .map(|entry| entry.path())
        // 並列の試験が消したファイルは読めないので飛ばす
        .filter(|path| std::fs::read(path).is_ok_and(|content| content == bytes))
        .collect()
}

/// `users` の更新を失敗させるトリガーを置いてアップロードし、トリガーを消してから応答を返す。
/// `timing` でトランザクションの中（`TRIGGER … BEFORE`）か COMMIT（遅延制約）かを選ぶ。
async fn upload_with_failing_update(
    app: &TestApp,
    user: &TestUser,
    create: &str,
    timing: &str,
    bytes: Vec<u8>,
) -> reqwest::Response {
    let trigger = format!("fail_avatar_{}", user.id.simple());
    app.state
        .db
        .execute_unprepared(&format!(
            "CREATE FUNCTION {trigger}() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'injected avatar failure'; END $$;
             CREATE {create} {trigger} {timing} FOR EACH ROW
             WHEN (NEW.id = '{}'::uuid) EXECUTE FUNCTION {trigger}();",
            user.id
        ))
        .await
        .expect("create trigger");
    let response = upload(app, bytes).await;
    app.state
        .db
        .execute_unprepared(&format!(
            "DROP TRIGGER {trigger} ON users; DROP FUNCTION {trigger}();"
        ))
        .await
        .expect("drop trigger");
    response
}

/// COMMIT の失敗では、どちらの画像が現用か分からないので新旧どちらも消さない。
#[tokio::test]
async fn commit_failure_keeps_both_objects() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;
    assert_eq!(upload(&app, png_of_size(32)).await.status(), StatusCode::OK);
    let old = stored_key(&app, &user).await.expect("old key");

    let bytes = unique_png();
    let res = upload_with_failing_update(
        &app,
        &user,
        "CONSTRAINT TRIGGER",
        "AFTER UPDATE ON users DEFERRABLE INITIALLY DEFERRED",
        bytes.clone(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let kept = stored_objects(&bytes);
    for path in &kept {
        std::fs::remove_file(path).expect("remove orphan");
    }
    assert_eq!(kept.len(), 1, "新しい画像を消さない");
    assert_eq!(stored_key(&app, &user).await.as_ref(), Some(&old));
    assert_eq!(get_public(&app, &old).await.status(), StatusCode::OK);

    app.cleanup_user(user.id).await;
}

/// トランザクションの中の失敗では、反映されないと分かるので新しい画像を消す。
#[tokio::test]
async fn update_failure_removes_the_new_object() {
    let mut app = TestApp::new().await;
    let user = login(&mut app).await;
    assert_eq!(upload(&app, png_of_size(32)).await.status(), StatusCode::OK);
    let old = stored_key(&app, &user).await.expect("old key");

    let bytes = unique_png();
    let res = upload_with_failing_update(
        &app,
        &user,
        "TRIGGER",
        "BEFORE UPDATE ON users",
        bytes.clone(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(stored_objects(&bytes).is_empty());
    assert_eq!(stored_key(&app, &user).await.as_ref(), Some(&old));
    assert_eq!(get_public(&app, &old).await.status(), StatusCode::OK);

    app.cleanup_user(user.id).await;
}

/// 認証の後に停止・強制削除された利用者には付けない。HTTP では認証で止まるので、service を直接呼ぶ。
#[tokio::test]
async fn suspended_user_cannot_receive_an_avatar() {
    let app = TestApp::new().await;
    let user = app.insert_user(false, true).await;
    let key = service::avatar::new_avatar_key("png");
    let bytes = axum::body::Bytes::from(unique_png());
    let len = bytes.len() as u64;
    app.state
        .storage
        .upload(
            &key,
            Box::pin(futures::stream::iter([Ok(bytes)])),
            Some(len),
            "image/png",
        )
        .await
        .expect("store object");
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::OK);

    let result = service::account::set_avatar(
        &app.state.db,
        app.state.storage.as_ref(),
        user.id,
        service::avatar::avatar_url(app.base_url(), &key),
        key.clone(),
        service::audit::AuditOrigin {
            ip_address: None,
            user_agent: None,
        },
    )
    .await;
    assert!(
        matches!(result, Err(backend::error::AppError::Forbidden)),
        "{result:?}"
    );
    assert_eq!(stored_key(&app, &user).await, None);
    assert_eq!(get_public(&app, &key).await.status(), StatusCode::NOT_FOUND);

    app.cleanup_user(user.id).await;
}

/// 認証の後に強制削除された利用者の行に、`PATCH /v1/auth/me` が名前と画像を書き戻さない。
#[tokio::test]
async fn deleted_user_cannot_update_the_profile() {
    let app = TestApp::new().await;
    let admin = app.insert_user(true, false).await;
    let user = app.insert_user(false, false).await;
    service::admin_users::delete_user(&app.state.db, admin.id, user.id)
        .await
        .expect("delete user");
    let load = async || {
        users::Entity::find_by_id(user.id)
            .one(&app.state.db)
            .await
            .expect("find user")
            .expect("user row")
    };
    let before = load().await;

    let result = service::account::update_profile(
        &app.state.db,
        user.id,
        service::account::ProfileChanges {
            username: Some("restored".into()),
            bio: None,
            avatar_url: Some("https://example.com/avatar.png".into()),
            clear_avatar_url: false,
            developer_mode: None,
            review_auto_approve: None,
            review_auto_request_changes: None,
        },
        service::audit::AuditOrigin {
            ip_address: None,
            user_agent: None,
        },
    )
    .await;
    assert!(
        matches!(result, Err(service::auth::AuthError::Suspended)),
        "{result:?}"
    );
    assert_eq!(load().await, before);

    app.cleanup_user(user.id).await;
    app.cleanup_user(admin.id).await;
}
