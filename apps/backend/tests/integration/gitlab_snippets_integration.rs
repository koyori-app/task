// テストケースの一覧
// - 連携プロジェクトに入れる利用者は 200 で行が合う。GitLab へは連携行の `repo_id`・1 区切りに符号化した path・
//   要求の SHA（`ref`）・bot のトークン（`PRIVATE-TOKEN`）で、サブパス（`/gitlab`）の API へ取りに行く。
//   名前空間は入れ子で、大文字小文字は区別しない。応答は `no-store`。2 回目は取りに行かない
// - 許可の一覧に無いインスタンスは 404 で、GitLab へ要求が出ない
// - 連携行の無いプロジェクトは、bot が読めても 404 で、GitLab へ要求が出ない。応答は、ほかの人の連携・
//   在りもしない名前・一覧の外と見分けがつかない
// - 別テナントの利用者、同じテナントでも連携プロジェクトに入れない利用者は 404（キャッシュが温まった後でも）
// - 同じ `owner/name` の、別のホスト・別のインスタンスの連携行は候補にならない
// - 同じ名前の別のプロジェクト（`repo_id` が違う）のキャッシュを返さない
// - PAT は 403（対照: 同じ利用者のセッションは 200）
// - 形の不正は 400。バイナリと 2 MiB を超える本文は 422（2 MiB ちょうどは出る）。行の範囲外は 404
// - `%2F` の字を含むファイル名は二重に符号化する。LFS は指し札の字を返す
// - 64 桁の SHA をそのまま渡す
// - 429（`Retry-After` つき）・401 は 503 `gitlab-unavailable`。その間は同じインスタンスの別の抜粋も取りに行かない
// - GitLab が未設定の環境は 404
//
//! GitLab の連携プロジェクトのコードの抜粋（GET /v1/gitlab/snippet）。

use crate::common::gitlab::{GITLAB_BOT_TOKEN, GitlabMock};
use crate::common::{
    TestApp, TestUser, execute_sql, insert_forgejo_integration, insert_github_integration,
    insert_gitlab_integration,
};
use crate::forge_commit_links_integration::unique_installation_id;
use crate::github_snippets_integration::file_text;
use entity::scopes::Scope;
use reqwest::StatusCode;
use reqwest::header;
use service::github::snippets::{DEFAULT_PAUSE_SECS, MAX_RESPONSE_BYTES};
use service::gitlab::snippets::PAUSE_KEY_PREFIX;
use uuid::Uuid;
use wiremock::matchers::{header as header_is, method, path, path_regex};
use wiremock::{Mock, ResponseTemplate};

const NAMESPACE: &str = "Group/sub.team/deep";
const SHA: &str = "a3f92c1e7b81d4000000000000000000000000aa";
const FILE_PATH: &str = "src/lib.rs";
const REPO_ID: i64 = 7001;

struct Fixture {
    app: TestApp,
    mock: GitlabMock,
    owner: TestUser,
    tenant_id: Uuid,
    project_id: Uuid,
    /// 許可の一覧に載ったインスタンスの URL（正規化済み、`/gitlab` 付き）
    host_url: String,
    repo: String,
}

async fn setup() -> Fixture {
    let mock = GitlabMock::start().await;
    let mut app = TestApp::new_with_gitlab(&mock.url).await;
    let host_url = app.state.settings.gitlab.as_ref().unwrap().instances[0]
        .url
        .clone();
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let repo = format!("App-{}", &Uuid::new_v4().simple().to_string()[..12]);
    insert_gitlab_integration(
        &app.state.db,
        tp.project_id,
        &host_url,
        NAMESPACE,
        &repo,
        REPO_ID,
        owner.id,
    )
    .await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    Fixture {
        app,
        mock,
        owner,
        tenant_id: tp.tenant_id,
        project_id: tp.project_id,
        host_url,
        repo,
    }
}

/// `encoded` は 1 区切りに符号化したファイルのパス
fn raw_path(fx: &Fixture, repo_id: i64, encoded: &str) -> String {
    fx.mock.api(&format!(
        "/projects/{repo_id}/repository/files/{encoded}/raw"
    ))
}

