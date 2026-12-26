// テストケースの一覧
// - bot が Webhook を消せない（403）と、解除は 200 `webhook_removed: false` で、連携の状態に残った Webhook
//   （インスタンス・プロジェクト・宛先）が出る。解除できる人が GitLab の認可を通すと、その人のトークンで
//   その Webhook を消し、設定画面へ `gitlab_webhook=removed` で戻る。選択トークンは作らない。控えは消える
// - bot が消せたときは控えを作らない
// - 利用者のトークンでも 403 のときは `gitlab_error=webhook_not_removed` で戻り、控えは残る。404 は、同じ
//   資格情報でプロジェクトが読め（id が同じ）、役が Maintainer 以上と読めたときだけ消せたと同じ。読めない（404）・
//   役が 30・役が無い（管理者で member でない）・読みの 5xx と 429・id の違いは消せない側（利用者と bot の両方）
// - 控えが無い（消した後・期限切れ）ときは認可を始めず 404
// - 解除できない人は認可を始められず、状態にも控えは出ない。認可の後に権限を外されたら callback で断り、消さない。
//   ほかの人の state は使えない
// - 連携の認可の state では Webhook を消さず、消すための state では選択トークンを作らない
// - 同じプロジェクトをもう一度連携しても、古い控えでは古い Webhook だけを消す（新しい Webhook は消さない）
// - 控えのインスタンスが許可の一覧から外れていれば、認可を始めず（400）、通信しない
// - 利用者のトークンは、応答・リダイレクト先・Redis の控えと state に出ない
//
//! 解除のときに bot で消せなかった GitLab の Webhook を、解除できる人の GitLab の認可で消す。

use crate::common::gitlab::{
    GITLAB_BOT_TOKEN, GITLAB_USER_TOKEN, GITLAB_WEBHOOK_BASE_URL, GitlabMock, user_auth,
};
use crate::common::{TestApp, TestTenantProject, TestUser, insert_gitlab_integration};
use entity::tenant_members::{self, TenantRole};
use reqwest::StatusCode;
use sea_orm::{ActiveModelTrait, ActiveValue::Set};
use serde_json::Value;
use service::gitlab::client::AccessLevel;
use service::gitlab::install_state::{self, LeftHook};
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, ResponseTemplate};

const REPO_ID: i64 = 4242;
/// `insert_gitlab_integration` は Webhook の id を `repo_id + 1` にする
const HOOK_ID: i64 = REPO_ID + 1;

struct Setup {
    app: TestApp,
    mock: GitlabMock,
    owner: TestUser,
    tp: TestTenantProject,
}

fn base(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/gitlab",
        tp.tenant_id, tp.project_id
    )
}

async fn setup() -> Setup {
    let mock = GitlabMock::start().await;
    mock.mount_token_exchange().await;
    let mut app = TestApp::new_with_gitlab(&mock.url).await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    Setup {
        app,
        mock,
        owner,
        tp,
    }
}

fn hook_path(mock: &GitlabMock, hook_id: i64) -> String {
    mock.api(&format!("/projects/{REPO_ID}/hooks/{hook_id}"))
}

impl Setup {
    /// 連携の行を入れる（Webhook の id は `repo_id + 1`）。
    async fn link(&self, repo_id: i64) -> Uuid {
        insert_gitlab_integration(
            &self.app.state.db,
            self.tp.project_id,
            &self.mock.url,
            "group/sub",
            "app",
            repo_id,
            self.owner.id,
        )
        .await
        .id
    }

