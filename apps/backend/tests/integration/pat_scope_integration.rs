// テストケースの一覧と置き場所（docs/dev/design/personal-access-tokens-authz.md から移した）:
// - `ScopeList::has_scope`: `api` は全スコープを通過、不足スコープは 403（entity::scopes の tests とこのファイル）
// - `ScopeList::has_scope`: `read_api` は read の全スコープを通過し、write は通過しない（両向きを固定）
//   （entity::scopes の tests）
// - `ScopeList::has_scope`: `write:<資源>` は同じ資源の `read:<資源>` を通過し、逆向きは通過しない。
//   対はスコープ名から導いて全件を回す（entity::scopes の tests）
// - `require_scope`: Session は常に OK、PAT は不足で 403（このファイル）
// - PAT が別テナントの path を呼ぶと 403（drive_file_content_integration.rs）
// - `allowed_project_ids` 外の project は 403、`NULL` ならテナント内任意 project は OK（このファイル）
// - 失効 / 期限切れ / ハッシュ不一致は 401（personal_token_identity_integration.rs と
//   pat_tenant_membership_integration.rs）
// - PAT 作成: 他人の `tenant_id` は 403（personal_tokens_create_auth_integration.rs）
// - Device Token は desktop_auth_integration.rs の冒頭に書く
use crate::common::TestApp;
use axum::http::StatusCode;
use entity::projects;
use entity::scopes::Scope;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection};
use uuid::Uuid;

/// PAT のスコープ判定（`api` / `read_api` / 動詞ごとのスコープ）の固定。
///
/// ここで固定する契約（docs/dev/design/personal-access-tokens-authz.md の含意の規則）:
/// 1. `api` は tenant 層の口（テナント取得 = `read:tenant`）も project 層の読み書きも通る
/// 2. `read_api` は読みの口だけ通り、書き込みの口（プロジェクト作成 = `write:project`）は 403
/// 3. `read:tenant` だけの鍵は tenant 層の読みを通り、project 層の口は 403
/// 4. 旧 `admin:project` を展開した project 層の write:* は、tenant 層の口を通らない
/// 5. `allowed_project_ids` 束縛は `api` でも効く（束縛外とテナント全体の口は 403）
async fn insert_second_project(db: &DatabaseConnection, tenant_id: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    let suffix = &id.to_string()[..8];
    projects::ActiveModel {
        id: Set(id),
        name: Set("scope-other".into()),
        description: Set(String::new()),
        tenant_id: Set(tenant_id),
        icon_emoji: Set(None),
        icon_url: Set(None),
        icon_storage_key: Set(None),
        // テナントごとに一意なキー。project key 制約 ^[A-Z][A-Z0-9]{1,9}$ を満たす
        key: Set(format!("S{}", suffix.to_uppercase())),
        personal_owner_id: Set(None),
        inherit_tenant_members: Set(true),
        default_status_id: Set(None),
        default_done_status_id: Set(None),
        is_public: Set(false),
        public_attachments: Set(false),
        public_reviews: Set(false),
        auto_progress_on_done: Set(false),
    }
    .insert(db)
    .await
    .expect("insert second project");
    id
}

fn new_project_body() -> serde_json::Value {
    serde_json::json!({
        "name": "scope-check",
        // project key の制約 ^[A-Z][A-Z0-9]{1,9}$ を満たす一意な値
        "key": format!("P{}", Uuid::new_v4().to_string()[..8].to_uppercase()),
    })
}

