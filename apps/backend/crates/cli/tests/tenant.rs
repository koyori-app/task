//! tenant_id の解決。未設定なら PAT の束縛先を `GET /v1/personal_tokens/me` から引く。
//!
//! `/me` を何回叩くかを口ごとに固定する。テナントを含まない口で叩くと、
//! 余計な往復が増えるうえ `/me` の失敗で関係のない操作まで止まる。

mod common;

use common::*;
use serde_json::json;
use std::path::Path;
use task_cli::config::ConfigStore;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ME: &str = "/v1/personal_tokens/me";
const TENANTS: &str = "/v1/tenants";
const PERMISSION_DENIED: &str = "Permission denied: insufficient access for this resource";

fn projects_path() -> String {
    format!("/v1/tenants/{TENANT}/projects")
}

async fn mount_token_identity(harness: &Harness) {
    Mock::given(method("GET"))
        .and(path(ME))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_identity_json()))
        .mount(&harness.server)
        .await;
}

async fn mount_projects(harness: &Harness, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(projects_path()))
        .respond_with(response)
        .mount(&harness.server)
        .await;
}

fn project_list() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!([project_json()]))
}

/// テナント付きのリクエストが何本あっても `/me` は 1 回で、config には書かない。
#[tokio::test]
async fn resolves_an_unset_tenant_from_the_token_once_without_saving_it() {
    let harness = harness_with(None, &[]).await;
    mount_token_identity(&harness).await;
    mount_projects(&harness, project_list()).await;
    Mock::given(method("GET"))
        .and(path(project_path("statuses")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([status_json(
            "33333333-3333-4333-8333-333333333333",
            "Todo",
            true,
            false,
            false,
            0
        )])))
        .expect(1)
        .mount(&harness.server)
        .await;
    let before = harness.store().load().unwrap();

    let code = harness
        .run(&["task", "projects", "statuses", "--project", "APP"])
        .await
        .unwrap();

    assert_eq!(code, 0);
    assert_eq!(harness.calls_to(ME).await, 1);
    assert_eq!(harness.calls_to(&projects_path()).await, 1);
    assert_eq!(harness.store().load().unwrap(), before);
}

#[tokio::test]
async fn an_explicit_tenant_from_config_or_env_skips_the_token_endpoint() {
    for harness in [
        harness_with(Some(TENANT), &[]).await,
        harness_with(None, &[("TASK_TENANT", TENANT)]).await,
    ] {
        mount_projects(&harness, project_list()).await;

        assert_eq!(harness.run(&["task", "projects", "list"]).await.unwrap(), 0);
        assert_eq!(harness.calls_to(ME).await, 0);
        // UUID の明示は名前の解決ではない。一覧も引かない
        assert_eq!(harness.calls_to(TENANTS).await, 0);
    }
}