    /// 削除の口。bot の要求には `bot`、利用者の要求には `user` の状態を返す。
    async fn mount_delete(&self, hook_id: i64, bot: u16, user: u16) {
        Mock::given(method("DELETE"))
            .and(path(hook_path(&self.mock, hook_id)))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(bot))
            .mount(&self.mock.server)
            .await;
        Mock::given(method("DELETE"))
            .and(path(hook_path(&self.mock, hook_id)))
            .and(header("authorization", user_auth().as_str()))
            .respond_with(ResponseTemplate::new(user))
            .mount(&self.mock.server)
            .await;
    }

    /// 届いた削除の要求の、資格情報の種別（`bot` か `user`）の列。
    async fn deletes(&self, hook_id: i64) -> Vec<&'static str> {
        self.mock
            .server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| {
                r.method.as_str() == "DELETE" && r.url.path() == hook_path(&self.mock, hook_id)
            })
            .map(|r| {
                if r.headers.get("private-token").is_some() {
                    "bot"
                } else {
                    "user"
                }
            })
            .collect()
    }

    async fn disconnect(&self) -> Value {
        let res = self
            .app
            .delete_with_session(&format!("{}/integration", base(&self.tp)))
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        res.json().await.expect("disconnect json")
    }

    async fn integration(&self) -> Value {
        let res = self
            .app
            .get(&format!("{}/integration", base(&self.tp)))
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        res.json().await.expect("integration json")
    }

    async fn start_removal(&self) -> reqwest::Response {
        self.app
            .get(&format!("{}/left-webhook/authorize", base(&self.tp)))
            .await
    }

    /// 認可を始め、URL の state を返す。
    async fn removal_state(&self) -> String {
        let res = self.start_removal().await;
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = res.json().await.expect("authorize json");
        state_of(body["url"].as_str().expect("url"))
    }

    /// callback を撃ち、リダイレクト先を返す（失敗は状態を返す）。
    async fn callback(&self, state: &str) -> Result<String, StatusCode> {
        let res = self
            .app
            .get(&format!("/v1/gitlab/callback?state={state}&code=the-code"))
            .await;
        if !crate::common::is_redirect(res.status()) {
            return Err(res.status());
        }
        Ok(res
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .expect("location")
            .to_string())
    }

    async fn redis_values(&self) -> Vec<String> {
        let mut conn = self.app.state.redis_client.conn.acquire().await.unwrap();
        let keys: Vec<String> = redis::cmd("KEYS")
            .arg("gitlab_*")
            .query_async(&mut conn)
            .await
            .unwrap();
        let mut values = Vec::new();
        for key in keys {
            let value: Option<String> = redis::cmd("GET")
                .arg(&key)
                .query_async(&mut conn)
                .await
                .unwrap_or(None);
            values.extend(value);
        }
        values
    }

    async fn add_member(&mut self, role: TenantRole) -> TestUser {
        let user = self.app.insert_user(false, false).await;
        tenant_members::ActiveModel {
            id: Set(Uuid::new_v4()),
            tenant_id: Set(self.tp.tenant_id),
            user_id: Set(user.id),
            role: Set(role),
            department: Set(None),
            position: Set(None),
            team: Set(None),
        }
        .insert(&self.app.state.db)
        .await
        .expect("insert member");
        user
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }
}

fn state_of(url: &str) -> String {
    Url::parse(url)
        .expect("authorize url")
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.to_string())
        .expect("state")
}

fn assert_no_secret(text: &str) {
    for secret in [GITLAB_USER_TOKEN, GITLAB_BOT_TOKEN] {
        assert!(!text.contains(secret), "secret leaked: {text}");
    }
}

#[tokio::test]
async fn a_hook_the_bot_cannot_delete_is_removed_with_the_users_authorization() {
    let s = setup().await;
    let row_id = s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 403, 204).await;

    let body = s.disconnect().await;
    assert_eq!(body["webhook_removed"], false);
    assert_eq!(s.deletes(HOOK_ID).await, vec!["bot"]);
    let state = s.integration().await;
    assert_eq!(state["connected"], false);
    assert_eq!(
        state["left_webhook"],
        serde_json::json!({
            "host_url": s.mock.url,
            "repo_path": "group/sub/app",
            "webhook_url": format!("{GITLAB_WEBHOOK_BASE_URL}/{row_id}"),
        })
    );

    let location = s
        .callback(&s.removal_state().await)
        .await
        .expect("redirect");
    assert!(location.contains("gitlab_webhook=removed"), "{location}");
    assert!(
        !location.contains("gitlab_select"),
        "選択トークンを作らない: {location}"
    );
    assert_no_secret(&location);
    assert_eq!(s.deletes(HOOK_ID).await, vec!["bot", "user"]);
    assert!(s.integration().await.get("left_webhook").is_none());
    // 控えは消えたので、もう一度は始められない
    assert_eq!(s.start_removal().await.status(), StatusCode::NOT_FOUND);
    for value in s.redis_values().await {
        assert_no_secret(&value);
    }
}

#[tokio::test]
async fn a_hook_the_bot_deletes_leaves_nothing_to_remove() {
    let s = setup().await;
    s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 204, 204).await;
    assert_eq!(s.disconnect().await["webhook_removed"], true);
    assert!(s.integration().await.get("left_webhook").is_none());
    assert_eq!(s.start_removal().await.status(), StatusCode::NOT_FOUND);
    assert_eq!(s.deletes(HOOK_ID).await, vec!["bot"]);
}

