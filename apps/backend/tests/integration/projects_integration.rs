use crate::common::{TestApp, TestUser, insert_tenant};
use axum::http::StatusCode;
use entity::scopes::Scope;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseTransaction, Statement, TransactionTrait};
use std::time::Duration;
use uuid::Uuid;

/// create_project が既定ステータスを seed することの回帰テスト（#368）。
/// 修正前は statuses が空配列で fail する。
#[tokio::test]
async fn create_project_seeds_default_statuses() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tenant_id = insert_tenant(&app.state.db, user.id).await;

    let response = app
        .post_json_with_session(
            &format!("/v1/tenants/{tenant_id}/projects"),
            serde_json::json!({"name": "Seeded Project", "key": "SEED"}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let project: serde_json::Value = response.json().await.unwrap();
    let project_id = project["id"].as_str().unwrap();

    let statuses: Vec<serde_json::Value> = app
        .get_with_session(&format!(
            "/v1/tenants/{tenant_id}/projects/{project_id}/statuses"
        ))
        .await
        .json()
        .await
        .unwrap();

    let names: Vec<&str> = statuses.iter().filter_map(|s| s["name"].as_str()).collect();
    assert_eq!(
        names,
        vec!["Backlog", "Todo", "In Progress", "In Review", "Done"]
    );

    // 区分は 1 ステータスに 1 つ。Backlog と Todo は未着手
    let categories: Vec<&str> = statuses
        .iter()
        .filter_map(|s| s["category"].as_str())
        .collect();
    assert_eq!(
        categories,
        vec!["todo", "todo", "in_progress", "review", "done"]
    );

    let default: Vec<&str> = statuses
        .iter()
        .filter(|s| s["is_default"] == true)
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(default, vec!["Todo"]);

    let done: Vec<&str> = statuses
        .iter()
        .filter(|s| s["is_done_state"] == true)
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(done, vec!["Done"]);

    let default_done: Vec<&str> = statuses
        .iter()
        .filter(|s| s["is_default_done"] == true)
        .filter_map(|s| s["name"].as_str())
        .collect();
    assert_eq!(default_done, vec!["Done"]);
}

// テナント `Admin` による共有プロジェクトの作成・更新・削除（TASK-372）。
// 修正前は `require_tenant_owner` でオーナー以外が 403 になる。

/// オーナーでログインし、`user` をテナントに `role` で登録する。
async fn add_tenant_member(
    app: &mut TestApp,
    tenant_id: Uuid,
    owner: &TestUser,
    user: &TestUser,
    role: &str,
) {
    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let res = app
        .post_json_with_session(
            &format!("/v1/tenants/{tenant_id}/members"),
            serde_json::json!({ "user_id": user.id, "role": role }),
        )
        .await;
    assert_eq!(
        res.status(),
        StatusCode::CREATED,
        "add tenant member {role}"
    );
}

async fn login(app: &mut TestApp, user: &TestUser) {
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
}

fn unique_key(prefix: &str) -> String {
    format!(
        "{prefix}{}",
        Uuid::new_v4().simple().to_string()[..6].to_uppercase()
    )
}

/// キーの一意はテナント内だけで、別テナントなら同じキーを指定できる。同じテナント内の重複は 409。
/// 修正前は schema sync が `key` だけの UNIQUE を作るので、別テナントの作成が 409 で fail する。
#[tokio::test]
async fn explicit_project_key_is_unique_only_within_tenant() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    login(&mut app, &user).await;
    let tenant_a = insert_tenant(&app.state.db, user.id).await;
    let tenant_b = insert_tenant(&app.state.db, user.id).await;
    let key = unique_key("K");

    for tenant_id in [tenant_a, tenant_b] {
        let response = app
            .post_json_with_session(
                &format!("/v1/tenants/{tenant_id}/projects"),
                serde_json::json!({"name": "same key", "key": key}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    let duplicate = app
        .post_json_with_session(
            &format!("/v1/tenants/{tenant_a}/projects"),
            serde_json::json!({"name": "duplicate", "key": key}),
        )
        .await;
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
}

/// 英数字のない名前に付く既定キー `PROJ` も、別テナントならそのまま使える。
/// 修正前は schema sync が `key` だけの UNIQUE を作るので、別テナントの作成が 500 で fail する。
#[tokio::test]
async fn default_project_key_is_reused_in_another_tenant() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    login(&mut app, &user).await;

    for _ in 0..2 {
        let tenant_id = insert_tenant(&app.state.db, user.id).await;
        let response = app
            .post_json_with_session(
                &format!("/v1/tenants/{tenant_id}/projects"),
                serde_json::json!({"name": "日本語の名前"}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let project: serde_json::Value = response.json().await.unwrap();
        assert_eq!(project["key"], "PROJ");
    }
}

/// `key` を省略した作成で自動生成キーが衝突したら、先頭 6 文字とランダムな 4 文字に作り直す。
/// 修正前は UNIQUE 違反で中止されたトランザクションへ INSERT し直し、25P02 で 500 になる。
/// 明示した `key` の重複は作り直さず 409 のまま。
#[tokio::test]
async fn create_project_regenerates_colliding_generated_key() {
    let mut app = TestApp::new().await;
    let user = app.insert_user_default().await;
    login(&mut app, &user).await;
    let tenant_id = insert_tenant(&app.state.db, user.id).await;
    let url = format!("/v1/tenants/{tenant_id}/projects");
    let name = unique_key("R");

    let first = app
        .post_json_with_session(&url, serde_json::json!({ "name": name }))
        .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first: serde_json::Value = first.json().await.unwrap();
    assert_eq!(first["key"], name.as_str());

    let second = app
        .post_json_with_session(&url, serde_json::json!({ "name": name }))
        .await;
    assert_eq!(second.status(), StatusCode::CREATED);
    let second: serde_json::Value = second.json().await.unwrap();
    let second_key = second["key"].as_str().unwrap();
    assert_eq!(second_key.len(), 10, "{second_key}");
    assert!(second_key.starts_with(&name[..6]), "{second_key}");

    // 作り直した試行のトランザクションで既定ステータスまで確定している
    let statuses: Vec<serde_json::Value> = app
        .get_with_session(&format!(
            "{url}/{}/statuses",
            second["id"].as_str().unwrap()
        ))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(statuses.len(), 5);

    let explicit = app
        .post_json_with_session(&url, serde_json::json!({ "name": name, "key": name }))
        .await;
    assert_eq!(explicit.status(), StatusCode::CONFLICT);

    app.cleanup_user(user.id).await;
}

/// テナント `Admin` は共有プロジェクトを作成・更新・削除できる。作ったプロジェクトは継承で
/// テナント全員に開く。`Member` の作成と `Viewer` の更新は従来どおり 403。
#[tokio::test]
async fn tenant_admin_creates_updates_and_deletes_shared_projects() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let admin = app.insert_user_default().await;
    let member = app.insert_user_default().await;
    let viewer = app.insert_user_default().await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    add_tenant_member(&mut app, tenant_id, &owner, &admin, "Admin").await;
    add_tenant_member(&mut app, tenant_id, &owner, &member, "Member").await;
    add_tenant_member(&mut app, tenant_id, &owner, &viewer, "Viewer").await;
    let projects_path = format!("/v1/tenants/{tenant_id}/projects");

    login(&mut app, &member).await;
    let denied = app
        .post_json_with_session(
            &projects_path,
            serde_json::json!({"name": "by member", "key": unique_key("M")}),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN, "Member は作れない");

    login(&mut app, &admin).await;
    let created = app
        .post_json_with_session(
            &projects_path,
            serde_json::json!({"name": "by admin", "key": unique_key("A")}),
        )
        .await;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "テナント Admin は作れる"
    );
    let project: serde_json::Value = created.json().await.unwrap();
    let project_id = project["id"].as_str().unwrap().to_string();
    let project_path = format!("{projects_path}/{project_id}");

    let updated = app
        .put_json_with_session(&project_path, serde_json::json!({"name": "renamed"}))
        .await;
    assert_eq!(
        updated.status(),
        StatusCode::OK,
        "作った Admin が更新できる"
    );

    login(&mut app, &member).await;
    let seen = app.get_with_session(&project_path).await;
    assert_eq!(seen.status(), StatusCode::OK, "継承でテナント全員に開く");
    assert_eq!(
        seen.json::<serde_json::Value>().await.unwrap()["name"],
        "renamed"
    );

    login(&mut app, &viewer).await;
    let denied = app
        .put_json_with_session(&project_path, serde_json::json!({"name": "by viewer"}))
        .await;
    assert_eq!(
        denied.status(),
        StatusCode::FORBIDDEN,
        "Viewer は更新できない"
    );

    login(&mut app, &admin).await;
    let deleted = app.delete_with_session(&project_path).await;
    assert_eq!(
        deleted.status(),
        StatusCode::NO_CONTENT,
        "作った Admin が削除できる"
    );

    for u in [&owner, &admin, &member, &viewer] {
        app.cleanup_user(u.id).await;
    }
}

/// PAT: テナント `Admin` の非束縛 PAT（`write:project`）は作成できる。プロジェクト束縛 PAT は
/// テナント全体の口を通らず、削除はセッション専用のまま（PAT では 403）。
#[tokio::test]
async fn tenant_admin_pat_creates_but_cannot_delete_projects() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let admin = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &admin, "Admin").await;
    let projects_path = format!("/v1/tenants/{}/projects", tp.tenant_id);

    let unbound = app
        .insert_pat(admin.id, tp.tenant_id, vec![Scope::WriteProject], None)
        .await;
    let bound = app
        .insert_pat(
            admin.id,
            tp.tenant_id,
            vec![Scope::WriteProject],
            Some(vec![tp.project_id]),
        )
        .await;

    app.reset_session_client();
    let denied = app
        .post_json_with_bearer(
            &projects_path,
            serde_json::json!({"name": "bound", "key": unique_key("B")}),
            &bound,
        )
        .await;
    assert_eq!(
        denied.status(),
        StatusCode::FORBIDDEN,
        "束縛 PAT は作れない"
    );

    let created = app
        .post_json_with_bearer(
            &projects_path,
            serde_json::json!({"name": "unbound", "key": unique_key("U")}),
            &unbound,
        )
        .await;
    assert_eq!(
        created.status(),
        StatusCode::CREATED,
        "Admin の非束縛 PAT は作れる"
    );
    let project_id = created.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let deleted = app
        .client()
        .delete(format!("{}{projects_path}/{project_id}", app.base_url()))
        .header(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {unbound}"),
        )
        .send()
        .await
        .expect("delete with bearer");
    assert_eq!(
        deleted.status(),
        StatusCode::FORBIDDEN,
        "削除はセッション専用"
    );

    app.cleanup_user(owner.id).await;
    app.cleanup_user(admin.id).await;
}

