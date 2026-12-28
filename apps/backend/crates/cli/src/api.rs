//! API クライアント。応答は `payload` の型でそのまま受ける。
//!
//! 手書きの型を挟まないのは、フィールド名の食い違いを実行時ではなくコンパイル時に
//! 出したいため（#647 で手書き `paths.ts` が実際の応答とずれていた）。

use payload::personal_tokens::PersonalTokenTenants;
use payload::tenants::TenantRef;
use reqwest::{Method, StatusCode, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;

use std::time::Duration;

use crate::config::{RuntimeConfig, Source};
use crate::error::{CliError, Result};

/// 接続の上限（`probe.rs` と同じ）。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 1 回の要求の全体の上限。いちばん重い一括作成（100 件）も DB への書き込みだけで済む。
/// 本文を読み切るまでを含むので、遅い回線で大きな一覧を引くときは `TASK_TIMEOUT` で延ばす。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// `TASK_TIMEOUT`（秒、1 以上の整数）で全体の上限だけを上書きする。空は未設定として扱う
fn request_timeout(raw: Option<&str>) -> Result<Duration> {
    match raw.map(str::trim) {
        None | Some("") => Ok(REQUEST_TIMEOUT),
        Some(value) => match value.parse::<u64>() {
            Ok(secs) if secs > 0 => Ok(Duration::from_secs(secs)),
            _ => Err(CliError::validation(
                "TASK_TIMEOUT must be a whole number of seconds, 1 or more",
            )),
        },
    }
}

pub struct ApiClient {
    http: reqwest::Client,
    base: Url,
    tenant_id: String,
    /// 公開 API で解決したテナント UUID。匿名では最初の `tenant_id` が display_id なので、
    /// プロジェクトを引いた後に差し替える
    resolved_tenant_id: std::sync::OnceLock<String>,
    /// トークン無しの匿名クライアントか（GET だけを許す）
    anonymous: bool,
    /// 明示した tenant の由来。自動解決・tenant 無しの口では `None`
    tenant_source: Option<Source>,
    /// テナントを名前（slug）で指したときの、その slug。ID に直した結果と並べて持つ
    tenant_slug: Option<String>,
    /// トークンが特定のプロジェクトに限られているか。tenant を `/me` から引いたときだけ分かる
    /// （明示した経路は `/me` を読まないので `false` のまま）
    project_restricted: bool,
}

impl ApiClient {
    pub fn new(config: RuntimeConfig) -> Result<Self> {
        let timeout = request_timeout(std::env::var("TASK_TIMEOUT").ok().as_deref())?;
        Self::with_timeout(config, timeout)
    }

    fn with_timeout(config: RuntimeConfig, timeout: Duration) -> Result<Self> {
        let base = Url::parse(&config.api_url).map_err(|err| {
            CliError::validation(format!("Invalid api_url {}: {err}", config.api_url))
        })?;
        let mut headers = reqwest::header::HeaderMap::new();
        let anonymous = config.token.is_none();
        if let Some(token) = &config.token {
            headers.insert(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {token}").parse().map_err(|_| {
                    CliError::validation("The configured token is not a valid header value")
                })?,
            );
        }
        headers.insert(reqwest::header::ACCEPT, "application/json".parse().unwrap());
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(timeout)
            // 辿ると POST が本文なしの GET に変わり、別のオリジンでは Authorization も落ちる
            .redirect(reqwest::redirect::Policy::none())
            // HTTP/2 の REFUSED_STREAM などでも同じ要求を出し直さない（1 回の呼び出しで要求は 1 つ）
            .retry(reqwest::retry::never())
            .build()
            .map_err(CliError::from)?;
        let (tenant_id, tenant_source) = config.tenant.unzip();
        Ok(Self {
            http,
            base,
            tenant_id: tenant_id.unwrap_or_default(),
            resolved_tenant_id: std::sync::OnceLock::new(),
            anonymous,
            tenant_source,
            tenant_slug: None,
            project_restricted: false,
        })
    }

    /// 行き先のテナントを決める。
    ///
    /// - 明示が UUID: そのまま使う（何も叩かない）。
    /// - 明示が UUID でない: 名前（slug）として `GET /v1/tenants` から ID に直す。
    /// - 明示なし: トークンの束縛先を `/me` から引く。束縛が 1 つならそれを使う。複数なら、
    ///   黙って 1 つを選ぶと別のテナントへ書き込みかねないので、明示を求めて止まる（要求は送らない）。
    ///
    /// 設定には書かない。トークンを替えたときに古いテナントが残るため
    pub(crate) async fn resolve_tenant(mut self) -> Result<Self> {
        if self.anonymous {
            // 匿名では display_id のまま公開 API のパスに使う（一覧の解決はトークンが要る）
            self.tenant_id = self.tenant_id.trim().to_string();
            return Ok(self);
        }
        if self.tenant_source.is_some() {
            self.tenant_id = self.tenant_id.trim().to_string();
            if crate::resolve::is_uuid(&self.tenant_id) {
                return Ok(self);
            }
            let name = self.tenant_id.clone();
            let picked = self.lookup_tenant(&name).await?;
            self.tenant_id = picked.id.to_string();
            self.tenant_slug = Some(picked.display_id);
            return Ok(self);
        }
        let identity: PersonalTokenTenants =
            self.get(&["v1", "personal_tokens", "me"], &[]).await?;
        self.project_restricted = identity.allowed_project_ids.is_some();
        self.tenant_id = match identity.bound_tenant_ids().as_slice() {
            [only] => only.to_string(),
            [] => return Err(CliError::new("The token is not bound to any tenant")),
            many => {
                // 名前は補足。引けなくても（`read:tenant` が無い・通信の失敗）ID だけでこの
                // エラーを報告する。ここは既にエラーを返す途中なので、名前の取得の失敗は握り潰す
                let names = self.list_tenants().await.unwrap_or_default();
                let candidates = many
                    .iter()
                    .map(|id| match names.iter().find(|tenant| tenant.id == *id) {
                        Some(tenant) => format!("{} ({id})", tenant.display_id),
                        None => id.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(CliError::validation(format!(
                    "This token can be used in {} tenants: {candidates}. Choose one with --tenant <name or UUID>, TASK_TENANT, `tenant` in .koyori-task.yaml (`task init` writes it), or `task config set default_tenant <name or UUID>`.",
                    many.len()
                )));
            }
        };
        Ok(self)
    }

    pub(crate) async fn resolve_tenant_arg(&self, tenant: &str) -> Result<String> {
        if crate::resolve::is_uuid(tenant) {
            return Ok(tenant.to_string());
        }
        Ok(self.lookup_tenant(tenant).await?.id.to_string())
    }

    async fn lookup_tenant(&self, name: &str) -> Result<TenantRef> {
        let tenants = self.list_tenants().await.map_err(|mut err| {
            if err.exit_code == 4 {
                err.message = format!(
                    "Cannot look up the tenant \"{name}\" by name: the token needs the read:tenant scope. Use the tenant UUID instead."
                );
            }
            err
        })?;
        pick_tenant(&tenants, name).cloned()
    }

    /// トークンが特定のプロジェクトに限られていると分かっているか（`resolve_tenant` が `/me` を読んだときだけ）。
    pub(crate) fn project_restricted(&self) -> bool {
        self.project_restricted
    }

    /// 画面の URL。`api_url` が `<画面の URL>/api` の形のときだけ分かる（API は画面の URL を返さない）。
    pub(crate) fn web_base(&self) -> Option<Url> {
        web_base_of(&self.base)
    }

    /// タスクの画面の URL を組み立てるのに要るもの。作る前に引いておく
    /// （作ったあとで失敗すると、呼び出し側が再実行して二重に起票する）。
    ///
    /// - `api_url` が `<画面の URL>/api` の形でなければ `None`（何も叩かない）。
    /// - テナントの slug が分からなければ `GET /v1/tenants` で引く。`read:tenant` が無い（403）
    ///   ときは `None`。ほかの失敗は返す。
    pub(crate) async fn web_location(&self) -> Result<Option<WebLocation>> {
        let Some(base) = self.web_base() else {
            return Ok(None);
        };
        Ok(self
            .tenant_slug()
            .await?
            .map(|tenant_slug| WebLocation { base, tenant_slug }))
    }

    /// 行き先のテナントの slug。名前で指したならその slug、無ければ `GET /v1/tenants` で引く。
    /// `read:tenant` が無い（403）か一覧に無ければ `None`。ほかの失敗は返す。
    pub(crate) async fn tenant_slug(&self) -> Result<Option<String>> {
        if self.anonymous {
            // 匿名では tenant_id が display_id そのもの。認証の要る一覧は引かない
            return Ok(Some(self.display_tenant().to_string()));
        }
        if let Some(slug) = &self.tenant_slug {
            return Ok(Some(slug.clone()));
        }
        let tenants = match self.list_tenants().await {
            Ok(tenants) => tenants,
            Err(err) if err.exit_code == 4 => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok(tenants
            .into_iter()
            .find(|tenant| tenant.id.to_string() == self.tenant_id)
            .map(|tenant| tenant.display_id))
    }

    /// このトークンで使えるテナント（`GET /v1/tenants`）。scope `read:tenant` が要る。
    pub(crate) async fn list_tenants(&self) -> Result<Vec<TenantRef>> {
        self.get(&["v1", "tenants"], &[]).await
    }

    pub fn tenant_id(&self) -> &str {
        self.resolved_tenant_id
            .get()
            .map(String::as_str)
            .unwrap_or(&self.tenant_id)
    }

    /// 匿名の表示用テナント ID（display_id）。
    pub(crate) fn display_tenant(&self) -> &str {
        &self.tenant_id
    }

    pub(crate) fn is_anonymous(&self) -> bool {
        self.anonymous
    }

    /// 公開 API で引いたテナント UUID に差し替える（匿名の読み取りで使う）。
    pub(crate) fn set_resolved_tenant_id(&self, tenant_id: String) {
        let _ = self.resolved_tenant_id.set(tenant_id);
    }

    pub async fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<T> {
        self.send(Method::GET, segments, query, None::<&()>).await
    }

    /// 1 ページ分を読み、続きのカーソル（`X-Next-Cursor`）も返す。
    pub async fn get_page<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<(T, Option<String>)> {
        let (text, headers) = self
            .send_raw(Method::GET, segments, query, None::<&()>)
            .await?;
        let next_cursor = headers
            .get("x-next-cursor")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let data = Self::parse_response(&text, self.url(segments, query)?.path())?;
        Ok((data, next_cursor))
    }

    pub async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &B,
    ) -> Result<T> {
        self.send(Method::POST, segments, &[], Some(body)).await
    }

    pub async fn put<B: Serialize, T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &B,
    ) -> Result<T> {
        self.send(Method::PUT, segments, &[], Some(body)).await
    }

    pub async fn patch<B: Serialize, T: DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &B,
    ) -> Result<T> {
        self.send(Method::PATCH, segments, &[], Some(body)).await
    }

    /// 本文を返さない削除。204 を空応答の失敗と取り違えないよう別扱いにする。
    pub async fn delete(&self, segments: &[&str]) -> Result<()> {
        self.send_no_content(Method::DELETE, segments).await
    }

    /// 本文を返さない更新（全件既読など）。
    pub async fn patch_no_content(&self, segments: &[&str]) -> Result<()> {
        self.send_no_content(Method::PATCH, segments).await
    }

    async fn send_no_content(&self, method: Method, segments: &[&str]) -> Result<()> {
        self.reject_anonymous_write(&method)?;
        let url = self.url(segments, &[])?;
        let response = self
            .dispatch(&method, self.http.request(method.clone(), url))
            .await?;
        let status = response.status();
        if status.is_success() {
            // 本文は使わない。成功はステータスで分かっている
            return Ok(());
        }
        // ステータスで分類するので、本文の読み取りの失敗は空として扱う
        let body = response.text().await.unwrap_or_default();
        Err(self.http_error(status, &body))
    }

    /// 送信し、3xx は辿らずに止める。
    async fn dispatch(
        &self,
        method: &Method,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let response = request
            .send()
            .await
            .map_err(|err| transport_error(method, err))?;
        if response.status().is_redirection() {
            return Err(redirect_error(&response));
        }
        Ok(response)
    }

    fn reject_anonymous_write(&self, method: &Method) -> Result<()> {
        if self.anonymous && *method != Method::GET {
            return Err(CliError::validation(
                "This operation requires authentication; anonymous mode only reads public projects",
            ));
        }
        Ok(())
    }

    async fn send_raw<B: Serialize>(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<&B>,
    ) -> Result<(String, reqwest::header::HeaderMap)> {
        self.reject_anonymous_write(&method)?;
        let url = self.url(segments, query)?;
        let mut request = self.http.request(method.clone(), url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = self.dispatch(&method, request).await?;
        let status = response.status();
        let headers = response.headers().clone();
        if !status.is_success() {
            // ステータスで分類するので、本文の読み取りの失敗は空として扱う
            let text = response.text().await.unwrap_or_default();
            return Err(self.http_error(status, &text));
        }
        let text = response
            .text()
            .await
            .map_err(|err| body_error(&method, status, err))?;
        Ok((text, headers))
    }

    fn parse_response<T: DeserializeOwned>(text: &str, path: &str) -> Result<T> {
        if text.trim().is_empty() {
            return Err(CliError::new("API returned empty response"));
        }
        serde_json::from_str(text).map_err(|err| {
            // 応答の形が型と合わないのは、たいてい API 側の変更に追いついていない状態。
            // 握り潰すと「なぜか空」に見えるので、どこで何が合わないかを出す
            CliError::new(format!(
                "Cannot parse the API response for {path}: {err}. \
                 The CLI may be older than the server; update to the latest release."
            ))
        })
    }

    async fn send<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<&B>,
    ) -> Result<T> {
        let (text, _headers) = self.send_raw(method, segments, query, body).await?;
        let path = self.url(segments, query)?.path().to_string();
        Self::parse_response(&text, &path)
    }

    /// 明示 tenant で 403 を受けたら、tenant を外す案内を 1 行添える。
    /// 自動解決した tenant はトークンの束縛先そのものなので添えない
    fn http_error(&self, status: StatusCode, body: &str) -> CliError {
        // 匿名は資格情報を送っていない。401 は「公開されていないか、対象が無い」の 5 にする
        if self.anonymous && status == StatusCode::UNAUTHORIZED {
            return CliError::not_found("Resource not found or is no longer public");
        }
        let mut err = CliError::http(status.as_u16(), body);
        if let (StatusCode::FORBIDDEN, Some(source)) = (status, &self.tenant_source) {
            err.message = format!("{}\n{}", err.message, source.forbidden_hint());
        }
        err
    }

    fn url(&self, segments: &[&str], query: &[(&str, String)]) -> Result<Url> {
        let mut url = self.base.clone();
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| CliError::validation("api_url must be an http(s) URL"))?;
            // ベース URL がパス付き（`https://host/api`）でも繋がるよう、末尾の空要素を落とす
            path.pop_if_empty();
            path.extend(segments);
        }
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, value);
            }
        }
        Ok(url)
    }
}

