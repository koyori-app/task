// テストケースの一覧（表示用 ID で一度に引く口と、今の三本の「見えるか」の同値）
//
// 今の三本は、テナント一覧で `display_id` を、プロジェクト一覧でキーを解いてから、タスクを取得する。
// 新しい口は一度で引く。各場合で、三本が描くタスク（描かなければ None）と、新しい口が返すタスクが
// 一致すること、新しい口は見えないとき必ず 404 であることを見る。
//
// - テナントの `display_id` が無い → どちらも見えない
// - テナントはあるが入れない → どちらも見えない。新しい口の答えは、無い `display_id` と同じ（存在を漏らさない）
// - プロジェクトのキーが無い → どちらも見えない
// - 入れないプロジェクト（継承なし・指定なし）→ どちらも見えない。答えは、無いキーと同じ
// - 客分・明示の指定あり → どちらも見える。客分・別のプロジェクトだけ指定 → どちらも見えない
// - 同じキーが別のテナントにある → どちらも URL のテナントの方
// - 個人プロジェクト → どちらも見えない（既知の差: タスク取得を UUID で撃てば持ち主には見える）
// - タスクが無い・消された → どちらも見えない。UUID の形でも引ける
// - 2FA を強制するテナントで 2FA 未設定 → どちらも見えない
// - テナントを作り直して同じ `display_id` を使った → どちらも新しい方
// - PAT: 制限なし → どちらも見える。別テナントに結んだ → どちらも見えない。`read:task` 無し → どちらも見えない
//   （新しい口は 403）。プロジェクト制限付き → 既知の差: 三本は 2 本目の一覧で 403 になり見えず、新しい口は
//   タスク取得と同じく見える
// - セッション無し → どちらも見えない（新しい口は 401）
//
// SSR の時間切れ（3000 ms）は frontend の data hook の単体試験で見る。
//! 表示用 ID で一度にタスクを引く口と、今の三本（テナント一覧 → プロジェクト一覧 → タスク取得）の同値。

use crate::common::{
    TestApp, TestUser, ensure_tenant_member_for_project, execute_sql, stop_inheriting,
};
use entity::scopes::Scope;
use entity::{projects, tenants};
use reqwest::StatusCode;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::Value;
use uuid::Uuid;

/// 要求の資格情報。
#[derive(Clone, Copy)]
enum Who<'a> {
    Session,
    Bearer(&'a str),
    Nobody,
}

struct World {
    app: TestApp,
    owner: TestUser,
    tenant_id: Uuid,
    display_id: String,
    project_id: Uuid,
    key: String,
    task_id: Uuid,
    task_key: String,
}

async fn get(app: &TestApp, who: Who<'_>, path: &str) -> reqwest::Response {
    match who {
        Who::Session => app.get_with_session(path).await,
        Who::Bearer(token) => app.get_with_bearer(path, token).await,
        Who::Nobody => app.get(path).await,
    }
}

/// 今の三本が描くタスク（途中で落ちれば None）。SSR の data hook と同じ順に解く。
async fn three(
    app: &TestApp,
    who: Who<'_>,
    display_id: &str,
    key: &str,
    task: &str,
) -> Option<Uuid> {
    let res = get(app, who, "/v1/tenants").await;
    if res.status() != StatusCode::OK {
        return None;
    }
    let body: Value = res.json().await.ok()?;
    let tenants = body
        .as_array()
        .cloned()
        .or_else(|| body["tenants"].as_array().cloned())?;
    let tenant_id = tenants.iter().find(|t| t["display_id"] == display_id)?["id"]
        .as_str()?
        .to_string();
    let res = get(app, who, &format!("/v1/tenants/{tenant_id}/projects")).await;
    if res.status() != StatusCode::OK {
        return None;
    }
    let projects: Value = res.json().await.ok()?;
    let project_id = projects.as_array()?.iter().find(|p| p["key"] == key)?["id"]
        .as_str()?
        .to_string();
    let res = get(
        app,
        who,
        &format!("/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{task}"),
    )
    .await;
    if res.status() != StatusCode::OK {
        return None;
    }
    let task: Value = res.json().await.ok()?;
    task["id"].as_str()?.parse().ok()
}

fn one_path(display_id: &str, key: &str, task: &str) -> String {
    format!("/v1/tenants/by-display-id/{display_id}/projects/by-key/{key}/tasks/{task}")
}