impl Fixture {
    /// bot のトークンで来たときだけ答える
    async fn mount_raw(&self, repo_id: i64, encoded: &str, body: impl Into<Vec<u8>>) {
        let body: Vec<u8> = body.into();
        Mock::given(method("GET"))
            .and(path(raw_path(self, repo_id, encoded)))
            .and(header_is("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&self.mock.server)
            .await;
    }

    async fn mount_default(&self) {
        self.mount_raw(REPO_ID, "src%2Flib.rs", file_text()).await;
    }

    async fn received(&self) -> Vec<wiremock::Request> {
        self.mock
            .server
            .received_requests()
            .await
            .expect("request recording is on")
    }

    fn project_url(&self) -> String {
        format!("{}/{NAMESPACE}/{}", self.host_url, self.repo)
    }

    fn url(&self, project_url: &str, sha: &str, file: &str, range: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("project_url", project_url)
            .append_pair("sha", sha)
            .append_pair("path", file)
            .finish();
        format!("/v1/gitlab/snippet?{query}&{range}")
    }

    fn snippet_url(&self, range: &str) -> String {
        self.url(&self.project_url(), SHA, FILE_PATH, range)
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    /// 404 の応答の、利用者に見える全て（本文と、日付を除くヘッダ）
    async fn not_found(&self, project_url: &str) -> (String, Vec<(String, String)>) {
        let res = self
            .app
            .get(&self.url(project_url, SHA, FILE_PATH, "start=1"))
            .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{project_url}");
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        let mut headers: Vec<_> = res
            .headers()
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "date" | "set-cookie" | "x-request-id"))
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
            .collect();
        headers.sort();
        (res.text().await.unwrap(), headers)
    }
}

#[tokio::test]
async fn member_gets_lines_by_repo_id_and_second_read_is_cached() {
    let fx = setup().await;
    fx.mount_default().await;

    let url = fx.snippet_url("start=3&end=5");
    let res = fx.app.get(&url).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "repo_owner": NAMESPACE,
            "repo_name": fx.repo,
            "sha": SHA,
            "path": FILE_PATH,
            "start_line": 3,
            "end_line": 5,
            "lines": ["line 3", "line 4", "line 5"],
            "truncated": false,
        })
    );
    let requests = fx.received().await;
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url.path(),
        raw_path(&fx, REPO_ID, "src%2Flib.rs")
    );
    assert_eq!(
        requests[0].headers["private-token"].to_str().unwrap(),
        GITLAB_BOT_TOKEN
    );
    // `lfs=true` を付けない（実体を取らせない）
    assert_eq!(
        requests[0].url.query_pairs().collect::<Vec<_>>(),
        vec![("ref".into(), SHA.into())]
    );

    // 2 回目と、名前の大文字小文字だけが違う URL は、GitLab へ取りに行かない
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::OK);
    let lower = format!(
        "{}/{}/{}",
        fx.host_url,
        NAMESPACE.to_lowercase(),
        fx.repo.to_lowercase()
    );
    let res = fx
        .app
        .get(&fx.url(&lower, SHA, FILE_PATH, "start=3&end=5"))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.json::<serde_json::Value>().await.unwrap(), body);
    assert_eq!(fx.received().await.len(), 1);
}

#[tokio::test]
async fn instances_outside_the_allowlist_are_not_found_without_any_request() {
    let fx = setup().await;
    fx.mount_default().await;
    let root = fx.host_url.trim_end_matches("/gitlab").to_string();
    for host_url in [
        // サブパス無し、前方一致だけのサブパス、別のサブパス
        root.clone(),
        format!("{root}/gitlab2"),
        format!("{root}/other"),
        "https://gitlab.example.com".to_string(),
        "http://169.254.169.254".to_string(),
    ] {
        fx.not_found(&format!("{host_url}/{NAMESPACE}/{}", fx.repo))
            .await;
    }
    assert!(fx.received().await.is_empty());
    // 対照: 一覧に在るインスタンスは 200
    assert_eq!(
        fx.app.get(&fx.snippet_url("start=1")).await.status(),
        StatusCode::OK
    );
}