/// 画面の URL の組み立て元。
pub(crate) struct WebLocation {
    base: Url,
    tenant_slug: String,
}

impl WebLocation {
    /// `{画面の URL}/{テナントの slug}/projects/{KEY}/tasks/{KEY}-{seq_id}`
    /// （メールの URL・frontend の `task-display` と同じ形）。
    pub(crate) fn task_url(&self, project_key: &str, seq_id: i32) -> String {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend([
                self.tenant_slug.as_str(),
                "projects",
                project_key,
                "tasks",
                &format!("{project_key}-{seq_id}"),
            ]);
        }
        url.to_string()
    }
}

/// `api_url` から画面の URL を引く。`<画面の URL>/api` の形でなければ `None`。
/// 返す URL は画面に出すので、`api_url` に入っていた資格情報（username と password）は落とす。
pub(crate) fn web_base_of(api_url: &Url) -> Option<Url> {
    let mut url = api_url.clone();
    url.set_query(None);
    url.set_fragment(None);
    // http(s) の URL では失敗しない。失敗する形（host の無い URL）なら画面の URL は出さない
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    {
        let mut path = url.path_segments_mut().ok()?;
        path.pop_if_empty();
    }
    if url.path_segments()?.next_back()? != "api" {
        return None;
    }
    url.path_segments_mut().ok()?.pop();
    Some(url)
}