/// 新しい口の答え（status・返したタスク・本文）。
async fn one(
    app: &TestApp,
    who: Who<'_>,
    display_id: &str,
    key: &str,
    task: &str,
) -> (StatusCode, Option<Uuid>, String) {
    let res = get(app, who, &one_path(display_id, key, task)).await;
    let status = res.status();
    let text = res.text().await.expect("body");
    let id = (status == StatusCode::OK)
        .then(|| serde_json::from_str::<Value>(&text).ok())
        .flatten()
        .and_then(|v| v["id"].as_str().and_then(|s| s.parse().ok()));
    (status, id, text)
}

/// 三本と新しい口が、ともに `expected` を描くこと。見えないなら新しい口は `hidden_status`。
async fn assert_same_with(
    app: &TestApp,
    who: Who<'_>,
    case: &str,
    target: (&str, &str, &str),
    expected: Option<Uuid>,
    hidden_status: StatusCode,
) {
    let (display_id, key, task) = target;
    assert_eq!(
        three(app, who, display_id, key, task).await,
        expected,
        "{case}: 三本"
    );
    let (status, id, body) = one(app, who, display_id, key, task).await;
    assert_eq!(id, expected, "{case}: 新しい口 {status} {body}");
    if expected.is_none() {
        assert_eq!(status, hidden_status, "{case}: 新しい口の status {body}");
        // 道の無い 404（本文が空）と取り違えない: 口が答えた誤りの本文であること
        assert!(
            body.contains("\"message\""),
            "{case}: 口の誤りの本文 {body}"
        );
    }
}

async fn assert_same(
    app: &TestApp,
    who: Who<'_>,
    case: &str,
    target: (&str, &str, &str),
    expected: Option<Uuid>,
) {
    assert_same_with(app, who, case, target, expected, StatusCode::NOT_FOUND).await;
}

/// 新しい口の答えが、二つの場所で区別できないこと（status も本文も同じ）。
async fn assert_indistinguishable(
    app: &TestApp,
    who: Who<'_>,
    case: &str,
    a: (&str, &str, &str),
    b: (&str, &str, &str),
) {
    let (sa, _, ba) = one(app, who, a.0, a.1, a.2).await;
    let (sb, _, bb) = one(app, who, b.0, b.1, b.2).await;
    assert_eq!((sa, ba), (sb, bb), "{case}: 在る物と在らぬ物で答えが違う");
}