/// テナント `Admin` は、閉じたプロジェクトに載っていなくても更新・削除できる（TASK-733）。
/// 降格されれば触れなくなる。
#[tokio::test]
async fn tenant_admin_manages_closed_projects_until_demoted() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let admin = app.insert_user_default().await;
    let alice = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &admin, "Admin").await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &alice, "Member").await;
    let project_path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);
    let members_path = format!("{project_path}/members");

    // alice だけの ACE で閉じる（オーナーが操作）
    let closed = app
        .post_json_with_session(
            &members_path,
            serde_json::json!({ "user_id": alice.id, "role": "Admin" }),
        )
        .await;
    assert_eq!(closed.status(), StatusCode::CREATED);
    // TASK-501 より前と同じく、載せた人だけが入れる形にする
    crate::common::stop_inheriting(&app.state.db, tp.project_id).await;

    // 消してよい、閉じたプロジェクトをもう 1 つ（誰も載っていない）
    let spare = crate::common::insert_extra_project(&app, tp.tenant_id).await;
    crate::common::stop_inheriting(&app.state.db, spare).await;

    login(&mut app, &admin).await;
    assert_eq!(
        app.delete_with_session(&format!("/v1/tenants/{}/projects/{spare}", tp.tenant_id))
            .await
            .status(),
        StatusCode::NO_CONTENT,
        "載っていないテナント Admin が削除できる"
    );
    assert_eq!(
        app.put_json_with_session(
            &project_path,
            serde_json::json!({"name": "by tenant admin"})
        )
        .await
        .status(),
        StatusCode::OK,
        "載っていないテナント Admin が更新できる"
    );

    // 降格すると触れない
    login(&mut app, &owner).await;
    let demoted = app
        .put_json_with_session(
            &format!("/v1/tenants/{}/members/{}", tp.tenant_id, admin.id),
            serde_json::json!({ "role": "Member" }),
        )
        .await;
    assert_eq!(demoted.status(), StatusCode::OK);

    login(&mut app, &admin).await;
    assert_eq!(
        app.put_json_with_session(&project_path, serde_json::json!({"name": "after demotion"}))
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "降格後は更新できない"
    );
    assert_eq!(
        app.delete_with_session(&project_path).await.status(),
        StatusCode::FORBIDDEN,
        "降格後は削除できない"
    );

    for u in [&owner, &admin, &alice] {
        app.cleanup_user(u.id).await;
    }
}

