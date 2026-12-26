//! GitLab のインスタンスの mock（wiremock）。本物の GitLab には一切通信しない。
//!
//! インスタンスは `{mock}/gitlab` のサブパスに置く。資格情報の種別を照合し、bot の要求は
//! `PRIVATE-TOKEN: {GITLAB_BOT_TOKEN}`、利用者の要求は `Authorization: Bearer {GITLAB_USER_TOKEN}`
//! のときだけ答える。どの口にも当たらない要求（逆の組み合わせを含む）は `401` になる。

use serde_json::{Value, json};
use wiremock::matchers::{any, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

pub const GITLAB_BOT_TOKEN: &str = "gitlab-bot-token";
pub const GITLAB_USER_TOKEN: &str = "gitlab-user-token";
pub const GITLAB_CLIENT_ID: &str = "gitlab-client-id";
pub const GITLAB_CLIENT_SECRET: &str = "gitlab-client-secret";
pub const GITLAB_WEBHOOK_BASE_URL: &str = "https://task.example.com/api/v1/gitlab/webhook";

/// 一覧の 1 ページの件数（`service::gitlab::projects` の値と揃える）
pub const PER_PAGE: i64 = 100;

pub fn user_auth() -> String {
    format!("Bearer {GITLAB_USER_TOKEN}")
}

pub struct GitlabMock {
    pub server: MockServer,
    /// 許可の一覧に載せる instance の URL（`/gitlab` 付き）
    pub url: String,
}

impl GitlabMock {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let url = format!("{}/gitlab", server.uri());
        let mock = Self { server, url };
        mock.reset().await;
        mock
    }

    /// 張った口と届いた要求の記録を捨てる（どこにも当たらない要求の `401` は残す）。
    pub async fn reset(&self) {
        self.server.reset().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(401))
            .with_priority(u8::MAX)
            .mount(&self.server)
            .await;
    }

    pub fn api(&self, rest: &str) -> String {
        format!("/gitlab/api/v4{rest}")
    }

    /// 利用者のプロジェクトでの今の役（`GET /projects/:id/members/all/:user_id`）を bot に答える。
    pub async fn mount_member(&self, project_id: i64, user_id: i64, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(self.api(&format!(
                "/projects/{project_id}/members/all/{user_id}"
            ))))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    /// `access_level`: 30 = Developer、40 = Maintainer。
    pub fn project_json(&self, id: i64, path_with_namespace: &str, access_level: i64) -> Value {
        let name = path_with_namespace.rsplit('/').next().unwrap_or_default();
        json!({
            "id": id,
            "name": name,
            "path": name,
            "path_with_namespace": path_with_namespace,
            "web_url": format!("{}/{path_with_namespace}", self.url),
            "default_branch": "main",
            "permissions": {
                "project_access": { "access_level": access_level, "notification_level": 3 },
                "group_access": null,
            },
        })
    }

    /// 連携の認可のトークンの交換（`access_token` を返す）。
    pub async fn mount_token_exchange(&self) {
        Mock::given(method("POST"))
            .and(path("/gitlab/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": GITLAB_USER_TOKEN,
                "token_type": "Bearer",
                "scope": "api",
            })))
            .mount(&self.server)
            .await;
    }

    /// `GET /metadata`（bot の token。匿名は `401`）。
    pub async fn mount_metadata(&self, version: &str) {
        Mock::given(method("GET"))
            .and(path(self.api("/metadata")))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "version": version,
                "revision": "abcdef0",
                "enterprise": false,
            })))
            .mount(&self.server)
            .await;
    }

    /// 利用者から見たプロジェクト（`GET /projects/:id`）。
    pub async fn mount_user_project(&self, id: i64, path_with_namespace: &str, access_level: i64) {
        Mock::given(method("GET"))
            .and(path(self.api(&format!("/projects/{id}"))))
            .and(header("authorization", user_auth().as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(self.project_json(
                id,
                path_with_namespace,
                access_level,
            )))
            .mount(&self.server)
            .await;
    }

    /// bot から見たプロジェクト。`access_level` は 30（Developer）以上で連携できる。
    pub async fn mount_bot_project(&self, id: i64, path_with_namespace: &str, access_level: i64) {
        Mock::given(method("GET"))
            .and(path(self.api(&format!("/projects/{id}"))))
            .and(header("private-token", GITLAB_BOT_TOKEN))
            .respond_with(ResponseTemplate::new(200).set_body_json(self.project_json(
                id,
                path_with_namespace,
                access_level,
            )))
            .mount(&self.server)
            .await;
    }

    /// hook の作成（利用者）。`signing_token_present` は応答の印（署名に対応しない版は `false`）。
    pub async fn mount_create_hook(&self, project: i64, hook_id: i64, signing_token_present: bool) {
        Mock::given(method("POST"))
            .and(path(self.api(&format!("/projects/{project}/hooks"))))
            .and(header("authorization", user_auth().as_str()))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": hook_id,
                "url": "https://task.example.com/api/v1/gitlab/webhook/x",
                "signing_token_present": signing_token_present,
                "enable_ssl_verification": true,
                "push_events": true,
                "merge_requests_events": true,
                "note_events": true,
                "issues_events": true,
                "created_at": chrono::Utc::now(),
            })))
            .mount(&self.server)
            .await;
    }

    /// hook の作成を `status` で断らせる。`body` は GitLab の誤りの文（秘密を含めて返す想定）。
    pub async fn mount_create_hook_error(&self, project: i64, status: u16, body: &str) {
        Mock::given(method("POST"))
            .and(path(self.api(&format!("/projects/{project}/hooks"))))
            .respond_with(ResponseTemplate::new(status).set_body_string(body))
            .mount(&self.server)
            .await;
    }

    /// hook の削除。資格情報は問わずに `status` を返す（どちらで消したかは要求から読む）。
    pub async fn mount_delete_hook(&self, project: i64, hook_id: i64, status: u16) {
        Mock::given(method("DELETE"))
            .and(path(
                self.api(&format!("/projects/{project}/hooks/{hook_id}")),
            ))
            .respond_with(ResponseTemplate::new(status))
            .mount(&self.server)
            .await;
    }

    /// 利用者が Maintainer 以上のプロジェクト一覧を `total` 件、100 件ずつのページで返す。
    /// id が 5 の倍数のものは入れ子の group `team/sub` に置く。
    pub async fn mount_member_projects(&self, total: i64) {
        let page_of = |page: i64| -> Vec<Value> {
            ((page - 1) * PER_PAGE + 1..=(page * PER_PAGE).min(total))
                .map(|id| {
                    let ns = if id % 5 == 0 { "team/sub" } else { "team" };
                    self.project_json(id, &format!("{ns}/repo-{id}"), 40)
                })
                .collect()
        };
        let last = (total + PER_PAGE - 1) / PER_PAGE;
        for page in 1..=last {
            let mut response = ResponseTemplate::new(200)
                .insert_header("x-total", total.to_string().as_str())
                .set_body_json(page_of(page));
            // 最後のページは空の値（本物と同じ）
            let next = if page < last {
                (page + 1).to_string()
            } else {
                String::new()
            };
            response = response.insert_header("x-next-page", next.as_str());
            Mock::given(method("GET"))
                .and(path(self.api("/projects")))
                .and(query_param("membership", "true"))
                .and(query_param("min_access_level", "40"))
                .and(query_param("page", page.to_string()))
                .and(query_param("per_page", PER_PAGE.to_string()))
                .and(header("authorization", user_auth().as_str()))
                .respond_with(response)
                .mount(&self.server)
                .await;
        }
    }

    /// 届いた要求のうち、`method` と `path` が合うもの。
    pub async fn requests(&self, method: &str, path: &str) -> Vec<Request> {
        self.server
            .received_requests()
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.method.as_str() == method && r.url.path() == path)
            .collect()
    }

    /// 届いた要求の総数（許可の一覧に無い URL では 0 のまま、を縛るのに使う）。
    pub async fn request_count(&self) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap_or_default()
            .len()
    }
}

pub fn header_of(request: &Request, name: &str) -> String {
    request
        .headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}