#[tokio::test]
async fn the_users_own_403_keeps_the_note_and_404_counts_as_removed() {
    let s = setup().await;
    s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 403, 403).await;
    s.disconnect().await;
    let location = s
        .callback(&s.removal_state().await)
        .await
        .expect("redirect");
    assert!(
        location.contains("gitlab_error=webhook_not_removed"),
        "{location}"
    );
    assert!(s.integration().await.get("left_webhook").is_some());

    // GitLab で手で消した後（404）で、その人がプロジェクトを読めて Maintainer 以上なら、消せたと同じ
    s.mock.reset().await;
    s.mock.mount_token_exchange().await;
    s.mount_delete(HOOK_ID, 403, 404).await;
    s.mock
        .mount_user_project(REPO_ID, "group/sub/app", AccessLevel::MAINTAINER)
        .await;
    let location = s
        .callback(&s.removal_state().await)
        .await
        .expect("redirect");
    assert!(location.contains("gitlab_webhook=removed"), "{location}");
    assert!(s.integration().await.get("left_webhook").is_none());
}

/// Webhook を消せても控えを外せなければ、消せたとは言わない（控えが残ると画面は残っていると出す）
#[tokio::test]
async fn a_note_that_cannot_be_cleared_is_not_reported_as_removed() {
    let s = setup().await;
    s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 403, 204).await;
    s.disconnect().await;
    let state = s.removal_state().await;
    // 控えのキーを別の型に替え、外す操作を Redis の誤り（WRONGTYPE）にする
    let key = format!("gitlab_left_hook:{}", s.tp.project_id);
    let mut conn = s.app.state.redis_client.conn.acquire().await.unwrap();
    let _: () = redis::pipe()
        .del(&key)
        .ignore()
        .lpush(&key, "x")
        .ignore()
        .query_async(&mut conn)
        .await
        .unwrap();
    drop(conn);
    let location = s.callback(&state).await.expect("設定画面へ戻す");
    assert!(
        location.ends_with("&gitlab_error=internal_error"),
        "{location}"
    );
    assert_eq!(s.deletes(HOOK_ID).await, vec!["bot", "user"]);
}

/// 認可の間にテナントから外れた人と、2FA の強制に満たなくなった人も、障害ではなく権限なしで戻す
#[tokio::test]
async fn losing_tenant_access_during_authorization_is_forbidden_not_an_internal_error() {
    for sql in [
        "DELETE FROM tenant_members WHERE user_id = $1",
        "UPDATE tenants SET require_2fa = true \
         WHERE id IN (SELECT tenant_id FROM tenant_members WHERE user_id = $1)",
    ] {
        let mut s = setup().await;
        s.link(REPO_ID).await;
        s.mount_delete(HOOK_ID, 403, 204).await;
        s.disconnect().await;
        let admin = s.add_member(TenantRole::Admin).await;
        s.login(&admin).await;
        let state = s.removal_state().await;
        crate::common::execute_sql(&s.app.state.db, sql, vec![admin.id.into()]).await;
        let location = s.callback(&state).await.expect("設定画面へ戻す");
        assert!(
            location.ends_with("&gitlab_error=forbidden"),
            "{sql}: {location}"
        );
        assert_eq!(s.deletes(HOOK_ID).await, vec!["bot"]);
    }
}

#[tokio::test]
async fn an_expired_note_cannot_start_a_removal() {
    let s = setup().await;
    s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 403, 204).await;
    s.disconnect().await;
    // 期限切れ（7 日）と同じ: 控えが無い
    let mut conn = s.app.state.redis_client.conn.acquire().await.unwrap();
    let removed: i64 = redis::cmd("DEL")
        .arg(format!("gitlab_left_hook:{}", s.tp.project_id))
        .query_async(&mut conn)
        .await
        .unwrap();
    assert_eq!(removed, 1);
    drop(conn);
    assert_eq!(s.start_removal().await.status(), StatusCode::NOT_FOUND);
    assert!(s.integration().await.get("left_webhook").is_none());
    assert_eq!(s.deletes(HOOK_ID).await, vec!["bot"]);
}