/// 個人プロジェクト（Inbox）は対象外。`Viewer` の ACE で他人の Inbox に入れるテナント `Admin` でも
/// 本体の更新・削除はできない。客分（テナント非所属）は作成できない。
#[tokio::test]
async fn tenant_admin_cannot_touch_personal_projects_and_guests_cannot_create() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let admin = app.insert_user_default().await;
    let bob = app.insert_user_default().await;
    let guest = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &admin, "Admin").await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &bob, "Member").await;

    // 客分: テナントに居ないが共有プロジェクトの明示メンバー
    let guest_ace = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/members",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({ "user_id": guest.id, "role": "Member" }),
        )
        .await;
    assert_eq!(guest_ace.status(), StatusCode::CREATED);

    login(&mut app, &bob).await;
    let personal = app
        .get_with_session(&format!(
            "/v1/tenants/{}/users/me/personal-project",
            tp.tenant_id
        ))
        .await;
    assert_eq!(personal.status(), StatusCode::OK);
    let personal_id = personal.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let personal_path = format!("/v1/tenants/{}/projects/{personal_id}", tp.tenant_id);

    // 本人（自動 Admin 行）が admin を Viewer として Inbox に入れる
    let ace = app
        .post_json_with_session(
            &format!("{personal_path}/members"),
            serde_json::json!({ "user_id": admin.id, "role": "Viewer" }),
        )
        .await;
    assert_eq!(ace.status(), StatusCode::CREATED);

    login(&mut app, &admin).await;
    assert_eq!(
        app.get_with_session(&personal_path).await.status(),
        StatusCode::OK,
        "ACE があるので入れはする（前提の確認）"
    );
    assert_eq!(
        app.put_json_with_session(&personal_path, serde_json::json!({"name": "hijack"}))
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "他人の Inbox は更新できない"
    );
    assert_eq!(
        app.delete_with_session(&personal_path).await.status(),
        StatusCode::FORBIDDEN,
        "他人の Inbox は削除できない"
    );

    login(&mut app, &guest).await;
    let denied = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/projects", tp.tenant_id),
            serde_json::json!({"name": "by guest", "key": unique_key("G")}),
        )
        .await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN, "客分は作れない");

    for u in [&owner, &admin, &bob, &guest] {
        app.cleanup_user(u.id).await;
    }
}