#[tokio::test]
async fn api_read_api_and_verb_scopes_for_session_and_pat() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tenant_path = format!("/v1/tenants/{}", tp.tenant_id);
    let projects_path = format!("/v1/tenants/{}/projects", tp.tenant_id);
    let project_path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);

    // セッション経路: 両層の口が通る（require_scope はセッションを常に通す）
    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    assert_eq!(
        app.get_with_session(&tenant_path).await.status(),
        StatusCode::OK,
        "セッションは tenant 層の口を通る"
    );
    assert_eq!(
        app.get_with_session(&projects_path).await.status(),
        StatusCode::OK,
        "セッションは project 層の口を通る"
    );

    // api: tenant 層・project 層の読み書きが通る
    let api_key = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::Api], None)
        .await;
    for path in [&tenant_path, &projects_path, &project_path] {
        assert_eq!(
            app.get_with_bearer(path, &api_key).await.status(),
            StatusCode::OK,
            "api 鍵は {path} を通る"
        );
    }
    assert_eq!(
        app.post_json_with_bearer(&projects_path, new_project_body(), &api_key)
            .await
            .status(),
        StatusCode::CREATED,
        "api 鍵は書き込みの口を通る"
    );

    // read_api: 読みの口は通り、書き込みの口は 403
    let read_api_key = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::ReadApi], None)
        .await;
    for path in [&tenant_path, &projects_path, &project_path] {
        assert_eq!(
            app.get_with_bearer(path, &read_api_key).await.status(),
            StatusCode::OK,
            "read_api 鍵は {path} を通る"
        );
    }
    assert_eq!(
        app.post_json_with_bearer(&projects_path, new_project_body(), &read_api_key)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "read_api 鍵は書き込みの口を通らない"
    );

    // read:tenant だけ: tenant 層の読みは通り、project 層の口は 403
    let tenant_reader = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::ReadTenant], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&tenant_path, &tenant_reader)
            .await
            .status(),
        StatusCode::OK,
        "read:tenant 鍵はテナント取得を通る"
    );
    assert_eq!(
        app.get_with_bearer(&projects_path, &tenant_reader)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "read:tenant 鍵は project 層の口を通らない"
    );

    // 旧 admin:project を展開した鍵（project 層の write:*）: project 層は通り、tenant 層は 403
    let project_writer = app
        .insert_pat(owner.id, tp.tenant_id, project_layer_writes(), None)
        .await;
    assert_eq!(
        app.get_with_bearer(&project_path, &project_writer)
            .await
            .status(),
        StatusCode::OK,
        "project 層の write:* 鍵は project 層の口を通る"
    );
    assert_eq!(
        app.get_with_bearer(&tenant_path, &project_writer)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "project 層の write:* 鍵は tenant 層の口を通らない"
    );

    // 陰性対照: その口が要求するスコープを持たない鍵は通らない。
    // 所属も束縛も満たすオーナーの鍵なので、403 の出所はスコープ判定だけ
    // （この対照が無いと、口から read:project の要求が消えても気づけない）
    let unrelated_key = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::ReadTask], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&projects_path, &unrelated_key)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "read:task だけの鍵は project の口を通らない"
    );
    assert_eq!(
        app.get_with_bearer(&tenant_path, &unrelated_key)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "read:task だけの鍵は tenant 層の口を通らない"
    );
}

/// 旧 `admin:project` と同じ範囲（project 層の write:*。write は対の read を含む）。
fn project_layer_writes() -> Vec<Scope> {
    vec![
        Scope::WriteProject,
        Scope::WriteDrive,
        Scope::WriteTask,
        Scope::WriteMilestone,
        Scope::WriteSprint,
        Scope::WriteReview,
    ]
}

#[tokio::test]
async fn api_key_respects_allowed_project_ids_binding() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let other_project_id = insert_second_project(&app.state.db, tp.tenant_id).await;

    let bound_key = app
        .insert_pat(
            owner.id,
            tp.tenant_id,
            vec![Scope::Api],
            Some(vec![tp.project_id]),
        )
        .await;

    let bound_path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);
    let unbound_path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, other_project_id);
    let tenant_wide_path = format!("/v1/tenants/{}/projects", tp.tenant_id);

    assert_eq!(
        app.get_with_bearer(&bound_path, &bound_key).await.status(),
        StatusCode::OK,
        "束縛内の project は通る"
    );
    assert_eq!(
        app.get_with_bearer(&unbound_path, &bound_key)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "束縛外の project は 403"
    );
    assert_eq!(
        app.get_with_bearer(&tenant_wide_path, &bound_key)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "束縛つき鍵はテナント全体の口を通らない（既存規則の対照）"
    );
}

/// `write:project` は `read:project` を含意する（他の write/read 対と同じ扱い）。
///
/// 修正前は project だけがこの含意を欠き、書き込みを許した鍵で一覧が読めなかった。
/// project に PATCH の口は無いため、書き込み側の対照は作成（POST）で取る。
#[tokio::test]
async fn write_project_implies_read_project() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let write_only = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::WriteProject], None)
        .await;

    let projects_path = format!("/v1/tenants/{}/projects", tp.tenant_id);

    // 対照: 同じ鍵で書き込みの口は通る（鍵そのものは生きている）
    let created = app
        .post_json_with_bearer(
            &projects_path,
            serde_json::json!({
                "name": "write-only key",
                // project key の制約 ^[A-Z][A-Z0-9]{1,9}$ を満たす一意な値
                "key": format!("W{}", Uuid::new_v4().to_string()[..8].to_uppercase()),
            }),
            &write_only,
        )
        .await;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "write:project 鍵は作成の口を通る"
    );

    // 本題: 読みの口も通る
    assert_eq!(
        app.get_with_bearer(&projects_path, &write_only)
            .await
            .status(),
        StatusCode::OK,
        "write:project は read:project を含意するはず"
    );
    assert_eq!(
        app.get_with_bearer(
            &format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id),
            &write_only
        )
        .await
        .status(),
        StatusCode::OK,
        "名指しの取得も同じく通るはず"
    );
}