#[tokio::test]
async fn only_people_who_can_unlink_can_remove_and_states_are_personal() {
    let mut s = setup().await;
    s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 403, 204).await;
    s.disconnect().await;

    // テナントの一般メンバーは始められず、控えも見えない
    let member = s.add_member(TenantRole::Member).await;
    s.login(&member).await;
    assert_eq!(s.start_removal().await.status(), StatusCode::FORBIDDEN);
    let state = s.integration().await;
    assert_eq!(state["can_manage"], false);
    assert!(state.get("left_webhook").is_none());

    // 管理者が始めた state を、ほかの管理者は使えない
    let admin = s.add_member(TenantRole::Admin).await;
    s.login(&admin).await;
    let admins_state = s.removal_state().await;
    let owner = s.owner.clone();
    s.login(&owner).await;
    assert_eq!(s.callback(&admins_state).await, Err(StatusCode::FORBIDDEN));

    // 認可の間に管理者でなくなったら、callback で断って消さない
    s.login(&admin).await;
    let state = s.removal_state().await;
    crate::common::execute_sql(
        &s.app.state.db,
        "UPDATE tenant_members SET role = 'Member' WHERE user_id = $1",
        vec![admin.id.into()],
    )
    .await;
    let location = s.callback(&state).await.expect("設定画面へ戻す");
    assert!(location.ends_with("&gitlab_error=forbidden"), "{location}");
    assert_eq!(s.deletes(HOOK_ID).await, vec!["bot"]);
    // state は一度きり
    assert_eq!(s.callback(&state).await, Err(StatusCode::BAD_REQUEST));
}

#[tokio::test]
async fn connect_and_removal_states_do_not_stand_in_for_each_other() {
    let s = setup().await;
    s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 403, 204).await;
    s.disconnect().await;

    // 連携の認可の state は、控えがあっても Webhook を消さない（選択トークンを返す）
    let res = s
        .app
        .get(&format!(
            "{}/authorize?instance_url={}",
            base(&s.tp),
            urlencoding::encode(&s.mock.url)
        ))
        .await;
    let body: Value = res.json().await.expect("authorize json");
    let location = s
        .callback(&state_of(body["url"].as_str().unwrap()))
        .await
        .expect("redirect");
    assert!(location.contains("#gitlab_select="), "{location}");
    assert_eq!(s.deletes(HOOK_ID).await, vec!["bot"]);
    assert!(s.integration().await.get("left_webhook").is_some());
}

/// 同じプロジェクトをもう一度連携した後でも、古い控えでは古い Webhook だけを消す
#[tokio::test]
async fn relinking_does_not_let_the_old_note_delete_the_new_hook() {
    let s = setup().await;
    s.link(REPO_ID).await;
    s.mount_delete(HOOK_ID, 403, 204).await;
    s.disconnect().await;
    // 同じ GitLab のプロジェクトを繋ぎ直す（新しい Webhook は別の id）
    let new_hook = HOOK_ID + 100;
    insert_gitlab_integration(
        &s.app.state.db,
        s.tp.project_id,
        &s.mock.url,
        "group/sub",
        "app",
        new_hook - 1,
        s.owner.id,
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path(s.mock.api(&format!(
            "/projects/{}/hooks/{new_hook}",
            new_hook - 1
        ))))
        .respond_with(ResponseTemplate::new(204))
        .mount(&s.mock.server)
        .await;

    let state = s.integration().await;
    assert_eq!(state["connected"], true);
    assert_eq!(state["left_webhook"]["repo_path"], "group/sub/app");
    let location = s
        .callback(&s.removal_state().await)
        .await
        .expect("redirect");
    assert!(location.contains("gitlab_webhook=removed"), "{location}");
    let deleted: Vec<String> = s
        .mock
        .server
        .received_requests()
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.method.as_str() == "DELETE")
        .map(|r| r.url.path().to_string())
        .collect();
    assert_eq!(deleted, vec![hook_path(&s.mock, HOOK_ID); 2]);
    assert_eq!(s.integration().await["connected"], true);
}

#[tokio::test]
async fn a_note_for_an_instance_outside_the_allowlist_is_not_followed() {
    let s = setup().await;
    install_state::store_left_hook(
        &s.app.state.redis_client,
        s.tp.project_id,
        &LeftHook {
            instance_url: "https://gitlab.example.com".into(),
            repo_id: REPO_ID,
            webhook_id: HOOK_ID,
            repo_path: "group/sub/app".into(),
            webhook_url: format!("{GITLAB_WEBHOOK_BASE_URL}/x"),
        },
    )
    .await
    .unwrap();
    let res = s.start_removal().await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(
        res.text()
            .await
            .unwrap()
            .contains("oauth-instance-not-allowed")
    );
    assert!(
        s.mock
            .server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty()
    );
}