// プロジェクトの応答に載る連携先 `repository`（TASK-371）。
// 修正前は欄が無いので、連携ありの応答の比較で fail する。

use crate::forge_commit_links_integration::{REPO_NAME, REPO_OWNER, insert_integration};

fn linked_repository() -> serde_json::Value {
    serde_json::json!({
        "host": "github",
        "host_url": "https://github.com",
        "repo_owner": REPO_OWNER,
        "repo_name": REPO_NAME,
        "html_url": format!("https://github.com/{REPO_OWNER}/{REPO_NAME}"),
    })
}

fn find_project<'a>(list: &'a [serde_json::Value], id: &str) -> &'a serde_json::Value {
    list.iter()
        .find(|project| project["id"] == id)
        .unwrap_or_else(|| panic!("project {id} in the list"))
}

/// 連携のあるプロジェクトは `repository` に連携先、無いプロジェクトは `null`。
/// 一覧・単体・作成・更新・個人プロジェクト・ダッシュボードのどれも同じ意味で返す。
#[tokio::test]
async fn project_responses_carry_the_linked_repository() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    insert_integration(&app, tp.project_id, 4242, owner.id).await;
    login(&mut app, &owner).await;
    let projects_path = format!("/v1/tenants/{}/projects", tp.tenant_id);
    let linked_id = tp.project_id.to_string();

    let created = app
        .post_json_with_session(
            &projects_path,
            serde_json::json!({"name": "unlinked", "key": unique_key("N")}),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: serde_json::Value = created.json().await.unwrap();
    assert!(
        created.as_object().unwrap().contains_key("repository"),
        "作成の応答に欄がある"
    );
    assert!(created["repository"].is_null(), "作成直後は連携なし");
    let unlinked_id = created["id"].as_str().unwrap().to_string();

    let list: Vec<serde_json::Value> = app
        .get_with_session(&projects_path)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        find_project(&list, &linked_id)["repository"],
        linked_repository()
    );
    assert!(find_project(&list, &unlinked_id)["repository"].is_null());

    let single: serde_json::Value = app
        .get_with_session(&format!("{projects_path}/{linked_id}"))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(single["repository"], linked_repository());
    let single: serde_json::Value = app
        .get_with_session(&format!("{projects_path}/{unlinked_id}"))
        .await
        .json()
        .await
        .unwrap();
    assert!(single["repository"].is_null());

    let updated = app
        .put_json_with_session(
            &format!("{projects_path}/{linked_id}"),
            serde_json::json!({"name": "renamed"}),
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated: serde_json::Value = updated.json().await.unwrap();
    assert_eq!(updated["repository"], linked_repository());

    let personal = app
        .get_with_session(&format!(
            "/v1/tenants/{}/users/me/personal-project",
            tp.tenant_id
        ))
        .await;
    assert_eq!(personal.status(), StatusCode::OK);
    let personal: serde_json::Value = personal.json().await.unwrap();
    assert!(personal.as_object().unwrap().contains_key("repository"));
    assert!(personal["repository"].is_null());

    let dashboard = app
        .get_with_session(&format!("/v1/tenants/{}/users/me/dashboard", tp.tenant_id))
        .await;
    assert_eq!(dashboard.status(), StatusCode::OK);
    let dashboard: serde_json::Value = dashboard.json().await.unwrap();
    let dashboard_projects: Vec<serde_json::Value> = dashboard["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["project"].clone())
        .collect();
    assert_eq!(
        find_project(&dashboard_projects, &linked_id)["repository"],
        linked_repository()
    );
    assert!(find_project(&dashboard_projects, &unlinked_id)["repository"].is_null());

    // トークン類は応答に出ない
    let raw = app
        .get_with_session(&projects_path)
        .await
        .text()
        .await
        .unwrap();
    assert!(!raw.contains("installation_id") && !raw.contains("access_token"));

    app.cleanup_user(owner.id).await;
}

/// `read:project` だけの PAT で連携先を読める。scope の無い PAT・別テナントの PAT・
/// 制限付き PAT の許可外は、プロジェクトと同じく読めない。
#[tokio::test]
async fn linked_repository_is_readable_only_where_the_project_is() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    let other = app.insert_tenant_project(owner.id).await;
    insert_integration(&app, tp.project_id, 4243, owner.id).await;
    login(&mut app, &owner).await;
    let projects_path = format!("/v1/tenants/{}/projects", tp.tenant_id);
    let linked_path = format!("{projects_path}/{}", tp.project_id);

    let second = app
        .post_json_with_session(
            &projects_path,
            serde_json::json!({"name": "second", "key": unique_key("S")}),
        )
        .await;
    assert_eq!(second.status(), StatusCode::CREATED);
    let second_id: Uuid = second.json::<serde_json::Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    insert_integration(&app, second_id, 4243, owner.id).await;
    let second_path = format!("{projects_path}/{second_id}");
    app.reset_session_client();

    let read_project = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::ReadProject], None)
        .await;
    let list = app.get_with_bearer(&projects_path, &read_project).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list: Vec<serde_json::Value> = list.json().await.unwrap();
    assert_eq!(
        find_project(&list, &tp.project_id.to_string())["repository"],
        linked_repository(),
        "read:project だけで一覧の連携先を読める"
    );
    let single = app.get_with_bearer(&linked_path, &read_project).await;
    assert_eq!(single.status(), StatusCode::OK);
    assert_eq!(
        single.json::<serde_json::Value>().await.unwrap()["repository"],
        linked_repository()
    );

    let no_scope = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::ReadTask], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&projects_path, &no_scope)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.get_with_bearer(&linked_path, &no_scope).await.status(),
        StatusCode::FORBIDDEN
    );

    let other_tenant = app
        .insert_pat(owner.id, other.tenant_id, vec![Scope::ReadProject], None)
        .await;
    assert_eq!(
        app.get_with_bearer(&projects_path, &other_tenant)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.get_with_bearer(&linked_path, &other_tenant)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let restricted = app
        .insert_pat(
            owner.id,
            tp.tenant_id,
            vec![Scope::ReadProject],
            Some(vec![tp.project_id]),
        )
        .await;
    assert_eq!(
        app.get_with_bearer(&projects_path, &restricted)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "制限付き PAT は一覧を読めない"
    );
    assert_eq!(
        app.get_with_bearer(&second_path, &restricted)
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "許可外のプロジェクトは読めない"
    );
    let allowed = app.get_with_bearer(&linked_path, &restricted).await;
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(
        allowed.json::<serde_json::Value>().await.unwrap()["repository"],
        linked_repository()
    );

    app.cleanup_user(owner.id).await;
}