/// bot はインスタンスで共通なので、bot が読めるかどうかを見せる・見せないの判断に使わない
#[tokio::test]
async fn unlinked_projects_are_not_read_even_if_the_bot_can() {
    let fx = setup().await;
    // どのプロジェクトのどのファイルでも bot なら読める（公開のプロジェクトも同じ形になる）
    Mock::given(method("GET"))
        .and(path_regex("^/gitlab/api/v4/projects/.+$"))
        .respond_with(ResponseTemplate::new(200).set_body_string(file_text()))
        .mount(&fx.mock.server)
        .await;
    // 別の人が、別のテナントで連携しているプロジェクト
    let other = fx.app.insert_user(false, false).await;
    let other_tp = fx.app.insert_tenant_project(other.id).await;
    let others_repo = format!("others-{}", Uuid::new_v4().simple());
    insert_gitlab_integration(
        &fx.app.state.db,
        other_tp.project_id,
        &fx.host_url,
        NAMESPACE,
        &others_repo,
        8001,
        other.id,
    )
    .await;

    let unlinked = fx
        .not_found(&format!("{}/{NAMESPACE}/unlinked", fx.host_url))
        .await;
    for project_url in [
        format!("{}/{NAMESPACE}/{others_repo}", fx.host_url),
        // 連携しているプロジェクトの名前空間だけ・名前だけが違う
        format!("{}/Group/{}", fx.host_url, fx.repo),
        format!("{}/{NAMESPACE}/{}x", fx.host_url, fx.repo),
        // 一覧の外
        format!("https://gitlab.example.com/{NAMESPACE}/{}", fx.repo),
    ] {
        assert_eq!(fx.not_found(&project_url).await, unlinked, "{project_url}");
    }
    assert!(fx.received().await.is_empty());

    // 対照: 同じ mock で、連携しているプロジェクトは読める
    assert_eq!(
        fx.app.get(&fx.snippet_url("start=1")).await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn people_who_cannot_enter_the_project_get_not_found_even_after_the_cache_is_warm() {
    let mut fx = setup().await;
    fx.mount_default().await;
    let url = fx.snippet_url("start=1");
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::OK);

    // 別テナントの利用者
    let outsider = fx.app.insert_user(false, false).await;
    fx.app.insert_tenant_project(outsider.id).await;
    fx.login(&outsider).await;
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::NOT_FOUND);

    // 同じテナントのメンバー。プロジェクトがメンバーを継承する間は入れ、継承を切ると入れない
    let member = fx.app.insert_user(false, false).await;
    execute_sql(
        &fx.app.state.db,
        "INSERT INTO tenant_members (id,tenant_id,user_id,role) VALUES ($1,$2,$3,'Member')",
        vec![Uuid::new_v4().into(), fx.tenant_id.into(), member.id.into()],
    )
    .await;
    fx.login(&member).await;
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::OK);
    execute_sql(
        &fx.app.state.db,
        "UPDATE projects SET inherit_tenant_members = false WHERE id = $1",
        vec![fx.project_id.into()],
    )
    .await;
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::NOT_FOUND);
    assert_eq!(fx.received().await.len(), 1);
}

#[tokio::test]
async fn same_named_rows_of_other_hosts_and_instances_are_not_candidates() {
    let mut fx = setup().await;
    fx.mount_default().await;
    let user = fx.app.insert_user(false, false).await;
    fx.login(&user).await;
    let db = fx.app.state.db.clone();

    // GitHub・同じ URL の Forgejo・別のインスタンスの GitLab で同じ名前を連携している
    let github = fx.app.insert_tenant_project(user.id).await;
    insert_github_integration(
        &db,
        github.project_id,
        unique_installation_id(),
        NAMESPACE,
        &fx.repo,
        user.id,
    )
    .await;
    let forgejo = fx.app.insert_tenant_project(user.id).await;
    insert_forgejo_integration(
        &db,
        forgejo.project_id,
        &fx.host_url,
        NAMESPACE,
        &fx.repo,
        REPO_ID,
        user.id,
    )
    .await;
    let elsewhere = fx.app.insert_tenant_project(user.id).await;
    insert_gitlab_integration(
        &db,
        elsewhere.project_id,
        "https://gitlab.example.com",
        NAMESPACE,
        &fx.repo,
        REPO_ID,
        user.id,
    )
    .await;
    fx.not_found(&fx.project_url()).await;
    // 一覧から外れたインスタンスの行が在っても、そのインスタンスへは行かない
    fx.not_found(&format!(
        "https://gitlab.example.com/{NAMESPACE}/{}",
        fx.repo
    ))
    .await;
    assert!(fx.received().await.is_empty());

    // 対照: GitLab の連携プロジェクトの持ち主は 200
    let owner = fx.owner.clone();
    fx.login(&owner).await;
    assert_eq!(
        fx.app.get(&fx.snippet_url("start=1")).await.status(),
        StatusCode::OK
    );
}

