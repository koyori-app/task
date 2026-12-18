use crate::common::{TestApp, json_body};
use axum::http::StatusCode;
use entity::tenant_members;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter,
};
use uuid::Uuid;

// 担当者候補（`GET /projects/{id}/assignable-users`）の統合テスト。
//
// メンバー一覧（`/members`）はメンバー管理の口でプロジェクト管理者しか読めないが、
// 担当者の割り当ては WriteTask があればできる。候補をメンバー一覧から取ると、
// タスクを編集できる人が候補だけ 403 になって担当者を触れなくなる。
// 返す集合も違う: メンバーを 1 人も指定していない共有プロジェクトはテナント全体へ
// 開放されるため、`project_members` の行だけを返すと候補が空になる。

/// 発行 API で PAT を作り、平文トークンを返す（スコープの検査を実経路で通す）。
async fn issue_token(app: &TestApp, tenant_id: Uuid, name: &str, scopes: &[&str]) -> String {
    let res = app
        .post_json_with_session(
            "/v1/personal_tokens",
            serde_json::json!({ "name": name, "tenant_ids": [tenant_id], "scopes": scopes }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED, "トークン発行は成功する");
    json_body(res).await["token"]
        .as_str()
        .expect("token")
        .to_string()
}

fn user_ids(body: &serde_json::Value) -> Vec<String> {
    body.as_array()
        .expect("user list")
        .iter()
        .map(|u| {
            assert!(u["username"].is_string(), "表示に使う username を含む");
            u["id"].as_str().expect("id").to_string()
        })
        .collect()
}

/// メンバー指定のないプロジェクトは、テナント全体が担当者候補になる。
/// 管理者でないテナントメンバーからも読める（メンバー一覧は 403 のまま）。
#[tokio::test]
async fn assignable_users_covers_tenant_when_project_has_no_members() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let editor = app.insert_user(false, false).await;
    let outsider = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tenant_members_path = format!("/v1/tenants/{}/members", tp.tenant_id);
    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );
    let members_path = format!(
        "/v1/tenants/{}/projects/{}/members",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let added = app
        .post_json_with_session(
            &tenant_members_path,
            serde_json::json!({ "user_id": editor.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);

    // オーナーから見た候補: オーナー本人とテナントメンバー
    let list = app.get_with_session(&assignable_path).await;
    assert_eq!(list.status(), StatusCode::OK);
    let ids = user_ids(&json_body(list).await);
    assert!(
        ids.contains(&owner.id.to_string()),
        "オーナーは常に候補に入る"
    );
    assert!(
        ids.contains(&editor.id.to_string()),
        "メンバー指定が無いプロジェクトはテナント全体へ開放される"
    );
    assert!(
        !ids.contains(&outsider.id.to_string()),
        "テナント外の利用者は候補に入らない"
    );

    // 管理者でないテナントメンバーからも候補は読める
    app.reset_session_client();
    app.login_session(&editor.email, &editor.password).await;

    let as_editor = app.get_with_session(&assignable_path).await;
    assert_eq!(
        as_editor.status(),
        StatusCode::OK,
        "タスクを編集できる人は候補を読める"
    );
    let ids = user_ids(&json_body(as_editor).await);
    assert!(ids.contains(&owner.id.to_string()));
    assert!(ids.contains(&editor.id.to_string()));

    // 対照: メンバー管理の口は管理者専用のまま
    let members = app.get_with_session(&members_path).await;
    assert_eq!(
        members.status(),
        StatusCode::FORBIDDEN,
        "メンバー一覧の認可は緩めない"
    );

    // 対照: テナントに入れない利用者は候補を読めない
    app.reset_session_client();
    app.login_session(&outsider.email, &outsider.password).await;
    assert_eq!(
        app.get_with_session(&assignable_path).await.status(),
        StatusCode::FORBIDDEN,
        "テナント外の利用者は候補を読めない"
    );
}

/// メンバーを指定したプロジェクトでは、指定された人（＋オーナー）だけが候補になる。
#[tokio::test]
async fn assignable_users_is_limited_to_named_members() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let named = app.insert_user(false, false).await;
    let other = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tenant_members_path = format!("/v1/tenants/{}/members", tp.tenant_id);
    let members_path = format!(
        "/v1/tenants/{}/projects/{}/members",
        tp.tenant_id, tp.project_id
    );
    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    for user in [&named, &other] {
        let added = app
            .post_json_with_session(
                &tenant_members_path,
                serde_json::json!({ "user_id": user.id, "role": "Member" }),
            )
            .await;
        assert_eq!(added.status(), StatusCode::CREATED);
    }
    let added = app
        .post_json_with_session(
            &members_path,
            serde_json::json!({ "user_id": named.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    // TASK-501 より前と同じく、載せた人だけが入れる形にする
    crate::common::stop_inheriting(&app.state.db, tp.project_id).await;

    let list = app.get_with_session(&assignable_path).await;
    assert_eq!(list.status(), StatusCode::OK);
    let ids = user_ids(&json_body(list).await);
    assert!(
        ids.contains(&owner.id.to_string()),
        "オーナーは常に候補に入る"
    );
    assert!(ids.contains(&named.id.to_string()));
    assert!(
        !ids.contains(&other.id.to_string()),
        "メンバー指定があるプロジェクトでは指定外を候補にしない"
    );
}

/// スコープは割り当て API と揃える。
///
/// 候補一覧は担当者を編集するためのもので、読むだけの主体に見せる情報ではない。
/// `read:task` だけの PAT で通ると、そのプロジェクトで担当者にできる利用者全員の
/// 名前とアイコン URL を列挙できてしまう（メンバー未指定の共有プロジェクトでは
/// テナント全体が返る）。
#[tokio::test]
async fn assignable_users_requires_the_same_scope_as_assigning() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;

    // 読み取り専用の PAT
    let read_only = issue_token(&app, tp.tenant_id, "read-only", &["read:task"]).await;
    let denied = app.get_with_bearer(&assignable_path, &read_only).await;
    assert_eq!(
        denied.status(),
        StatusCode::FORBIDDEN,
        "read:task だけの PAT には候補を見せない"
    );

    // 対照: 書き込みできる PAT なら読める（過剰拒否になっていないこと）
    let writable = issue_token(&app, tp.tenant_id, "writable", &["write:task"]).await;
    let allowed = app.get_with_bearer(&assignable_path, &writable).await;
    assert_eq!(allowed.status(), StatusCode::OK);
    let ids = user_ids(&json_body(allowed).await);
    assert!(ids.contains(&owner.id.to_string()));

    // 対照: セッションはスコープ検査を通る（UI は影響を受けない）
    let session = app.get_with_session(&assignable_path).await;
    assert_eq!(session.status(), StatusCode::OK);
}

/// `insert_user` が付ける username（TestUser は持っていないので id から組み立てる）。
fn username_of(user: &crate::common::TestUser) -> String {
    format!("test_{}", &user.id.to_string()[..8])
}

/// 名前で 1 人だけ引く形は読み取りでも通す。
///
/// 一覧の絞り込みは担当者を ID で指す必要があるので、名前解決が書き込み専用だと
/// 「タスクは読めるのに担当者で絞り込めない」状態になる。列挙ができるようには
/// ならないこと（名前を指定しない形は 403 のまま）を対にして見る。
#[tokio::test]
async fn assignable_users_resolves_one_name_for_read_only_tokens() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let owner_name = username_of(&owner);

    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let read_only = issue_token(&app, tp.tenant_id, "read-only", &["read:task"]).await;

    let resolved = app
        .get_with_bearer(
            &format!("{assignable_path}?username={owner_name}"),
            &read_only,
        )
        .await;
    assert_eq!(
        resolved.status(),
        StatusCode::OK,
        "read:task だけでも名前から ID は引ける"
    );
    assert_eq!(
        user_ids(&json_body(resolved).await),
        vec![owner.id.to_string()],
        "指定した 1 人だけを返す（列挙にならない）"
    );

    // 大文字小文字は無視する（CLI の突き合わせと揃える）
    let upper = app
        .get_with_bearer(
            &format!("{assignable_path}?username={}", owner_name.to_uppercase()),
            &read_only,
        )
        .await;
    assert_eq!(upper.status(), StatusCode::OK);
    assert_eq!(
        user_ids(&json_body(upper).await),
        vec![owner.id.to_string()]
    );

    // 知らない名前は空。存在しない利用者を候補として漏らさない
    let missing = app
        .get_with_bearer(
            &format!("{assignable_path}?username=nobody-here"),
            &read_only,
        )
        .await;
    assert_eq!(missing.status(), StatusCode::OK);
    assert!(
        json_body(missing)
            .await
            .as_array()
            .expect("user list")
            .is_empty(),
        "一致しなければ空で返す"
    );

    // 対照: 書き込みだけの PAT からも名前で引ける（過剰拒否になっていないこと）
    let writable = issue_token(&app, tp.tenant_id, "writable", &["write:task"]).await;
    let as_writer = app
        .get_with_bearer(
            &format!("{assignable_path}?username={owner_name}"),
            &writable,
        )
        .await;
    assert_eq!(as_writer.status(), StatusCode::OK);
}

/// `usernames` で一度に引ける名前の数の上限（payload の `ASSIGNABLE_USERNAMES_MAX` と同じ値）。
/// この試験の crate は payload に依らないので、値を写して持つ。
const ASSIGNABLE_USERNAMES_MAX: usize = 20;

/// 複数の名前を一度に引く形（`usernames`）。名前引き 1 件ずつと同じ答えを、一度に返す
/// （TASK-627）。読み取りでも通し、列挙にはならない。上限と、`username` との併用は 400。
#[tokio::test]
async fn assignable_users_resolves_many_names_at_once() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let editor = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let added = app
        .post_json_with_session(
            &format!("/v1/tenants/{}/members", tp.tenant_id),
            serde_json::json!({ "user_id": editor.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    let read_only = issue_token(&app, tp.tenant_id, "read-only", &["read:task"]).await;

    let one = |name: String| {
        let path = format!("{assignable_path}?username={name}");
        let token = read_only.clone();
        let app = &app;
        async move { user_ids(&json_body(app.get_with_bearer(&path, &token).await).await) }
    };
    let owner_name = username_of(&owner);
    let editor_name = username_of(&editor);

    // 大文字小文字を混ぜ、知らない名前と重複と空の区切りを含めても、一致した人だけを返す
    let many = app
        .get_with_bearer(
            &format!(
                "{assignable_path}?usernames={},nobody-here,{},,{}",
                owner_name.to_uppercase(),
                editor_name,
                owner_name
            ),
            &read_only,
        )
        .await;
    assert_eq!(
        many.status(),
        StatusCode::OK,
        "read:task だけでも複数の名前を引ける"
    );
    let mut got = user_ids(&json_body(many).await);
    got.sort();
    let mut expected = [
        one(owner_name.clone()).await,
        one(editor_name.clone()).await,
    ]
    .concat();
    expected.sort();
    assert_eq!(got, expected, "1 件ずつ引いた答えの和と同じ");
    assert_eq!(got.len(), 2);

    // 知らない名前だけなら空（存在しない利用者を候補として漏らさない）
    let missing = app
        .get_with_bearer(
            &format!("{assignable_path}?usernames=nobody-here"),
            &read_only,
        )
        .await;
    assert_eq!(missing.status(), StatusCode::OK);
    assert!(
        json_body(missing)
            .await
            .as_array()
            .expect("list")
            .is_empty()
    );

    // 上限ちょうどは通り、越えると 400（重複は一つに数える）
    let at_limit: Vec<String> = (0..ASSIGNABLE_USERNAMES_MAX)
        .map(|i| format!("nobody-{i}"))
        .collect();
    let mut with_dup = at_limit.clone();
    with_dup.push("NOBODY-0".into());
    let ok = app
        .get_with_bearer(
            &format!("{assignable_path}?usernames={}", with_dup.join(",")),
            &read_only,
        )
        .await;
    assert_eq!(
        ok.status(),
        StatusCode::OK,
        "上限ちょうど（重複を除いて）は通る"
    );
    let mut over = at_limit.clone();
    over.push("nobody-extra".into());
    let too_many = app
        .get_with_bearer(
            &format!("{assignable_path}?usernames={}", over.join(",")),
            &read_only,
        )
        .await;
    assert_eq!(too_many.status(), StatusCode::BAD_REQUEST);

    // 併用と、名前の無い usernames は 400
    for query in [
        format!("username={owner_name}&usernames={editor_name}"),
        "usernames=,,".to_string(),
    ] {
        let res = app
            .get_with_bearer(&format!("{assignable_path}?{query}"), &read_only)
            .await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{query}");
    }

    // 対照: 名前を付けない列挙は読み取りでは 403 のまま
    let listing = app.get_with_bearer(&assignable_path, &read_only).await;
    assert_eq!(listing.status(), StatusCode::FORBIDDEN);
}

/// 候補として返した利用者は、実際に担当者として割り当てられる
/// （候補一覧と割り当て API の規則がずれていないこと）。
#[tokio::test]
async fn assignable_users_can_actually_be_assigned() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let editor = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tenant_members_path = format!("/v1/tenants/{}/members", tp.tenant_id);
    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );
    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let added = app
        .post_json_with_session(
            &tenant_members_path,
            serde_json::json!({ "user_id": editor.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);

    let status_path = format!(
        "/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let status = app
        .post_json_with_session(
            &status_path,
            serde_json::json!({
                "name": "Backlog",
                "color": "#336699",
                "position": 0,
                "is_default": true
            }),
        )
        .await;
    assert_eq!(status.status(), StatusCode::CREATED);
    let status_id = json_body(status).await["id"]
        .as_str()
        .expect("status id")
        .to_string();

    let created = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({ "title": "担当者を付ける", "status_id": status_id }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let task_id = json_body(created).await["id"]
        .as_str()
        .expect("task id")
        .to_string();

    // 管理者でないメンバーとして、候補を読んでそのまま割り当てる
    app.reset_session_client();
    app.login_session(&editor.email, &editor.password).await;

    let list = app.get_with_session(&assignable_path).await;
    assert_eq!(list.status(), StatusCode::OK);
    let body = json_body(list).await;
    let candidate_id = body
        .as_array()
        .expect("user list")
        .iter()
        .find(|u| u["id"] == serde_json::json!(editor.id.to_string()))
        .expect("候補に自分が入る")["id"]
        .as_str()
        .expect("id")
        .to_string();

    let assigned = app
        .post_json_with_session(
            &format!("{tasks_path}/{task_id}/assignees"),
            serde_json::json!({ "user_id": candidate_id, "role": "assignee" }),
        )
        .await;
    assert_eq!(
        assigned.status(),
        StatusCode::CREATED,
        "候補として返した利用者は実際に割り当てられる"
    );
}

/// テナントでの部署・チームを所属行に直接入れる。
async fn set_org(app: &TestApp, tenant_id: Uuid, user_id: Uuid, department: &str, team: &str) {
    let mut member = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .one(&app.state.db)
        .await
        .expect("find tenant member")
        .expect("tenant member row")
        .into_active_model();
    member.department = Set(Some(department.to_string()));
    member.team = Set(Some(team.to_string()));
    member.update(&app.state.db).await.expect("update org");
}

/// 候補の中からその利用者の `(department, team)` を引く。
fn org_of(body: &serde_json::Value, user_id: Uuid) -> (serde_json::Value, serde_json::Value) {
    let user = body
        .as_array()
        .expect("user list")
        .iter()
        .find(|u| u["id"] == serde_json::json!(user_id.to_string()))
        .expect("候補に入る");
    (user["department"].clone(), user["team"].clone())
}

/// 候補には、このテナントでの部署・チームが付く。未設定の人は null（オーナーも未設定なら null）。
/// 名前引きの経路も同じ形で返す。部署を見て担当者をまとめて選ぶ UI の入力になる。
#[tokio::test]
async fn assignable_users_carry_department_and_team() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let unset = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tenant_members_path = format!("/v1/tenants/{}/members", tp.tenant_id);
    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    for user in [&member, &unset] {
        let added = app
            .post_json_with_session(
                &tenant_members_path,
                serde_json::json!({ "user_id": user.id, "role": "Member" }),
            )
            .await;
        assert_eq!(added.status(), StatusCode::CREATED);
    }
    set_org(&app, tp.tenant_id, member.id, "開発部", "基盤").await;

    let list = app.get_with_session(&assignable_path).await;
    assert_eq!(list.status(), StatusCode::OK);
    let body = json_body(list).await;
    assert_eq!(
        org_of(&body, member.id),
        (serde_json::json!("開発部"), serde_json::json!("基盤"))
    );
    let null = (serde_json::Value::Null, serde_json::Value::Null);
    assert_eq!(org_of(&body, unset.id), null, "未設定の人は null");
    assert_eq!(org_of(&body, owner.id), null, "未設定のオーナーは null");

    let resolved = app
        .get_with_session(&format!(
            "{assignable_path}?username={}",
            username_of(&member)
        ))
        .await;
    assert_eq!(resolved.status(), StatusCode::OK);
    assert_eq!(
        org_of(&json_body(resolved).await, member.id),
        (serde_json::json!("開発部"), serde_json::json!("基盤")),
        "名前引きも同じ形で返す"
    );

    // 対照: 管理者でないテナントメンバーも読める（プロフィールと同じ。過剰拒否でないこと）
    app.reset_session_client();
    app.login_session(&unset.email, &unset.password).await;
    let as_member = app.get_with_session(&assignable_path).await;
    assert_eq!(as_member.status(), StatusCode::OK);
    assert_eq!(
        org_of(&json_body(as_member).await, member.id),
        (serde_json::json!("開発部"), serde_json::json!("基盤"))
    );
}

/// 部署・チームはプロフィール API が読める主体にだけ返す。
///
/// 候補一覧は客分・`write:task` だけの PAT・`read:task` だけの PAT（名前引き）も通る。
/// そのまま返すと、プロフィールでは 403 になる主体がテナント内の所属を読めてしまう。
/// 候補そのものは今までどおり返す（担当者の編集を止めない）。
#[tokio::test]
async fn assignable_users_hide_org_from_principals_who_cannot_read_profiles() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let guest = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let tenant_members_path = format!("/v1/tenants/{}/members", tp.tenant_id);
    let project_members_path = format!(
        "/v1/tenants/{}/projects/{}/members",
        tp.tenant_id, tp.project_id
    );
    let assignable_path = format!(
        "/v1/tenants/{}/projects/{}/assignable-users",
        tp.tenant_id, tp.project_id
    );

    app.reset_session_client();
    app.login_session(&owner.email, &owner.password).await;
    let added = app
        .post_json_with_session(
            &tenant_members_path,
            serde_json::json!({ "user_id": member.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    set_org(&app, tp.tenant_id, member.id, "開発部", "基盤").await;
    // オーナーの所属はテナントの行にあるので、読めない主体からの隠し方も別に確かめる
    let owner_org = app
        .put_json_with_session(
            &format!("{tenant_members_path}/{}", owner.id),
            serde_json::json!({ "department": "経営企画", "team": "役員" }),
        )
        .await;
    assert_eq!(owner_org.status(), StatusCode::OK);
    // 客分: テナントに所属行が無く、このプロジェクトに名指しされただけの人
    for user in [&member, &guest] {
        let named = app
            .post_json_with_session(
                &project_members_path,
                serde_json::json!({ "user_id": user.id, "role": "Member" }),
            )
            .await;
        assert_eq!(named.status(), StatusCode::CREATED);
    }

    let null = (serde_json::Value::Null, serde_json::Value::Null);
    let visible = (serde_json::json!("開発部"), serde_json::json!("基盤"));

    let write_only = issue_token(&app, tp.tenant_id, "write-only", &["write:task"]).await;
    let list = app.get_with_bearer(&assignable_path, &write_only).await;
    assert_eq!(list.status(), StatusCode::OK, "候補そのものは読める");
    let body = json_body(list).await;
    assert_eq!(
        org_of(&body, member.id),
        null,
        "read:tenant の無い PAT には所属を見せない"
    );
    assert_eq!(
        org_of(&body, owner.id),
        null,
        "オーナーの所属も read:tenant の無い PAT には見せない"
    );

    let read_only = issue_token(&app, tp.tenant_id, "read-only", &["read:task"]).await;
    let resolved = app
        .get_with_bearer(
            &format!("{assignable_path}?username={}", username_of(&member)),
            &read_only,
        )
        .await;
    assert_eq!(resolved.status(), StatusCode::OK);
    assert_eq!(
        org_of(&json_body(resolved).await, member.id),
        null,
        "名前引きからも所属は読めない"
    );

    // プロジェクト限定の PAT はテナント全体の口に入れない。ここで 403 に倒すと候補まで読めなくなる
    let bound = app
        .post_json_with_session(
            "/v1/personal_tokens",
            serde_json::json!({
                "name": "bound",
                "tenant_ids": [tp.tenant_id],
                "scopes": ["write:task", "read:tenant"],
                "project_ids": [tp.project_id],
            }),
        )
        .await;
    assert_eq!(bound.status(), StatusCode::CREATED);
    let bound = json_body(bound).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let list = app.get_with_bearer(&assignable_path, &bound).await;
    assert_eq!(list.status(), StatusCode::OK, "候補そのものは読める");
    assert_eq!(
        org_of(&json_body(list).await, member.id),
        null,
        "プロジェクト限定の PAT には所属を見せない"
    );

    // 対照: read:tenant があるテナント全体の PAT には返す
    let both = issue_token(&app, tp.tenant_id, "both", &["write:task", "read:tenant"]).await;
    let list = app.get_with_bearer(&assignable_path, &both).await;
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(org_of(&json_body(list).await, member.id), visible);

    app.reset_session_client();
    app.login_session(&guest.email, &guest.password).await;
    let list = app.get_with_session(&assignable_path).await;
    assert_eq!(list.status(), StatusCode::OK, "客分も候補そのものは読める");
    assert_eq!(
        org_of(&json_body(list).await, member.id),
        null,
        "客分には所属を見せない"
    );
}