/// 名前（slug）に合うテナント。完全一致を優先し、無ければ大文字小文字を無視して照合する
/// （プロジェクトや状態の名前解決と同じ優先）。無視した照合で複数に合うなら、選ばずに候補を示す。
fn pick_tenant<'a>(tenants: &'a [TenantRef], name: &str) -> Result<&'a TenantRef> {
    let describe = |list: Vec<&TenantRef>| {
        list.iter()
            .map(|tenant| format!("{} ({})", tenant.display_id, tenant.id))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(exact) = tenants.iter().find(|tenant| tenant.display_id == name) {
        return Ok(exact);
    }
    let folded: Vec<&TenantRef> = tenants
        .iter()
        .filter(|tenant| tenant.display_id.eq_ignore_ascii_case(name))
        .collect();
    match folded.as_slice() {
        [only] => Ok(only),
        [] => {
            let usable = if tenants.is_empty() {
                "none".to_string()
            } else {
                describe(tenants.iter().collect())
            };
            Err(CliError::validation(format!(
                "Tenant not found: {name} (this token can be used in: {usable})"
            )))
        }
        _ => Err(CliError::validation(format!(
            "Ambiguous tenant: {name} (candidates: {}); specify a UUID",
            describe(folded)
        ))),
    }
}

/// 送信の失敗。届いた可能性がある GET 以外には、やり直す前に確かめる案内を添える。
fn transport_error(method: &Method, err: reqwest::Error) -> CliError {
    let reached = !err.is_connect() && !err.is_builder();
    let mut error = CliError::from(err);
    if *method != Method::GET && reached {
        error.message.push_str(
            "\nThe server may have already processed this request; check the result before retrying.",
        );
    }
    error
}