/// URL とトークンを env で渡して `projects list` を走らせ、tenant が `/me` から引かれることを確かめる。
async fn list_projects_with_the_env_pair(home: &Path, tenant_env: Option<&'static str>) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(ME))
        .and(header("authorization", "Bearer env-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(token_identity_json()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(projects_path()))
        .respond_with(project_list())
        .expect(1)
        .mount(&server)
        .await;

    let uri = server.uri();
    let context = task_cli::Context::new(ConfigStore::from_home(home), move |key| match key {
        "TASK_API_URL" => Some(uri.clone()),
        "TASK_TOKEN" => Some("env-token".into()),
        "TASK_TENANT" => tenant_env.map(Into::into),
        _ => None,
    });
    let code = task_cli::run(parse(&["task", "projects", "list"]), &context)
        .await
        .unwrap();

    assert_eq!(code, 0);
    server.verify().await;
}

/// 別のホストの default_tenant は使わない。env の URL の登録に無ければトークンから引く。
#[tokio::test]
async fn the_env_url_does_not_take_the_default_tenant_of_another_host() {
    let home = tempfile::tempdir().unwrap();
    ConfigStore::from_home(home.path())
        .save(&logged_in(
            "http://127.0.0.1:9",
            "file-token",
            Some("88888888-8888-4888-8888-888888888888"),
        ))
        .unwrap();

    list_projects_with_the_env_pair(home.path(), None).await;
}

/// 空の `TASK_TENANT` を明示 tenant にすると `/v1/tenants//...` へ送ってしまう。
#[tokio::test]
async fn an_empty_task_tenant_is_resolved_from_the_token() {
    let home = tempfile::tempdir().unwrap();

    list_projects_with_the_env_pair(home.path(), Some("")).await;
}

/// 旧形式の設定は、env で URL とトークンを渡していても読まずに止める（要求は送らない）。
#[tokio::test]
async fn an_old_format_config_stops_even_with_the_env_url_and_token() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let store = ConfigStore::from_home(home.path());
    std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    std::fs::write(store.path(), "api_url: https://old.invalid\ntoken: t\n").unwrap();

    let uri = server.uri();
    let context = task_cli::Context::new(store, move |key| match key {
        "TASK_API_URL" => Some(uri.clone()),
        "TASK_TOKEN" => Some("env-token".into()),
        _ => None,
    });
    let err = task_cli::run(parse(&["task", "projects", "list"]), &context)
        .await
        .unwrap_err();

    assert_eq!(err.exit_code, 2);
    assert!(
        err.message.contains("uses the old format"),
        "{}",
        err.message
    );
    assert!(
        err.message
            .contains("task auth login --api-url https://old.invalid"),
        "{}",
        err.message
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

const OTHER_TENANT: &str = "88888888-8888-4888-8888-888888888888";

/// 複数のテナントで使えるトークンの `/me` の応答。旧 CLI 向けの `tenant_id` は付かない。
fn multi_tenant_identity() -> ResponseTemplate {
    let mut body = token_identity_json();
    body.as_object_mut().unwrap().remove("tenant_id");
    body["tenant_ids"] = json!([TENANT, OTHER_TENANT]);
    ResponseTemplate::new(200).set_body_json(body)
}

async fn mount_identity(harness: &Harness, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(ME))
        .respond_with(response)
        .mount(&harness.server)
        .await;
}

/// `GET /v1/tenants` の応答。名前の指定と、候補の表示に使う。
async fn mount_tenants(harness: &Harness) {
    Mock::given(method("GET"))
        .and(path(TENANTS))
        .respond_with(ResponseTemplate::new(200).set_body_json(tenant_list_json()))
        .mount(&harness.server)
        .await;
}

fn tenant_list_json() -> serde_json::Value {
    // サーバーの応答は `TenantListItemResponse` なので、CLI が使わない項目も付く
    json!([
        {
            "id": OTHER_TENANT, "display_id": "dmm", "name": "DMM", "description": "",
            "icon_url": "", "icon_emoji": null, "owner_id": null, "drive_quota_bytes": null,
            "require_2fa": null, "membership": "Member", "member_role": "Member",
        },
        {
            "id": TENANT, "display_id": "acme", "name": "Acme", "description": "",
            "icon_url": "", "icon_emoji": null, "owner_id": null, "drive_quota_bytes": null,
            "require_2fa": null, "membership": "Owner", "member_role": null,
        },
    ])
}

/// 黙って 1 つを選ぶと、別のテナントへ書き込みかねない。明示を求めて止まり、要求は送らない。
#[tokio::test]
async fn a_token_bound_to_several_tenants_requires_an_explicit_tenant() {
    let harness = harness_with(None, &[]).await;
    mount_identity(&harness, multi_tenant_identity()).await;
    mount_projects(&harness, project_list()).await;
    let before = harness.store().load().unwrap();

    let err = harness
        .run(&["task", "projects", "list"])
        .await
        .unwrap_err();

    assert_eq!(err.exit_code, 2);
    assert!(err.message.contains(TENANT), "{}", err.message);
    assert!(err.message.contains(OTHER_TENANT), "{}", err.message);
    assert!(err.message.contains("TASK_TENANT"), "{}", err.message);
    assert_eq!(harness.calls_to(ME).await, 1);
    assert_eq!(harness.calls_to(&projects_path()).await, 0);
    assert_eq!(harness.store().load().unwrap(), before);
}

/// 名前が引けるなら、候補を ID だけでなく名前（slug）つきで並べる。
#[tokio::test]
async fn the_several_tenants_error_lists_the_names_when_they_can_be_looked_up() {
    let harness = harness_with(None, &[]).await;
    mount_identity(&harness, multi_tenant_identity()).await;
    mount_tenants(&harness).await;

    let err = harness
        .run(&["task", "projects", "list"])
        .await
        .unwrap_err();

    assert_eq!(err.exit_code, 2);
    assert!(err.message.contains("acme"), "{}", err.message);
    assert!(err.message.contains("dmm"), "{}", err.message);
    assert!(err.message.contains(TENANT), "{}", err.message);
    assert!(err.message.contains(OTHER_TENANT), "{}", err.message);
    assert_eq!(harness.calls_to(&projects_path()).await, 0);
}

/// 対照: 同じトークンでも、テナントを明示すれば 1 つに決まり、`/me` は要らない。
#[tokio::test]
async fn an_explicit_tenant_selects_one_of_several_without_the_token_endpoint() {
    let harness = harness_with(None, &[("TASK_TENANT", TENANT)]).await;
    mount_identity(&harness, multi_tenant_identity()).await;
    mount_projects(&harness, project_list()).await;

    assert_eq!(harness.run(&["task", "projects", "list"]).await.unwrap(), 0);
    assert_eq!(harness.calls_to(ME).await, 0);
    assert_eq!(harness.calls_to(&projects_path()).await, 1);
}

/// 旧サーバーは `tenant_ids` を返さない。`tenant_id` だけの応答も 1 件として読める。
#[tokio::test]
async fn resolves_the_tenant_from_a_server_that_only_reports_tenant_id() {
    let harness = harness_with(None, &[]).await;
    let mut body = token_identity_json();
    body.as_object_mut().unwrap().remove("tenant_ids");
    mount_identity(&harness, ResponseTemplate::new(200).set_body_json(body)).await;
    mount_projects(&harness, project_list()).await;

    assert_eq!(harness.run(&["task", "projects", "list"]).await.unwrap(), 0);
    assert_eq!(harness.calls_to(&projects_path()).await, 1);
}

/// 版がずれて、CLI が使わない項目（`name` / `user_id` など）が応答に無くても、
/// テナントの解決は止まらない。止まるのはその項目を読む `auth whoami` だけ。
#[tokio::test]
async fn resolves_the_tenant_when_the_token_response_lacks_fields_the_cli_does_not_use() {
    let harness = harness_with(None, &[]).await;
    mount_identity(
        &harness,
        ResponseTemplate::new(200).set_body_json(json!({ "tenant_ids": [TENANT] })),
    )
    .await;
    mount_projects(&harness, project_list()).await;

    assert_eq!(harness.run(&["task", "projects", "list"]).await.unwrap(), 0);
    assert_eq!(harness.calls_to(&projects_path()).await, 1);
}

/// 束縛が空のトークンは、行き先が無いことを伝えて止まる。
#[tokio::test]
async fn a_token_without_any_tenant_stops_with_an_explanation() {
    let harness = harness_with(None, &[]).await;
    let mut body = token_identity_json();
    let object = body.as_object_mut().unwrap();
    object.remove("tenant_id");
    object.insert("tenant_ids".into(), json!([]));
    mount_identity(&harness, ResponseTemplate::new(200).set_body_json(body)).await;

    let err = harness
        .run(&["task", "projects", "list"])
        .await
        .unwrap_err();

    assert_eq!(err.message, "The token is not bound to any tenant");
    assert_eq!(harness.calls_to(&projects_path()).await, 0);
}

#[tokio::test]
async fn whoami_calls_the_token_endpoint_once_without_a_tenant() {
    let harness = harness_with(None, &[]).await;
    mount_token_identity(&harness).await;

    assert_eq!(harness.run(&["task", "auth", "whoami"]).await.unwrap(), 0);
    assert_eq!(harness.calls_to(ME).await, 1);
}

/// 通知の一覧・既読はテナントを含まないパスなので、tenant を引かない。
#[tokio::test]
async fn notifications_list_and_read_do_not_resolve_the_tenant() {
    let harness = harness_with(None, &[]).await;
    let id = "66666666-6666-4666-8666-666666666666";
    Mock::given(method("GET"))
        .and(path("/v1/users/me/notifications"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "unread_count": 0,
            "next_cursor": null,
            "notifications": [],
        })))
        .expect(1)
        .mount(&harness.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/users/me/notifications/{id}/read")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": id,
            "notification_type": "assigned",
            "project_id": PROJECT_ID,
            "task": null,
            "payload": { "assigned_by": "yupix", "role": "primary" },
            "cursor": "MjAyNi0wMS0wMVQwMDowMDowMFo",
            "read_at": "2026-01-02T00:00:00Z",
            "created_at": "2026-01-01T00:00:00Z",
        })))
        .expect(1)
        .mount(&harness.server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/v1/users/me/notifications/read-all"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&harness.server)
        .await;

    for args in [
        &["task", "notifications", "list"][..],
        &["task", "notifications", "read", id],
        &["task", "notifications", "read-all"],
    ] {
        assert_eq!(harness.run(args).await.unwrap(), 0, "{args:?}");
    }
    assert_eq!(harness.calls_to(ME).await, 0);
}