/// 改名で空いた名前を別のプロジェクトが使っても、前のプロジェクトの中身を返さない
#[tokio::test]
async fn cache_follows_repo_id_not_the_name() {
    let fx = setup().await;
    fx.mount_default().await;
    fx.mount_raw(REPO_ID + 1, "src%2Flib.rs", "another project\n")
        .await;
    let url = fx.snippet_url("start=1");
    let first: serde_json::Value = fx.app.get(&url).await.json().await.unwrap();
    assert_eq!(first["lines"], serde_json::json!(["line 1"]));

    execute_sql(
        &fx.app.state.db,
        "UPDATE forge_integrations SET repo_id = repo_id + 1 WHERE project_id = $1",
        vec![fx.project_id.into()],
    )
    .await;
    let second: serde_json::Value = fx.app.get(&url).await.json().await.unwrap();
    assert_eq!(second["lines"], serde_json::json!(["another project"]));
}

#[tokio::test]
async fn personal_token_is_forbidden() {
    let mut fx = setup().await;
    fx.mount_default().await;
    let token = fx
        .app
        .insert_pat(fx.owner.id, fx.tenant_id, vec![Scope::ReadTask], None)
        .await;
    let url = fx.snippet_url("start=1");
    fx.app.reset_session_client();
    let res = fx.app.get_with_bearer(&url, &token).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(fx.received().await.is_empty());

    // 対照: 同じ利用者のセッションは 200
    let owner = fx.owner.clone();
    fx.login(&owner).await;
    assert_eq!(fx.app.get(&url).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn malformed_queries_are_bad_requests_without_any_request() {
    let fx = setup().await;
    let project_url = fx.project_url();
    let encoded_slash = format!("{}/Group%2Fsub.team/deep/{}", fx.host_url, fx.repo);
    let dotted = format!("{}/Group/../{NAMESPACE}/{}", fx.host_url, fx.repo);
    for (project_url, sha, file, range) in [
        (project_url.as_str(), "main", FILE_PATH, "start=1"),
        (&project_url, &SHA[..7], FILE_PATH, "start=1"),
        (&project_url, SHA, "src/../lib.rs", "start=1"),
        (&project_url, SHA, "/etc/passwd", "start=1"),
        (&project_url, SHA, FILE_PATH, "start=0"),
        (&project_url, SHA, FILE_PATH, "start=5&end=3"),
        (&encoded_slash, SHA, FILE_PATH, "start=1"),
        (&dotted, SHA, FILE_PATH, "start=1"),
        ("not a url", SHA, FILE_PATH, "start=1"),
    ] {
        let res = fx.app.get(&fx.url(project_url, sha, file, range)).await;
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "{project_url} {sha} {file} {range}"
        );
    }
    assert!(fx.received().await.is_empty());
}

#[tokio::test]
async fn undisplayable_files_and_lines_outside_the_file() {
    let fx = setup().await;
    fx.mount_default().await;
    fx.mount_raw(REPO_ID, "bin.dat", vec![0xff, 0xfe, 0x00, 0x01])
        .await;
    let mut at_limit = b"first\n".to_vec();
    at_limit.resize(MAX_RESPONSE_BYTES, b'a');
    fx.mount_raw(REPO_ID, "limit.txt", at_limit.clone()).await;
    at_limit.push(b'a');
    fx.mount_raw(REPO_ID, "over.txt", at_limit).await;

    for (file, range, status) in [
        ("bin.dat", "start=1", StatusCode::UNPROCESSABLE_ENTITY),
        ("over.txt", "start=1", StatusCode::UNPROCESSABLE_ENTITY),
        ("limit.txt", "start=1", StatusCode::OK),
        (FILE_PATH, "start=100000", StatusCode::NOT_FOUND),
    ] {
        let res = fx
            .app
            .get(&fx.url(&fx.project_url(), SHA, file, range))
            .await;
        assert_eq!(res.status(), status, "{file}");
    }
}

#[tokio::test]
async fn file_names_are_encoded_as_one_segment_and_lfs_pointers_are_text() {
    let fx = setup().await;
    // 字として `%2F` を持つファイル名。区切りの `/` と取り違えない
    fx.mount_raw(REPO_ID, "a%20b%2Fc%252Fd.rs", "odd name\n")
        .await;
    let res = fx
        .app
        .get(&fx.url(&fx.project_url(), SHA, "a b/c%2Fd.rs", "start=1"))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["lines"], serde_json::json!(["odd name"]));

    let pointer = "version https://git-lfs.github.com/spec/v1\noid sha256:00\nsize 12345\n";
    fx.mount_raw(REPO_ID, "model.bin", pointer).await;
    let res = fx
        .app
        .get(&fx.url(&fx.project_url(), SHA, "model.bin", "start=1&end=3"))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(
        body["lines"],
        serde_json::json!(pointer.lines().collect::<Vec<_>>())
    );
}

