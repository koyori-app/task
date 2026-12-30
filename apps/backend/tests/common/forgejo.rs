//! Forgejo のインスタンスの mock（wiremock）。
//!
//! インスタンスは `{mock}/git` のサブパスに置く。資格情報の種別を照合し、Bot の要求は
//! `Authorization: token {FORGEJO_BOT_TOKEN}`、利用者の要求は `Bearer {FORGEJO_USER_TOKEN}` の
//! ときだけ答える。どの口にも当たらない要求（逆の組み合わせを含む）は `401` になる。

use serde_json::{Value, json};
use wiremock::matchers::{any, header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

pub const FORGEJO_BOT_TOKEN: &str = "forgejo-bot-token";
pub const FORGEJO_USER_TOKEN: &str = "forgejo-user-token";
pub const FORGEJO_CLIENT_ID: &str = "forgejo-client-id";
pub const FORGEJO_CLIENT_SECRET: &str = "forgejo-client-secret";
pub const FORGEJO_WEBHOOK_URL: &str = "https://task.example.com/api/v1/forgejo/webhook";

pub fn bot_auth() -> String {
    format!("token {FORGEJO_BOT_TOKEN}")
}

pub fn user_auth() -> String {
    format!("Bearer {FORGEJO_USER_TOKEN}")
}

pub struct ForgejoMock {
    pub server: MockServer,
    /// 許可の一覧に載せる instance の URL（`/git` 付き）
    pub url: String,
}

impl ForgejoMock {
    pub async fn start() -> Self {
        let server = MockServer::start().await;
        let url = format!("{}/git", server.uri());
        let mock = Self { server, url };
        mock.reset().await;
        mock
    }

    /// 張った口と届いた要求の記録を捨てる（どこにも当たらない要求の `401` と、PR の作者の
    /// write 権限は残す）。
    pub async fn reset(&self) {
        self.server.reset().await;
        Mock::given(method("GET"))
            .and(path_regex(r"/collaborators/[^/]+/permission$"))
            .and(header("authorization", bot_auth().as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "permission": "write" })),
            )
            .with_priority(200)
            .mount(&self.server)
            .await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(401))
            .with_priority(u8::MAX)
            .mount(&self.server)
            .await;
    }

    pub fn api(&self, rest: &str) -> String {
        format!("/git/api/v1{rest}")
    }

    pub fn repo_json(&self, owner: &str, name: &str, id: i64, admin: bool, push: bool) -> Value {
        json!({
            "id": id,
            "owner": { "id": 1, "login": owner },
            "name": name,
            "html_url": format!("{}/{owner}/{name}", self.url),
            "permissions": { "admin": admin, "push": push, "pull": true },
        })
    }

    /// トークンの交換（`access_token` / `refresh_token` を返す）と、その利用者の情報。
    pub async fn mount_oauth(&self, user_id: i64, login: &str, access: &str, refresh: &str) {
        Mock::given(method("POST"))
            .and(path("/git/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": access,
                "token_type": "bearer",
                "refresh_token": refresh,
                "expires_in": 3600,
            })))
            .mount(&self.server)
            .await;
        Mock::given(method("GET"))
            .and(path(self.api("/user")))
            .and(header("authorization", format!("Bearer {access}").as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": user_id,
                "login": login,
                "email": format!("{login}@forgejo.example"),
            })))
            .mount(&self.server)
            .await;
    }

    /// 連携の接続で使う、利用者のトークンの交換だけを答える。
    pub async fn mount_token_exchange(&self) {
        Mock::given(method("POST"))
            .and(path("/git/login/oauth/access_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": FORGEJO_USER_TOKEN,
                "token_type": "bearer",
            })))
            .mount(&self.server)
            .await;
    }

    /// 利用者から見たリポジトリ（`GET /repos/{owner}/{name}`）。
    pub async fn mount_user_repo(&self, owner: &str, name: &str, id: i64, admin: bool) {
        Mock::given(method("GET"))
            .and(path(self.api(&format!("/repos/{owner}/{name}"))))
            .and(header("authorization", user_auth().as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(self.repo_json(owner, name, id, admin, true)),
            )
            .mount(&self.server)
            .await;
    }

    /// Bot から見たリポジトリ。`push == false` は読み取りだけの招待。
    pub async fn mount_bot_repo(&self, owner: &str, name: &str, id: i64, push: bool) {
        Mock::given(method("GET"))
            .and(path(self.api(&format!("/repos/{owner}/{name}"))))
            .and(header("authorization", bot_auth().as_str()))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(self.repo_json(owner, name, id, false, push)),
            )
            .mount(&self.server)
            .await;
    }

    /// hook の一覧（利用者）。
    pub async fn mount_hooks(&self, owner: &str, name: &str, hooks: Value) {
        Mock::given(method("GET"))
            .and(path(self.api(&format!("/repos/{owner}/{name}/hooks"))))
            .and(header("authorization", user_auth().as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(hooks))
            .mount(&self.server)
            .await;
    }

    /// hook の作成（利用者）。返す hook の id は `hook_id`。
    pub async fn mount_create_hook(&self, owner: &str, name: &str, hook_id: i64) {
        Mock::given(method("POST"))
            .and(path(self.api(&format!("/repos/{owner}/{name}/hooks"))))
            .and(header("authorization", user_auth().as_str()))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "id": hook_id,
                "config": { "url": FORGEJO_WEBHOOK_URL, "content_type": "json" },
                "created_at": chrono::Utc::now(),
            })))
            .mount(&self.server)
            .await;
    }

    /// hook の削除。資格情報は問わずに `status` を返す（どちらで消したかは要求から読む）。
    pub async fn mount_delete_hook(&self, owner: &str, name: &str, hook_id: i64, status: u16) {
        Mock::given(method("DELETE"))
            .and(path(
                self.api(&format!("/repos/{owner}/{name}/hooks/{hook_id}")),
            ))
            .respond_with(ResponseTemplate::new(status))
            .mount(&self.server)
            .await;
    }

    /// 利用者のリポジトリ一覧を `total` 件、50 件ずつのページで返す。
    /// `id % 3 == 0` は admin でなく、`id % 5 == 0` は組織 `org` のリポジトリ。
    pub async fn mount_user_repos(&self, total: i64) {
        let page_of = |page: i64| -> Vec<Value> {
            ((page - 1) * 50 + 1..=(page * 50).min(total))
                .map(|id| {
                    let owner = if id % 5 == 0 { "org" } else { "me" };
                    self.repo_json(owner, &format!("repo-{id}"), id, id % 3 != 0, true)
                })
                .collect()
        };
        let last = (total + 49) / 50;
        for page in 1..=last {
            // 本物と同じく、どのページにも `Link` を付け、続きは `rel="next"` で示す
            let link = |page: i64, rel: &str| {
                format!(
                    "<{}{}?page={page}&limit=50>; rel=\"{rel}\"",
                    self.server.uri(),
                    self.api("/user/repos"),
                )
            };
            let mut links = vec![link(last, "last"), link(1, "first")];
            if page < last {
                links.push(link(page + 1, "next"));
            }
            let response = ResponseTemplate::new(200)
                .insert_header("X-Total-Count", total.to_string().as_str())
                .insert_header("Link", links.join(",").as_str())
                .set_body_json(page_of(page));
            Mock::given(method("GET"))
                .and(path(self.api("/user/repos")))
                .and(query_param("page", page.to_string()))
                .and(query_param("limit", "50"))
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
}

pub fn authorization(request: &Request) -> String {
    request
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}