/// キーはテナント配下の一覧から引くので `/me` が要る。UUID はそのまま渡すので要らない。
#[tokio::test]
async fn notification_settings_resolves_the_tenant_only_for_a_project_key() {
    for (project, me_calls) in [("APP", 1), (PROJECT_ID, 0)] {
        let harness = harness_with(None, &[]).await;
        mount_token_identity(&harness).await;
        mount_projects(&harness, project_list()).await;
        Mock::given(method("GET"))
            .and(path(format!(
                "/v1/users/me/notification-settings/{PROJECT_ID}"
            )))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "email_events": [],
                "in_app_events": ["assigned"],
            })))
            .expect(1)
            .mount(&harness.server)
            .await;

        let code = harness
            .run(&["task", "notifications", "settings", "--project", project])
            .await
            .unwrap();

        assert_eq!(code, 0);
        assert_eq!(harness.calls_to(ME).await, me_calls, "--project {project}");
    }
}

#[tokio::test]
async fn a_forbidden_response_names_the_explicit_tenant_to_remove() {
    let cases: [(Harness, &str); 2] = [
        (
            harness_with(Some(TENANT), &[]).await,
            "; if the token cannot be used in that tenant, run `task config unset default_tenant`",
        ),
        // env は config に勝つので、両方あれば env の解除を案内する
        (
            harness_with(Some(TENANT), &[("TASK_TENANT", TENANT)]).await,
            "The tenant was chosen by TASK_TENANT; if the token cannot be used in that tenant, unset TASK_TENANT",
        ),
    ];
    for (harness, hint) in cases {
        let hint = if hint.starts_with(';') {
            format!(
                "The tenant was chosen by {}{hint}",
                harness.store().path().display()
            )
        } else {
            hint.to_string()
        };
        mount_projects(&harness, ResponseTemplate::new(403)).await;

        let err = harness
            .run(&["task", "projects", "list"])
            .await
            .unwrap_err();

        assert_eq!(err.exit_code, 4);
        assert_eq!(err.message, format!("{PERMISSION_DENIED}\n{hint}"));
    }
}