#[tokio::test]
async fn sha256_commits_are_passed_through_in_lowercase() {
    let fx = setup().await;
    fx.mount_default().await;
    let sha = SHA.repeat(2)[..64].to_string();
    let res = fx
        .app
        .get(&fx.url(&fx.project_url(), &sha.to_uppercase(), FILE_PATH, "start=1"))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["sha"], sha);
    assert_eq!(
        fx.received().await[0].url.query_pairs().collect::<Vec<_>>(),
        vec![("ref".into(), sha.into())]
    );
}

#[tokio::test]
async fn rate_limited_instance_is_paused_for_retry_after() {
    assert_instance_paused_by(
        ResponseTemplate::new(429).insert_header("Retry-After", "600"),
        DEFAULT_PAUSE_SECS + 1..=600,
    )
    .await;
}

/// bot のトークンが通らないのはインスタンスの設定の問題なので、抜粋ごとに「無い」と覚えない
#[tokio::test]
async fn unauthorized_bot_pauses_the_instance() {
    assert_instance_paused_by(ResponseTemplate::new(401), 1..=DEFAULT_PAUSE_SECS).await;
}

async fn assert_instance_paused_by(
    response: ResponseTemplate,
    expected_secs: std::ops::RangeInclusive<u64>,
) {
    let fx = setup().await;
    Mock::given(method("GET"))
        .and(path(raw_path(&fx, REPO_ID, "src%2Flib.rs")))
        .respond_with(response)
        .mount(&fx.mock.server)
        .await;
    fx.mount_raw(REPO_ID, "other.rs", file_text()).await;

    let res = fx.app.get(&fx.snippet_url("start=1")).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
    let retry_after: u64 = res.headers()[header::RETRY_AFTER]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(expected_secs.contains(&retry_after), "{retry_after}");
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["message"], "gitlab-unavailable");

    // 止めている間は、同じインスタンスの別の抜粋も取りに行かない
    let other = fx.url(&fx.project_url(), SHA, "other.rs", "start=1");
    assert_eq!(
        fx.app.get(&other).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(fx.received().await.len(), 1);
    // 止めている間も、連携していないプロジェクトは 404 のまま
    fx.not_found(&format!("{}/{NAMESPACE}/unlinked", fx.host_url))
        .await;

    // 止めるのをやめれば取れる
    let mut conn = fx.app.state.redis_client.conn.acquire().await.unwrap();
    let _: i64 = redis::cmd("DEL")
        .arg(format!("{PAUSE_KEY_PREFIX}{}", fx.host_url))
        .query_async(&mut conn)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(fx.app.get(&other).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn unconfigured_gitlab_is_not_found() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(false, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let res = app
        .get(&format!(
            "/v1/gitlab/snippet?project_url=https%3A%2F%2Fgitlab.example.com%2Fg%2Fapp&sha={SHA}&path=a.rs&start=1"
        ))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}