/// 一覧で見えないプロジェクトの連携先は、応答のどこにも出ない。
#[tokio::test]
async fn hidden_project_does_not_leak_its_repository_into_the_list() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let alice = app.insert_user_default().await;
    let bob = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    insert_integration(&app, tp.project_id, 4244, owner.id).await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &alice, "Member").await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &bob, "Member").await;
    let projects_path = format!("/v1/tenants/{}/projects", tp.tenant_id);

    // alice だけが入れるプロジェクトにする
    let closed = app
        .post_json_with_session(
            &format!("{projects_path}/{}/members", tp.project_id),
            serde_json::json!({ "user_id": alice.id, "role": "Member" }),
        )
        .await;
    assert_eq!(closed.status(), StatusCode::CREATED);
    crate::common::stop_inheriting(&app.state.db, tp.project_id).await;

    login(&mut app, &bob).await;
    let hidden = app.get_with_session(&projects_path).await;
    assert_eq!(hidden.status(), StatusCode::OK);
    let hidden = hidden.text().await.unwrap();
    assert!(
        !hidden.contains(REPO_NAME) && !hidden.contains(&tp.project_id.to_string()),
        "入れない人の一覧に連携先が出ない: {hidden}"
    );

    login(&mut app, &alice).await;
    let visible: Vec<serde_json::Value> = app
        .get_with_session(&projects_path)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        find_project(&visible, &tp.project_id.to_string())["repository"],
        linked_repository(),
        "入れる人には出る"
    );

    for u in [&owner, &alice, &bob] {
        app.cleanup_user(u.id).await;
    }
}