async fn names(app: &TestApp, tenant_id: Uuid, project_id: Uuid) -> (String, String) {
    let tenant = tenants::Entity::find_by_id(tenant_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    let project = projects::Entity::find_by_id(project_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap();
    (tenant.display_id, project.key)
}

/// 今のセッションでタスクを作り、id と `KEY-N` を返す。
async fn create_task(
    app: &TestApp,
    tenant_id: Uuid,
    project_id: Uuid,
    key: &str,
) -> (Uuid, String) {
    let base = format!("/v1/tenants/{tenant_id}/projects/{project_id}");
    let statuses: Value = app
        .get_with_session(&format!("{base}/statuses"))
        .await
        .json()
        .await
        .expect("statuses json");
    let list = statuses
        .as_array()
        .cloned()
        .or_else(|| statuses["statuses"].as_array().cloned())
        .expect("statuses");
    // 直に入れたプロジェクトには状態が無いので、一つ作る
    let status_id = match list.first() {
        Some(status) => status["id"].clone(),
        None => {
            let res = app
                .post_json_with_session(
                    &format!("{base}/statuses"),
                    serde_json::json!({ "name": "Todo", "color": "#336699", "position": 0, "is_default": true }),
                )
                .await;
            assert_eq!(res.status(), StatusCode::CREATED);
            res.json::<Value>().await.expect("status json")["id"].clone()
        }
    };
    let res = app
        .post_json_with_session(
            &format!("{base}/tasks"),
            serde_json::json!({ "title": "見るタスク", "status_id": status_id, "description": "本文" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let task: Value = res.json().await.expect("task json");
    (
        task["id"].as_str().unwrap().parse().unwrap(),
        format!("{key}-{}", task["seq_id"]),
    )
}

async fn world() -> World {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let (display_id, key) = names(&app, tp.tenant_id, tp.project_id).await;
    let (task_id, task_key) = create_task(&app, tp.tenant_id, tp.project_id, &key).await;
    World {
        app,
        owner,
        tenant_id: tp.tenant_id,
        display_id,
        project_id: tp.project_id,
        key,
        task_id,
        task_key,
    }
}

impl World {
    fn target(&self) -> (&str, &str, &str) {
        (&self.display_id, &self.key, &self.task_key)
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    async fn login_owner(&mut self) {
        let owner = self.owner.clone();
        self.login(&owner).await;
    }

    /// テナントメンバー（Member）を一人足して返す。
    async fn member(&self) -> TestUser {
        let user = self.app.insert_user(false, false).await;
        ensure_tenant_member_for_project(&self.app.state.db, self.project_id, user.id).await;
        user
    }

    /// 同じテナントに、別のキーのプロジェクトとタスクを作る（`(project_id, key, task_id, task_key)`）。
    async fn second_project(&mut self) -> (Uuid, String, Uuid, String) {
        let id = Uuid::new_v4();
        let key = format!("Q{}", id.to_string()[..8].to_uppercase());
        insert_project(&self.app, self.tenant_id, id, &key).await;
        self.login_owner().await;
        let (task_id, task_key) = create_task(&self.app, self.tenant_id, id, &key).await;
        (id, key, task_id, task_key)
    }
}

async fn insert_project(app: &TestApp, tenant_id: Uuid, id: Uuid, key: &str) {
    projects::ActiveModel {
        id: Set(id),
        name: Set("another".into()),
        description: Set(String::new()),
        tenant_id: Set(tenant_id),
        icon_emoji: Set(None),
        icon_url: Set(None),
        icon_storage_key: Set(None),
        key: Set(key.to_string()),
        personal_owner_id: Set(None),
        inherit_tenant_members: Set(true),
        default_status_id: Set(None),
        default_done_status_id: Set(None),
        is_public: Set(false),
        public_attachments: Set(false),
        public_reviews: Set(false),
        auto_progress_on_done: Set(false),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project");
}

#[tokio::test]
async fn the_owner_sees_the_task_by_key_and_by_uuid() {
    let w = world().await;
    assert_same(&w.app, Who::Session, "キー", w.target(), Some(w.task_id)).await;
    let uuid = w.task_id.to_string();
    assert_same(
        &w.app,
        Who::Session,
        "UUID",
        (&w.display_id, &w.key, &uuid),
        Some(w.task_id),
    )
    .await;
    // 解いたテナントの ID も返す
    let res = w
        .app
        .get_with_session(&one_path(&w.display_id, &w.key, &w.task_key))
        .await;
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["tenant_id"], w.tenant_id.to_string());
    assert_eq!(body["project_id"], w.project_id.to_string());
}

#[tokio::test]
async fn a_missing_tenant_or_project_key_is_hidden() {
    let w = world().await;
    let missing = format!("nope-{}", &Uuid::new_v4().to_string()[..8]);
    assert_same(
        &w.app,
        Who::Session,
        "無い display_id",
        (&missing, &w.key, &w.task_key),
        None,
    )
    .await;
    assert_same(
        &w.app,
        Who::Session,
        "無いキー",
        (&w.display_id, "ZZNOPE", &w.task_key),
        None,
    )
    .await;
}

#[tokio::test]
async fn a_tenant_the_user_cannot_enter_is_hidden_and_does_not_leak() {
    let mut w = world().await;
    let stranger = w.app.insert_user(false, false).await;
    w.login(&stranger).await;
    assert_same(&w.app, Who::Session, "入れぬテナント", w.target(), None).await;
    let missing = format!("nope-{}", &Uuid::new_v4().to_string()[..8]);
    assert_indistinguishable(
        &w.app,
        Who::Session,
        "テナント",
        w.target(),
        (&missing, &w.key, &w.task_key),
    )
    .await;
}

#[tokio::test]
async fn a_project_the_member_cannot_enter_is_hidden_and_does_not_leak() {
    let mut w = world().await;
    let member = w.member().await;
    w.login(&member).await;
    // 対照: 継承している間は見える
    assert_same(
        &w.app,
        Who::Session,
        "継承あり",
        w.target(),
        Some(w.task_id),
    )
    .await;
    stop_inheriting(&w.app.state.db, w.project_id).await;
    assert_same(&w.app, Who::Session, "継承なし・指定なし", w.target(), None).await;
    assert_indistinguishable(
        &w.app,
        Who::Session,
        "プロジェクト",
        w.target(),
        (&w.display_id, "ZZNOPE", &w.task_key),
    )
    .await;
}

#[tokio::test]
async fn a_guest_sees_only_the_project_named_for_them() {
    let mut w = world().await;
    let (_, other_key, other_task, other_task_key) = w.second_project().await;
    let guest = w.app.insert_user(false, false).await;
    // 客分の作り方は既存の唯一の経路: テナントへ足す → プロジェクトへ明示 → テナントから外す
    let members = format!("/v1/tenants/{}/members", w.tenant_id);
    let added = w
        .app
        .post_json_with_session(
            &members,
            serde_json::json!({ "user_id": guest.id, "role": "Member" }),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);
    let assigned = w
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/members",
                w.tenant_id, w.project_id
            ),
            serde_json::json!({ "user_id": guest.id, "role": "Member" }),
        )
        .await;
    assert_eq!(assigned.status(), StatusCode::CREATED);
    stop_inheriting(&w.app.state.db, w.project_id).await;
    let removed = w
        .app
        .delete_with_session(&format!("{members}/{}", guest.id))
        .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);

    w.login(&guest).await;
    assert_same(
        &w.app,
        Who::Session,
        "客分・明示",
        w.target(),
        Some(w.task_id),
    )
    .await;
    assert_same(
        &w.app,
        Who::Session,
        "客分・別のプロジェクト",
        (&w.display_id, &other_key, &other_task_key),
        None,
    )
    .await;
    let _ = other_task;
}

#[tokio::test]
async fn the_same_key_in_another_tenant_does_not_mix() {
    let mut w = world().await;
    let other_tenant = crate::common::insert_tenant(&w.app.state.db, w.owner.id).await;
    let other_project = Uuid::new_v4();
    insert_project(&w.app, other_tenant, other_project, &w.key).await;
    w.login_owner().await;
    let (other_task, other_task_key) =
        create_task(&w.app, other_tenant, other_project, &w.key).await;
    assert_eq!(other_task_key, w.task_key, "同じキー・同じ番号");
    let (other_display, _) = names(&w.app, other_tenant, other_project).await;
    assert_same(
        &w.app,
        Who::Session,
        "URL のテナント",
        w.target(),
        Some(w.task_id),
    )
    .await;
    assert_same(
        &w.app,
        Who::Session,
        "別のテナント",
        (&other_display, &w.key, &w.task_key),
        Some(other_task),
    )
    .await;
}

/// 既知の差: タスク取得を UUID で撃てば、個人プロジェクトの持ち主には見える
#[tokio::test]
async fn a_personal_project_is_hidden_in_both() {
    let w = world().await;
    let personal: Value = w
        .app
        .get_with_session(&format!(
            "/v1/tenants/{}/users/me/personal-project",
            w.tenant_id
        ))
        .await
        .json()
        .await
        .expect("personal project json");
    let project_id: Uuid = personal["id"].as_str().unwrap().parse().unwrap();
    let key = personal["key"].as_str().unwrap().to_string();
    let (task_id, task_key) = create_task(&w.app, w.tenant_id, project_id, &key).await;
    assert_same(
        &w.app,
        Who::Session,
        "個人プロジェクト",
        (&w.display_id, &key, &task_key),
        None,
    )
    .await;
    let direct = w
        .app
        .get_with_session(&format!(
            "/v1/tenants/{}/projects/{project_id}/tasks/{task_id}",
            w.tenant_id
        ))
        .await;
    assert_eq!(direct.status(), StatusCode::OK, "タスク取得は今のまま");
}

#[tokio::test]
async fn a_missing_or_deleted_task_is_hidden() {
    let w = world().await;
    let missing = format!("{}-9999", w.key);
    assert_same(
        &w.app,
        Who::Session,
        "無い番号",
        (&w.display_id, &w.key, &missing),
        None,
    )
    .await;
    assert_same(
        &w.app,
        Who::Session,
        "形の違う ID",
        (&w.display_id, &w.key, "nope"),
        None,
    )
    .await;
    let deleted = w
        .app
        .delete_with_session(&format!(
            "/v1/tenants/{}/projects/{}/tasks/{}",
            w.tenant_id, w.project_id, w.task_id
        ))
        .await;
    assert!(deleted.status().is_success(), "{}", deleted.status());
    assert_same(&w.app, Who::Session, "消したタスク", w.target(), None).await;
}

#[tokio::test]
async fn enforced_two_factor_hides_the_task() {
    let mut w = world().await;
    let member = w.member().await;
    w.login(&member).await;
    assert_same(
        &w.app,
        Who::Session,
        "2FA の強制の前",
        w.target(),
        Some(w.task_id),
    )
    .await;
    execute_sql(
        &w.app.state.db,
        "UPDATE tenants SET require_2fa = true WHERE id = $1",
        vec![w.tenant_id.into()],
    )
    .await;
    assert_same(&w.app, Who::Session, "2FA 未設定", w.target(), None).await;
}

#[tokio::test]
async fn a_recreated_tenant_with_the_same_display_id_resolves_to_the_new_one() {
    let mut w = world().await;
    // 古いテナントを消した後と同じく、表示用 ID を空ける
    execute_sql(
        &w.app.state.db,
        "UPDATE tenants SET display_id = $1 WHERE id = $2",
        vec![
            format!("old-{}", &w.tenant_id.to_string()[..8]).into(),
            w.tenant_id.into(),
        ],
    )
    .await;
    let new_tenant = crate::common::insert_tenant(&w.app.state.db, w.owner.id).await;
    execute_sql(
        &w.app.state.db,
        "UPDATE tenants SET display_id = $1 WHERE id = $2",
        vec![w.display_id.clone().into(), new_tenant.into()],
    )
    .await;
    let new_project = Uuid::new_v4();
    insert_project(&w.app, new_tenant, new_project, &w.key).await;
    w.login_owner().await;
    let (new_task, new_task_key) = create_task(&w.app, new_tenant, new_project, &w.key).await;
    assert_same(
        &w.app,
        Who::Session,
        "作り直した方",
        (&w.display_id, &w.key, &new_task_key),
        Some(new_task),
    )
    .await;
}

#[tokio::test]
async fn personal_tokens_follow_the_same_rules_with_one_known_difference() {
    let w = world().await;
    let read = vec![Scope::ReadTenant, Scope::ReadProject, Scope::ReadTask];
    let open = w
        .app
        .insert_pat(w.owner.id, w.tenant_id, read.clone(), None)
        .await;
    assert_same(
        &w.app,
        Who::Bearer(&open),
        "PAT 制限なし",
        w.target(),
        Some(w.task_id),
    )
    .await;

    let other_tenant = crate::common::insert_tenant(&w.app.state.db, w.owner.id).await;
    let elsewhere = w
        .app
        .insert_pat(w.owner.id, other_tenant, read.clone(), None)
        .await;
    assert_same(
        &w.app,
        Who::Bearer(&elsewhere),
        "PAT 別テナント",
        w.target(),
        None,
    )
    .await;

    let no_task_scope = w
        .app
        .insert_pat(
            w.owner.id,
            w.tenant_id,
            vec![Scope::ReadTenant, Scope::ReadProject],
            None,
        )
        .await;
    // scope は表示用 ID を引く前に見るので、403 でも存在は漏れない
    assert_same_with(
        &w.app,
        Who::Bearer(&no_task_scope),
        "PAT read:task 無し",
        w.target(),
        None,
        StatusCode::FORBIDDEN,
    )
    .await;

    // 既知の差: 三本は 2 本目のプロジェクト一覧（テナント全体の口）で 403 になる。新しい口はタスク取得と
    // 同じ判定なので、許されたプロジェクトなら見える
    let limited = w
        .app
        .insert_pat(
            w.owner.id,
            w.tenant_id,
            read.clone(),
            Some(vec![w.project_id]),
        )
        .await;
    let (display_id, key, task) = w.target();
    assert_eq!(
        three(&w.app, Who::Bearer(&limited), display_id, key, task).await,
        None
    );
    let (status, id, _) = one(&w.app, Who::Bearer(&limited), display_id, key, task).await;
    assert_eq!((status, id), (StatusCode::OK, Some(w.task_id)));
    let direct = w
        .app
        .get_with_bearer(
            &format!(
                "/v1/tenants/{}/projects/{}/tasks/{}",
                w.tenant_id, w.project_id, w.task_key
            ),
            &limited,
        )
        .await;
    assert_eq!(direct.status(), StatusCode::OK, "タスク取得と揃う");
    let (_, other_key, _, other_task_key) = {
        let mut w = w;
        let r = w.second_project().await;
        let display_id = w.display_id.clone();
        assert_same(
            &w.app,
            Who::Bearer(&limited),
            "PAT 制限の外のプロジェクト",
            (&display_id, &r.1, &r.3),
            None,
        )
        .await;
        r
    };
    let _ = (other_key, other_task_key);
}

#[tokio::test]
async fn no_session_is_hidden_in_both() {
    let mut w = world().await;
    // ログインした cookie を捨てる
    w.app.reset_session_client();
    assert_same_with(
        &w.app,
        Who::Nobody,
        "セッション無し",
        w.target(),
        None,
        StatusCode::UNAUTHORIZED,
    )
    .await;
}