fn redirect_error(response: &reqwest::Response) -> CliError {
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        // 相対・スキームなしの参照は要求の URL で解決してから userinfo を落として出す。
        // query と fragment は署名や一時トークンを含みうるので出さない
        .map(|location| match response.url().join(location) {
            Ok(mut url) => {
                url.set_query(None);
                url.set_fragment(None);
                crate::probe::display_url(url.as_str())
            }
            Err(_) => crate::probe::display_url(location.split(['?', '#']).next().unwrap_or("")),
        })
        .unwrap_or_else(|| "(no Location)".to_string());
    CliError::validation(format!(
        "The API answered {} and redirected to {location}; the request was not followed. \
         Fix api_url (`task config set api_url <url>`, TASK_API_URL or --api-url).",
        response.status().as_u16()
    ))
}

/// 2xx の本文を読めなかった。GET 以外ではサーバー側の処理は済んでいる。
fn body_error(method: &Method, status: StatusCode, err: reqwest::Error) -> CliError {
    let mut message = format!(
        "reading the response body failed: {}",
        crate::error::describe(&err)
    );
    if *method != Method::GET {
        message.push_str(&format!(
            "\nThe server answered {} and has processed this request; check the result before retrying.",
            status.as_u16()
        ));
    }
    CliError::new(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(api_url: &str) -> ApiClient {
        ApiClient::new(RuntimeConfig {
            api_url: api_url.into(),
            token: Some("token-1".into()),
            tenant: Some((
                "tenant-1".into(),
                Source::HomeConfig("/home/me/.config/task/config.yaml".into()),
            )),
        })
        .unwrap()
    }

    #[test]
    fn builds_urls_below_a_base_that_already_has_a_path() {
        let url = client("https://api.invalid/api")
            .url(&["v1", "auth", "me"], &[])
            .unwrap();
        assert_eq!(url.as_str(), "https://api.invalid/api/v1/auth/me");
    }

    #[test]
    fn percent_encodes_path_parameters_so_a_key_cannot_escape_its_segment() {
        let url = client("https://api.invalid")
            .url(
                &["v1", "tenants", "tenant-1", "projects", "../../admin"],
                &[],
            )
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://api.invalid/v1/tenants/tenant-1/projects/..%2F..%2Fadmin"
        );
    }

    #[test]
    fn appends_query_parameters_in_the_given_order() {
        let url = client("https://api.invalid")
            .url(
                &["v1", "reviews"],
                &[("pr", "618".into()), ("repo", "acme/old".into())],
            )
            .unwrap();
        assert_eq!(url.query(), Some("pr=618&repo=acme%2Fold"));
    }

    #[test]
    fn keeps_an_empty_repo_filter_distinguishable_from_an_absent_one() {
        // 空文字は「連携を張る前のラウンド」を指す。落とすと到達手段が無くなる
        let url = client("https://api.invalid")
            .url(&["v1", "reviews"], &[("repo", String::new())])
            .unwrap();
        assert_eq!(url.query(), Some("repo="));
    }

    fn tenant(id: u128, slug: &str) -> TenantRef {
        TenantRef {
            id: uuid::Uuid::from_u128(id),
            display_id: slug.into(),
            name: slug.to_uppercase(),
        }
    }

    #[test]
    fn picks_a_tenant_by_exact_name_before_a_case_insensitive_one() {
        let tenants = [tenant(1, "Acme"), tenant(2, "acme"), tenant(3, "dmm")];
        assert_eq!(pick_tenant(&tenants, "acme").unwrap().id.as_u128(), 2);
        assert_eq!(pick_tenant(&tenants, "Acme").unwrap().id.as_u128(), 1);
        assert_eq!(pick_tenant(&tenants, "dmm").unwrap().id.as_u128(), 3);
        // 大文字小文字だけが違う一致が 1 件なら、それを選ぶ
        assert_eq!(pick_tenant(&tenants, "DMM").unwrap().id.as_u128(), 3);
    }

    /// 大文字小文字を無視した一致が複数あるとき、先頭を黙って選ぶと別のテナントを操作してしまう。
    #[test]
    fn an_ambiguous_case_insensitive_tenant_name_lists_the_candidates() {
        let tenants = [tenant(1, "Acme"), tenant(2, "acme"), tenant(3, "dmm")];
        let err = pick_tenant(&tenants, "ACME").unwrap_err();
        assert_eq!(err.exit_code, 2);
        assert!(
            err.message.contains("Ambiguous tenant: ACME"),
            "{}",
            err.message
        );
        assert!(
            err.message
                .contains(&format!("Acme ({})", uuid::Uuid::from_u128(1)))
        );
        assert!(
            err.message
                .contains(&format!("acme ({})", uuid::Uuid::from_u128(2)))
        );
        assert!(!err.message.contains("dmm"), "{}", err.message);
    }

    #[test]
    fn an_unknown_tenant_name_lists_the_usable_tenants() {
        let tenants = [tenant(1, "acme"), tenant(2, "dmm")];
        let err = pick_tenant(&tenants, "nope").unwrap_err();
        assert_eq!(err.exit_code, 2);
        assert!(
            err.message.contains("Tenant not found: nope"),
            "{}",
            err.message
        );
        assert!(err.message.contains("acme ("), "{}", err.message);
        assert!(err.message.contains("dmm ("), "{}", err.message);
        let err = pick_tenant(&[], "nope").unwrap_err();
        assert!(err.message.contains("none"), "{}", err.message);
    }

    #[test]
    fn the_web_base_is_the_api_url_without_the_api_segment() {
        let base = |url: &str| client(url).web_base().map(|url| url.to_string());
        assert_eq!(base("https://h/api").as_deref(), Some("https://h/"));
        assert_eq!(base("https://h/x/api/").as_deref(), Some("https://h/x"));
        assert_eq!(base("https://h"), None);
        assert_eq!(base("https://h/v2"), None);
        assert_eq!(base("https://h/api/v2"), None);
    }

    #[test]
    fn the_web_base_drops_the_username_and_password() {
        let base = |url: &str| client(url).web_base().map(|url| url.to_string());
        assert_eq!(
            base("https://alice:secret@h/api").as_deref(),
            Some("https://h/")
        );
        assert_eq!(
            base("https://alice@h/x/api").as_deref(),
            Some("https://h/x")
        );
        assert_eq!(base("https://:secret@h/api").as_deref(), Some("https://h/"));
    }

    #[test]
    fn builds_the_task_url_from_the_web_base() {
        for (api_url, expected) in [
            ("https://h/api", "https://h/acme/projects/APP/tasks/APP-7"),
            (
                "https://h/x/api/",
                "https://h/x/acme/projects/APP/tasks/APP-7",
            ),
        ] {
            let location = WebLocation {
                base: client(api_url).web_base().unwrap(),
                tenant_slug: "acme".into(),
            };
            assert_eq!(location.task_url("APP", 7), expected);
        }
    }

    // ---- 通信の失敗の扱い（TASK-941） ----

    use serde_json::{Value, json};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn post_x(api: &ApiClient) -> Result<Value> {
        api.post(&["v1", "x"], &json!({"a": 1})).await
    }

    async fn get_x(api: &ApiClient) -> Result<Value> {
        api.get(&["v1", "x"], &[]).await
    }

    #[tokio::test]
    async fn gives_up_on_a_slow_response() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/x"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({}))
                    .set_delay(std::time::Duration::from_secs(5)),
            )
            .mount(&server)
            .await;
        let api = ApiClient::with_timeout(
            RuntimeConfig {
                api_url: server.uri(),
                token: Some("token-1".into()),
                tenant: None,
            },
            Duration::from_millis(200),
        )
        .unwrap();
        let started = std::time::Instant::now();
        let get = get_x(&api).await.unwrap_err();
        let post = post_x(&api).await.unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!((get.exit_code, post.exit_code), (1, 1));
        assert!(get.message.contains("timed out"), "{}", get.message);
        assert!(
            !get.message.contains("may have already processed"),
            "{}",
            get.message
        );
        assert!(post.message.contains("timed out"), "{}", post.message);
        assert!(
            post.message.contains("may have already processed"),
            "{}",
            post.message
        );
    }

    #[tokio::test]
    async fn does_not_follow_a_redirect_and_sends_a_single_request() {
        let server = MockServer::start().await;
        let location = format!("{}/elsewhere", server.uri());
        Mock::given(method("POST"))
            .and(path("/v1/x"))
            .respond_with(ResponseTemplate::new(301).insert_header("Location", location.as_str()))
            .expect(1)
            .mount(&server)
            .await;
        let err = post_x(&client(&server.uri())).await.unwrap_err();
        assert_eq!(err.exit_code, 2, "{}", err.message);
        assert!(err.message.contains(&location), "{}", err.message);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_created_response_is_still_parsed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/x"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 1})))
            .mount(&server)
            .await;
        let value = post_x(&client(&server.uri())).await.unwrap();
        assert_eq!(value, json!({"id": 1}));
    }

    #[tokio::test]
    async fn does_not_send_the_token_to_another_port_named_by_a_redirect() {
        let server = MockServer::start().await;
        let other = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", format!("{}/v1/x", other.uri())),
            )
            .mount(&server)
            .await;
        let err = post_x(&client(&server.uri())).await.unwrap_err();
        assert_eq!(err.exit_code, 2, "{}", err.message);
        assert!(other.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn hides_userinfo_in_the_location_and_names_a_missing_one() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/x"))
            .respond_with(
                ResponseTemplate::new(301).insert_header("Location", "https://alice:secret@h/x"),
            )
            .mount(&server)
            .await;
        Mock::given(path("/v1/y"))
            .respond_with(ResponseTemplate::new(302))
            .mount(&server)
            .await;
        let api = client(&server.uri());
        let err = get_x(&api).await.unwrap_err();
        assert!(err.message.contains("https://h/x"), "{}", err.message);
        assert!(
            !err.message.contains("secret") && !err.message.contains("alice"),
            "{}",
            err.message
        );
        let err = api.get::<Value>(&["v1", "y"], &[]).await.unwrap_err();
        assert!(err.message.contains("(no Location)"), "{}", err.message);
        assert_eq!(err.exit_code, 2);
    }

    #[tokio::test]
    async fn drops_the_query_and_fragment_of_the_location() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/x"))
            .respond_with(ResponseTemplate::new(301).insert_header(
                "Location",
                "https://h/login?sig=secret-sig#token=secret-tok",
            ))
            .mount(&server)
            .await;
        Mock::given(path("/v1/y"))
            .respond_with(
                ResponseTemplate::new(301).insert_header("Location", "/next?sig=secret-sig"),
            )
            .mount(&server)
            .await;
        let api = client(&server.uri());
        let err = get_x(&api).await.unwrap_err();
        assert!(
            err.message.contains("to https://h/login;"),
            "{}",
            err.message
        );
        assert!(!err.message.contains("secret"), "{}", err.message);
        let err = api.get::<Value>(&["v1", "y"], &[]).await.unwrap_err();
        assert!(
            err.message.contains(&format!("to {}/next;", server.uri())),
            "{}",
            err.message
        );
        assert!(!err.message.contains("secret"), "{}", err.message);
    }

    #[test]
    fn task_timeout_overrides_only_the_whole_request_limit() {
        assert_eq!(request_timeout(None).unwrap(), REQUEST_TIMEOUT);
        assert_eq!(request_timeout(Some("")).unwrap(), REQUEST_TIMEOUT);
        assert_eq!(
            request_timeout(Some(" 600 ")).unwrap(),
            Duration::from_secs(600)
        );
        for bad in ["0", "-1", "1.5", "10s", "abc"] {
            let err = request_timeout(Some(bad)).unwrap_err();
            assert_eq!(err.exit_code, 2, "{bad}: {}", err.message);
            assert!(err.message.contains("TASK_TIMEOUT"), "{}", err.message);
        }
    }

    #[tokio::test]
    async fn resolves_a_relative_location_before_showing_it() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/x"))
            .respond_with(ResponseTemplate::new(301).insert_header("Location", "/teams/@ops/api"))
            .mount(&server)
            .await;
        Mock::given(path("/v1/y"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", "//alice:secret@new.example.com/api"),
            )
            .mount(&server)
            .await;
        let api = client(&server.uri());
        let err = get_x(&api).await.unwrap_err();
        let expected = format!("{}/teams/@ops/api", server.uri());
        assert!(err.message.contains(&expected), "{}", err.message);
        let err = api.get::<Value>(&["v1", "y"], &[]).await.unwrap_err();
        assert!(
            err.message.contains("http://new.example.com/api"),
            "{}",
            err.message
        );
        assert!(
            !err.message.contains("secret") && !err.message.contains("alice"),
            "{}",
            err.message
        );
    }

    /// 1 接続だけ受け、要求を読み切ってから `response` を書いて閉じる。
    fn truncating_server(response: &'static str) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf);
                if let Some(end) = text.find("\r\n\r\n") {
                    let length = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            stream.write_all(response.as_bytes()).unwrap();
        });
        format!("http://{addr}")
    }

    const TRUNCATED_CREATED: &str = "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"id\":";

    #[tokio::test]
    async fn reports_a_truncated_body_after_a_create_as_possibly_processed() {
        let err = post_x(&client(&truncating_server(TRUNCATED_CREATED)))
            .await
            .unwrap_err();
        assert_eq!(err.exit_code, 1);
        assert!(
            err.message.contains("reading the response body failed"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("has processed this request"),
            "{}",
            err.message
        );

        let err = get_x(&client(&truncating_server(TRUNCATED_CREATED)))
            .await
            .unwrap_err();
        assert!(
            err.message.contains("reading the response body failed"),
            "{}",
            err.message
        );
        assert!(!err.message.contains("has processed"), "{}", err.message);
    }

    #[tokio::test]
    async fn classifies_an_error_status_even_when_its_body_is_cut() {
        let server =
            truncating_server("HTTP/1.1 401 Unauthorized\r\nContent-Length: 100\r\n\r\n{\"mess");
        let err = post_x(&client(&server)).await.unwrap_err();
        assert_eq!(err.exit_code, 3, "{}", err.message);
    }

    #[tokio::test]
    async fn names_the_cause_of_a_refused_connection_without_the_retry_warning() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = post_x(&client(&format!("http://127.0.0.1:{port}")))
            .await
            .unwrap_err();
        assert_eq!(err.exit_code, 1);
        assert!(
            err.message.to_lowercase().contains("refused"),
            "{}",
            err.message
        );
        assert!(
            !err.message.contains("may have already processed"),
            "{}",
            err.message
        );
    }

    #[tokio::test]
    async fn delete_succeeds_on_no_content_and_stops_at_a_redirect() {
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .and(path("/v1/gone"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v1/moved"))
            .respond_with(
                ResponseTemplate::new(301)
                    .insert_header("Location", format!("{}/v1/gone", server.uri())),
            )
            .mount(&server)
            .await;
        let api = client(&server.uri());
        api.delete(&["v1", "gone"]).await.unwrap();
        let err = api.delete(&["v1", "moved"]).await.unwrap_err();
        assert_eq!(err.exit_code, 2, "{}", err.message);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}