// プロジェクトとテナントの削除は、使用中の行を待ち続けず、譲ってやり直す（TASK-784）。
// 譲る前は、削除がプロジェクト行を持ったままタスク行を待ち、タスクを保存する側はタスク行を持ったまま
// 外部キーの検査でプロジェクト行を待って、デッドロックしていた。

/// 削除の応答を待つ上限
const DELETE_RESPONSE_LIMIT: Duration = Duration::from_secs(10);

async fn backend_pid(txn: &DatabaseTransaction) -> i32 {
    txn.query_one_raw(Statement::from_string(
        DatabaseBackend::Postgres,
        "SELECT pg_backend_pid() AS pid",
    ))
    .await
    .expect("query pid")
    .expect("pid row")
    .try_get("", "pid")
    .expect("pid")
}

/// タスク行を `FOR NO KEY UPDATE` で持つ（タスクの保存と同じ強さ）トランザクションを開く
async fn hold_task(app: &TestApp, task_id: Uuid) -> (DatabaseTransaction, i32) {
    let txn = app.state.db.begin().await.expect("begin");
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "SELECT id FROM tasks WHERE id = $1 FOR NO KEY UPDATE",
        [task_id.into()],
    ))
    .await
    .expect("lock task");
    let pid = backend_pid(&txn).await;
    (txn, pid)
}

fn spawn_delete(
    app: &TestApp,
    path: &str,
) -> tokio::task::JoinHandle<reqwest::Result<reqwest::Response>> {
    let client = app.session_client();
    let url = format!("{}{path}", app.base_url());
    tokio::spawn(async move { client.delete(url).send().await })
}

async fn delete_response(
    delete: tokio::task::JoinHandle<reqwest::Result<reqwest::Response>>,
) -> StatusCode {
    tokio::time::timeout(DELETE_RESPONSE_LIMIT, delete)
        .await
        .expect("削除の応答は上限の時間のうちに返る")
        .expect("join")
        .expect("send")
        .status()
}

/// 試験のトランザクションがタスク行を持つ間に `delete_path` を消させ、削除がタスク行を待ったのを
/// 確かめてから、同じトランザクションで通知を INSERT する（プロジェクト行の外部キーの検査で、削除が
/// 持つプロジェクト行を待つ）。削除が譲るので INSERT は成功し、確定の後で削除も 204 になる。
/// 譲らない削除とはデッドロックになり、どちらかが失敗する。
pub(crate) async fn delete_while_a_task_is_saved(
    app: &TestApp,
    delete_path: &str,
    project_id: Uuid,
    task_id: Uuid,
    user_id: Uuid,
) {
    let (txn, pid) = hold_task(app, task_id).await;
    let delete = spawn_delete(app, delete_path);
    crate::task_update_concurrency_integration::wait_blocked(app, pid, 1).await;
    txn.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "INSERT INTO notifications (id, user_id, task_id, project_id, notification_type, payload) \
         VALUES ($1, $2, $3, $4, 'assigned', '{}'::jsonb)",
        [
            Uuid::new_v4().into(),
            user_id.into(),
            task_id.into(),
            project_id.into(),
        ],
    ))
    .await
    .expect("削除と重なった保存も、削除が確定する前なら成功する");
    txn.commit().await.expect("commit");
    assert_eq!(delete_response(delete).await, StatusCode::NO_CONTENT);
}

/// プロジェクトに付いた行の数（タスク・マイルストーン・スプリント・コメント）
async fn project_rows(app: &TestApp, project_id: Uuid, task_id: Uuid) -> [i64; 4] {
    let row = app
        .state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT (SELECT count(*) FROM tasks WHERE project_id = $1) AS tasks, \
                    (SELECT count(*) FROM milestones WHERE project_id = $1) AS milestones, \
                    (SELECT count(*) FROM sprints WHERE project_id = $1) AS sprints, \
                    (SELECT count(*) FROM task_comments WHERE task_id = $2) AS comments",
            [project_id.into(), task_id.into()],
        ))
        .await
        .expect("count rows")
        .expect("row");
    ["tasks", "milestones", "sprints", "comments"]
        .map(|column| row.try_get::<i64>("", column).expect(column))
}

