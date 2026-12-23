//! API クライアント。応答は `payload` の型でそのまま受ける。
//!
//! 手書きの型を挟まないのは、フィールド名の食い違いを実行時ではなくコンパイル時に
//! 出したいため（#647 で手書き `paths.ts` が実際の応答とずれていた）。

use payload::personal_tokens::PersonalTokenTenants;
use payload::tenants::TenantRef;
use reqwest::{Method, StatusCode, Url};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::{RuntimeConfig, Source};
use crate::error::{CliError, Result};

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
        let response = self.http.request(method, url).send().await?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if status.is_success() {
            Ok(())
        } else {
            Err(self.http_error(status, &body))
        }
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
        let mut request = self.http.request(method, url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await?;
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(self.http_error(status, &text));
        }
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
}