/// `DELETE` が 404 のときの、同じ資格情報でのプロジェクトの読みの答え。
#[derive(Clone, Copy, Debug)]
enum ProjectRead {
    Status(u16),
    /// `project_access` と `group_access` の役（無ければ null）
    Levels(Option<i64>, Option<i64>),
    NoPermissions,
    OtherId,
}

/// 404 を「もう無い」と言えるか、の表。true の行だけ言える。
const NOT_FOUND_CASES: [(ProjectRead, bool); 9] = [
    (ProjectRead::Status(404), false),
    (
        ProjectRead::Levels(Some(AccessLevel::DEVELOPER), None),
        false,
    ),
    (
        ProjectRead::Levels(Some(AccessLevel::MAINTAINER), None),
        true,
    ),
    // 継承した group の役
    (ProjectRead::Levels(None, Some(AccessLevel::OWNER)), true),
    // instance の管理者で member でない
    (ProjectRead::Levels(None, None), false),
    (ProjectRead::NoPermissions, false),
    (ProjectRead::Status(503), false),
    (ProjectRead::Status(429), false),
    (ProjectRead::OtherId, false),
];

impl Setup {
    /// `GET /projects/{REPO_ID}` を、`auth`（ヘッダ名と値）の要求にだけ `read` で答えさせる。
    async fn mount_project_read(&self, auth: (&str, &str), read: ProjectRead) {
        let body = |id: i64, permissions: Value| {
            let mut project = self.mock.project_json(id, "group/sub/app", 0);
            match permissions {
                Value::Null => {
                    project.as_object_mut().unwrap().remove("permissions");
                }
                permissions => project["permissions"] = permissions,
            }
            ResponseTemplate::new(200).set_body_json(project)
        };
        let access = |level: Option<i64>| {
            level.map_or(
                Value::Null,
                |l| serde_json::json!({ "access_level": l, "notification_level": 3 }),
            )
        };
        let response = match read {
            ProjectRead::Status(status) => ResponseTemplate::new(status),
            ProjectRead::Levels(project, group) => body(
                REPO_ID,
                serde_json::json!({ "project_access": access(project), "group_access": access(group) }),
            ),
            ProjectRead::NoPermissions => body(REPO_ID, Value::Null),
            ProjectRead::OtherId => body(
                REPO_ID + 1,
                serde_json::json!({ "project_access": access(Some(AccessLevel::OWNER)), "group_access": null }),
            ),
        };
        Mock::given(method("GET"))
            .and(path(self.mock.api(&format!("/projects/{REPO_ID}"))))
            .and(header(auth.0, auth.1))
            .respond_with(response)
            .mount(&self.mock.server)
            .await;
    }
}

/// 読めない private のプロジェクトも 404 なので、別の GitLab の利用者が押しても「消しました」としない
#[tokio::test]
async fn a_users_404_counts_as_removed_only_when_the_project_reads_as_maintainer() {
    for (read, gone) in NOT_FOUND_CASES {
        let s = setup().await;
        s.link(REPO_ID).await;
        s.mount_delete(HOOK_ID, 403, 404).await;
        s.mount_project_read(("authorization", user_auth().as_str()), read)
            .await;
        s.disconnect().await;
        let location = s
            .callback(&s.removal_state().await)
            .await
            .expect("redirect");
        let expected = if gone {
            "gitlab_webhook=removed"
        } else {
            "gitlab_error=webhook_not_removed"
        };
        assert!(location.contains(expected), "{read:?}: {location}");
        assert_eq!(
            s.integration().await.get("left_webhook").is_some(),
            !gone,
            "{read:?}: 控え"
        );
    }
}

/// bot の側も同じ。言えないときは控えを置き、利用者の道へ回す
#[tokio::test]
async fn a_bots_404_counts_as_removed_only_when_the_project_reads_as_maintainer() {
    for (read, gone) in NOT_FOUND_CASES {
        let s = setup().await;
        s.link(REPO_ID).await;
        s.mount_delete(HOOK_ID, 404, 204).await;
        s.mount_project_read(("private-token", GITLAB_BOT_TOKEN), read)
            .await;
        let body = s.disconnect().await;
        assert_eq!(body["webhook_removed"], gone, "{read:?}");
        assert_eq!(
            s.integration().await.get("left_webhook").is_some(),
            !gone,
            "{read:?}: 控え"
        );
    }
}