/// タスク・マイルストーン・スプリント・コメントを 1 つずつ作り、タスクの ID を返す
async fn seed_project(app: &TestApp, tenant_id: Uuid, project_id: Uuid, user_id: Uuid) -> Uuid {
    let task_id =
        crate::admin_tenants_integration::insert_task(app, project_id, user_id, "残らない").await;
    let base = format!("/v1/tenants/{tenant_id}/projects/{project_id}");
    for (path, body) in [
        (
            format!("{base}/milestones"),
            serde_json::json!({"name": "m", "due_date": "2026-12-31"}),
        ),
        (
            format!("{base}/sprints"),
            serde_json::json!({"name": "s", "goal": "g", "start_date": "2026-12-01", "end_date": "2026-12-14"}),
        ),
        (
            format!("{base}/tasks/{task_id}/comments"),
            serde_json::json!({"body": "c"}),
        ),
    ] {
        let res = app.post_json_with_session(&path, body).await;
        assert_eq!(res.status(), StatusCode::CREATED, "{path}");
    }
    assert_eq!(project_rows(app, project_id, task_id).await, [1, 1, 1, 1]);
    task_id
}

#[tokio::test]
async fn deleting_a_project_yields_to_a_task_being_saved() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    login(&mut app, &owner).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let task_id =
        crate::admin_tenants_integration::insert_task(&app, tp.project_id, owner.id, "保存中")
            .await;

    delete_while_a_task_is_saved(
        &app,
        &format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id),
        tp.project_id,
        task_id,
        owner.id,
    )
    .await;
    assert_eq!(project_rows(&app, tp.project_id, task_id).await[0], 0);
    app.cleanup_user(owner.id).await;
}

/// やり直しの回数を使い切るまでタスク行を持ち続けても、最後の 1 回が待つので、放せば削除は 204 になる
#[tokio::test]
async fn deleting_a_project_waits_on_the_last_attempt() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    login(&mut app, &owner).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let task_id =
        crate::admin_tenants_integration::insert_task(&app, tp.project_id, owner.id, "長い保存")
            .await;

    let (txn, pid) = hold_task(&app, task_id).await;
    let delete = spawn_delete(
        &app,
        &format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id),
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!delete.is_finished(), "持っている間は返らない");
    crate::task_update_concurrency_integration::wait_blocked(&app, pid, 1).await;
    txn.commit().await.expect("commit");
    assert_eq!(delete_response(delete).await, StatusCode::NO_CONTENT);
    assert_eq!(project_rows(&app, tp.project_id, task_id).await[0], 0);
    app.cleanup_user(owner.id).await;
}

/// 重ならない削除は 204 で、付いていた行は残らず、別のプロジェクトの行は変わらない
#[tokio::test]
async fn deleting_a_project_removes_only_its_rows() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    login(&mut app, &owner).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let other = crate::common::insert_extra_project(&app, tp.tenant_id).await;
    let task_id = seed_project(&app, tp.tenant_id, tp.project_id, owner.id).await;
    let other_task_id = seed_project(&app, tp.tenant_id, other, owner.id).await;

    let res = app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}",
            tp.tenant_id, tp.project_id
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(project_rows(&app, tp.project_id, task_id).await, [0; 4]);
    assert_eq!(project_rows(&app, other, other_task_id).await, [1, 1, 1, 1]);
    app.cleanup_user(owner.id).await;
}

/// 管理できない人は 403、無いプロジェクトは 404 で、行は残る
#[tokio::test]
async fn deleting_a_project_is_refused_and_keeps_rows() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let member = app.insert_user_default().await;
    login(&mut app, &owner).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let task_id = seed_project(&app, tp.tenant_id, tp.project_id, owner.id).await;
    add_tenant_member(&mut app, tp.tenant_id, &owner, &member, "Member").await;

    login(&mut app, &member).await;
    let res = app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}",
            tp.tenant_id, tp.project_id
        ))
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    login(&mut app, &owner).await;
    let res = app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}",
            tp.tenant_id,
            Uuid::new_v4()
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        project_rows(&app, tp.project_id, task_id).await,
        [1, 1, 1, 1]
    );
    for u in [&owner, &member] {
        app.cleanup_user(u.id).await;
    }
}