/// 自動で引いた tenant は束縛先そのもの。tenant を疑う案内は誤誘導になる。
#[tokio::test]
async fn a_forbidden_response_has_no_tenant_hint_when_the_tenant_came_from_the_token() {
    let harness = harness_with(None, &[]).await;
    mount_token_identity(&harness).await;
    mount_projects(&harness, ResponseTemplate::new(403)).await;

    let err = harness
        .run(&["task", "projects", "list"])
        .await
        .unwrap_err();

    assert_eq!(err.exit_code, 4);
    assert_eq!(err.message, PERMISSION_DENIED);
}

/// テナントを含まない口は、明示 tenant があっても tenant を送らないので案内しない。
#[tokio::test]
async fn a_forbidden_response_on_a_tenantless_path_has_no_tenant_hint() {
    let harness = harness_with(Some(TENANT), &[]).await;
    Mock::given(method("GET"))
        .and(path(ME))
        .respond_with(ResponseTemplate::new(403))
        .mount(&harness.server)
        .await;

    let err = harness.run(&["task", "auth", "whoami"]).await.unwrap_err();

    assert_eq!(err.message, PERMISSION_DENIED);
}

/// `/me` が失敗したら後続を送らず、config にも書かない。
#[tokio::test]
async fn a_failed_token_lookup_stops_before_any_tenant_request() {
    let cases = [
        (ResponseTemplate::new(401), 3),
        (ResponseTemplate::new(403), 4),
        (ResponseTemplate::new(500), 1),
        (
            ResponseTemplate::new(200).set_body_json(json!({ "id": "not-a-token" })),
            1,
        ),
    ];
    for (response, exit_code) in cases {
        let harness = harness_with(None, &[]).await;
        Mock::given(method("GET"))
            .and(path(ME))
            .respond_with(response)
            .mount(&harness.server)
            .await;
        mount_projects(&harness, project_list()).await;
        let before = harness.store().load().unwrap();

        let err = harness
            .run(&["task", "projects", "list"])
            .await
            .unwrap_err();

        assert_eq!(err.exit_code, exit_code, "{}", err.message);
        let requests = harness.server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1, "/me の後に何も送らない");
        assert_eq!(harness.store().load().unwrap(), before);
    }
}

/// 手元の設定だけを触るコマンドは、接続設定が無くても動く。
#[tokio::test]
async fn local_commands_work_without_any_connection_settings() {
    let (_home, context) = harness_without_config();

    for args in [
        &["task", "config", "list"][..],
        &["task", "config", "get", "default_host"],
        &[
            "task",
            "config",
            "set",
            "default_host",
            "http://127.0.0.1:9",
            "--no-verify",
        ],
        &["task", "config", "set", "default_tenant", TENANT],
        &["task", "config", "get", "default_tenant"],
        &["task", "config", "unset", "default_tenant"],
        &["task", "auth", "logout"],
        &["task", "config", "unset", "default_host"],
    ] {
        let code = task_cli::run(parse(args), &context).await.unwrap();
        assert_eq!(code, 0, "{args:?}");
    }
}

/// テナントは名前（slug）でも指せる。ID に直してから、そのテナントのパスを叩く。
#[tokio::test]
async fn a_tenant_name_is_resolved_to_its_id() {
    for harness in [
        harness_with(None, &[("TASK_TENANT", "acme")]).await,
        harness_with(Some("acme"), &[]).await,
        // 大文字小文字は区別しない（完全一致が無いときだけ）
        harness_with(None, &[("TASK_TENANT", "ACME")]).await,
    ] {
        mount_tenants(&harness).await;
        mount_projects(&harness, project_list()).await;

        assert_eq!(harness.run(&["task", "projects", "list"]).await.unwrap(), 0);

        assert_eq!(harness.calls_to(&projects_path()).await, 1);
        assert_eq!(harness.calls_to(TENANTS).await, 1);
        assert_eq!(harness.calls_to(ME).await, 0);
    }
}

#[tokio::test]
async fn an_unknown_tenant_name_lists_the_usable_tenants() {
    let harness = harness_with(None, &[("TASK_TENANT", "nope")]).await;
    mount_tenants(&harness).await;
    mount_projects(&harness, project_list()).await;

    let err = harness
        .run(&["task", "projects", "list"])
        .await
        .unwrap_err();

    assert_eq!(err.exit_code, 2);
    for expected in ["nope", "acme", "dmm", TENANT, OTHER_TENANT] {
        assert!(err.message.contains(expected), "{}", err.message);
    }
    assert_eq!(harness.calls_to(&projects_path()).await, 0);
}

/// 名前の解決には `read:tenant` が要る。無いときは UUID を使う案内を出し、
/// 「tenant を外す」案内（束縛の食い違いの話）は付けない。
#[tokio::test]
async fn a_tenant_name_without_the_tenant_scope_points_at_the_uuid() {
    let harness = harness_with(None, &[("TASK_TENANT", "acme")]).await;
    Mock::given(method("GET"))
        .and(path(TENANTS))
        .respond_with(ResponseTemplate::new(403))
        .mount(&harness.server)
        .await;
    mount_projects(&harness, project_list()).await;

    let err = harness
        .run(&["task", "projects", "list"])
        .await
        .unwrap_err();

    assert_eq!(err.exit_code, 4);
    assert!(err.message.contains("read:tenant"), "{}", err.message);
    assert!(err.message.contains("UUID"), "{}", err.message);
    assert!(
        !err.message.contains("The tenant was chosen by"),
        "{}",
        err.message
    );
    assert_eq!(harness.calls_to(&projects_path()).await, 0);
}

/// `tenants list` はテナントを引かずに、トークンで使えるテナントの ID と名前を出す。
#[tokio::test]
async fn tenants_list_prints_ids_and_names_without_resolving_a_tenant() {
    let harness = harness_with(None, &[]).await;
    mount_tenants(&harness).await;

    assert_eq!(harness.run(&["task", "tenants", "list"]).await.unwrap(), 0);
    assert_eq!(
        harness
            .run(&["task", "--json", "tenants", "list"])
            .await
            .unwrap(),
        0
    );

    assert_eq!(harness.calls_to(ME).await, 0);
    assert_eq!(harness.calls_to(TENANTS).await, 2);
}