/// 名前は 255 文字、説明は 10,000 文字まで。修正前は上限が無く、超えても通る。
#[tokio::test]
async fn project_name_and_description_are_limited() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    login(&mut app, &owner).await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    let base = format!("/v1/tenants/{tenant_id}/projects");
    let project = app
        .post_json_with_session(
            &base,
            serde_json::json!({ "name": "base", "key": unique_key("L") }),
        )
        .await;
    assert_eq!(project.status(), StatusCode::CREATED);
    let project: serde_json::Value = project.json().await.unwrap();
    let id: Uuid = project["id"].as_str().unwrap().parse().unwrap();
    let path = format!("{base}/{id}");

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
        let updated = app.put_json_with_session(&path, body.clone()).await;
        body["key"] = unique_key("L").into();
        let created = app.post_json_with_session(&base, body).await;
        let (create, update) = if accepted {
            (StatusCode::CREATED, StatusCode::OK)
        } else {
            (StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST)
        };
        assert_eq!(created.status(), create, "作成 {name}/{description}");
        assert_eq!(updated.status(), update, "更新 {name}/{description}");
    }

    // 上限を付ける前に入った長い説明は、読めるし、説明を送らない更新も通る
    app.state
        .db
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE projects SET description = repeat('あ', 10001) WHERE id = $1",
            [id.into()],
        ))
        .await
        .unwrap();
    let renamed = app
        .put_json_with_session(&path, serde_json::json!({ "name": "renamed" }))
        .await;
    assert_eq!(renamed.status(), StatusCode::OK);
    let renamed: serde_json::Value = renamed.json().await.unwrap();
    assert_eq!(
        renamed["description"].as_str().unwrap().chars().count(),
        10_001
    );

    // 設定画面は変えた欄だけを送るので、何も変えない保存は空の更新になる
    let unchanged = app
        .put_json_with_session(&path, serde_json::json!({}))
        .await;
    assert_eq!(unchanged.status(), StatusCode::OK);
}

/// 「完了時に進捗を 100% にする」は既定で無効。送った欄だけが変わり、別のプロジェクトへは及ばない
/// （TASK-686）。共有プロジェクトはテナントの `Admin` も、個人プロジェクトはオーナーだけが変えられる
#[tokio::test]
async fn auto_progress_setting_is_off_by_default_and_kept_by_other_updates() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let admin = app.insert_user_default().await;
    let member = app.insert_user_default().await;
    let tenant_id = insert_tenant(&app.state.db, owner.id).await;
    add_tenant_member(&mut app, tenant_id, &owner, &admin, "Admin").await;
    add_tenant_member(&mut app, tenant_id, &owner, &member, "Member").await;
    let projects_path = format!("/v1/tenants/{tenant_id}/projects");
    let personal_path = format!("/v1/tenants/{tenant_id}/users/me/personal-project");

    login(&mut app, &admin).await;
    let mut paths = Vec::new();
    for prefix in ["A", "B"] {
        let created: serde_json::Value = app
            .post_json_with_session(
                &projects_path,
                serde_json::json!({"name": "p", "key": unique_key(prefix)}),
            )
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(created["auto_progress_on_done"], false);
        paths.push(format!(
            "{projects_path}/{}",
            created["id"].as_str().unwrap()
        ));
    }
    for (body, expected) in [
        (serde_json::json!({"auto_progress_on_done": true}), true),
        (serde_json::json!({"name": "renamed"}), true),
        (serde_json::json!({"auto_progress_on_done": null}), true),
        (serde_json::json!({"auto_progress_on_done": false}), false),
        (serde_json::json!({"auto_progress_on_done": true}), true),
    ] {
        let res = app.put_json_with_session(&paths[0], body.clone()).await;
        assert_eq!(res.status(), StatusCode::OK, "{body}");
        let updated: serde_json::Value = res.json().await.unwrap();
        assert_eq!(updated["auto_progress_on_done"], expected, "{body}");
    }
    let listed: serde_json::Value = app
        .get_with_session(&projects_path)
        .await
        .json()
        .await
        .unwrap();
    for (path, expected) in paths.iter().zip([true, false]) {
        let id = path.rsplit('/').next().unwrap();
        let project = listed.as_array().unwrap().iter().find(|p| p["id"] == id);
        assert_eq!(project.unwrap()["auto_progress_on_done"], expected);
    }

    login(&mut app, &member).await;
    let body = serde_json::json!({"auto_progress_on_done": false});
    let denied = app.put_json_with_session(&paths[0], body.clone()).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // 個人プロジェクト。テナントのオーナーは自分のものを変えられ、オーナーでない人は変えられない
    for (user, status) in [
        (&owner, StatusCode::OK),
        (&admin, StatusCode::FORBIDDEN),
        (&member, StatusCode::FORBIDDEN),
    ] {
        login(&mut app, user).await;
        let personal: serde_json::Value = app
            .get_with_session(&personal_path)
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(personal["auto_progress_on_done"], false);
        let res = app
            .put_json_with_session(
                &format!("{projects_path}/{}", personal["id"].as_str().unwrap()),
                serde_json::json!({"auto_progress_on_done": true}),
            )
            .await;
        assert_eq!(res.status(), status);
    }
}
