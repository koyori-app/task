//! 認証。トークンの保存（`login`）と削除（`logout`）は、ホームの `hosts.<api_url>.token` だけを触る。

use payload::personal_tokens::PersonalTokenIdentityResponse;
use reqwest::Url;
use serde::Serialize;
use serde_json::json;

use crate::Context;
use crate::api::{ApiClient, web_base_of};
use crate::cli::AuthCommand;
use crate::config::{self, RuntimeConfig, Source};
use crate::error::{CliError, Result};
use crate::output::{OutputOptions, print};
use crate::probe;

/// 疎通を確かめられなかったときの案内。
const PROBE_HINT: &str = "Check the URL and try again.";

pub async fn run(command: AuthCommand, context: &Context, output: OutputOptions) -> Result<i32> {
    match command {
        AuthCommand::Whoami => {
            let api = context.connect_token_only()?;
            let token: PersonalTokenIdentityResponse =
                api.get(&["v1", "personal_tokens", "me"], &[]).await?;
            print(&token, output);
        }
        AuthCommand::Login => {
            // `default_host` は見ない（ログインする先を明示か、リポジトリの行き先から取る）
            let input = match (
                &context.api_url_flag,
                context
                    .env_var("TASK_API_URL")
                    .filter(|url| !url.trim().is_empty()),
            ) {
                (Some(flag), _) => Some(flag.clone()),
                (None, Some(env)) => Some(env),
                (None, None) => context.repo_config()?.and_then(|repo| repo.api_url.clone()),
            };
            let (api_url, _, identity) = login(context, input).await?;
            if output.json {
                print(
                    &json!({
                        "api_url": api_url,
                        "username": identity.username,
                        "token_name": identity.name,
                    }),
                    output,
                );
            } else {
                println!(
                    "Logged in to {api_url} as {} (token: {})",
                    identity.username, identity.name
                );
            }
        }
        AuthCommand::Logout => {
            let (api_url, mut config) = context.api_url()?;
            let (api_url, _) = api_url.ok_or_else(config::no_api_url_error)?;
            let store = context.store();
            let removed = config.host_mut(&api_url).token.take().is_some();
            config.drop_empty_hosts();
            if removed {
                store.save(&config)?;
            }
            let message = if removed {
                format!(
                    "Removed the token for {api_url} from {}",
                    store.path().display()
                )
            } else {
                format!("No token was saved for {api_url}")
            };
            if output.json {
                print(&json!({ "api_url": api_url, "removed": removed }), output);
            } else {
                println!("{message}");
            }
        }
        AuthCommand::Status => status(context, output).await?,
    }
    Ok(0)
}

fn ask(context: &Context, label: &str) -> Result<Option<String>> {
    Ok(context
        .prompt()
        .line(label)?
        .map(|answer| answer.trim().to_string()))
}

/// 行き先を確かめ、トークンを受け取り、`/me` が 200 を返したら `hosts.<api_url>.token` へ保存する。
/// `default_host` が無ければ同時に設定する。失敗（疎通の不成立・401・通信の失敗）では何も保存しない。
///
/// `input` が無ければ端末で聞く。トークンは端末なら画面に出さずに聞き、端末でなければ標準入力を読む。
/// 問いと案内は標準エラーに出す。保存した（正規化・確認済みの）`api_url` とトークンを返す。
pub(crate) async fn login(
    context: &Context,
    input: Option<String>,
) -> Result<(String, String, PersonalTokenIdentityResponse)> {
    let prompt = context.prompt();
    let input = match input {
        Some(url) => url,
        None if prompt.interactive() => {
            ask(context, "Instance URL (e.g. https://task.example.com): ")?
                .filter(|answer| !answer.is_empty())
                .ok_or_else(|| CliError::validation("No instance URL given; nothing was saved"))?
        }
        None => {
            return Err(CliError::validation(
                "No API URL to log in to. Pass --api-url <url>; stdin is not a terminal.",
            ));
        }
    };
    // 認証なしの要求。トークンを聞くのは、行き先が確かめられた後
    let api_url = probe::probe_api_url(&input, PROBE_HINT).await?;
    eprintln!("API: {api_url}");

    match Url::parse(&api_url).ok().and_then(|url| web_base_of(&url)) {
        Some(web) => eprintln!(
            "Create a personal access token at {}/settings/tokens",
            web.as_str().trim_end_matches('/')
        ),
        None => eprintln!(
            "Create a personal access token in the web app (account settings, access tokens)"
        ),
    }
    let token = if prompt.interactive() {
        prompt.secret("Token: ")?
    } else {
        prompt.piped("token")?
    };
    let token = token
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CliError::validation(if prompt.interactive() {
                "No token given; nothing was saved".to_string()
            } else {
                format!(
                    "No token given; nothing was saved. Pipe it in: `task auth login --api-url {api_url} < token.txt`"
                )
            })
        })?;

    // 確かめた URL にだけトークンを送る。200 が返るまで保存しない
    let api = ApiClient::new(RuntimeConfig {
        api_url: api_url.clone(),
        token: Some(token.clone()),
        tenant: None,
    })?;
    let identity: PersonalTokenIdentityResponse =
        api.get(&["v1", "personal_tokens", "me"], &[]).await?;

    let store = context.store();
    let mut config = store.load()?;
    config.host_mut(&api_url).token = Some(token.clone());
    if config.default_host.is_none() {
        config.default_host = Some(api_url.clone());
    }
    store.save(&config)?;
    eprintln!(
        "Saved the token for {api_url} to {}",
        store.path().display()
    );
    Ok((api_url, token, identity))
}

/// 値と由来の組（`auth status` の出力）。
#[derive(Serialize)]
struct Sourced {
    value: String,
    source: String,
}

impl Sourced {
    fn new(value: impl Into<String>, source: impl ToString) -> Self {
        Self {
            value: value.into(),
            source: source.to_string(),
        }
    }

    fn line(&self, key: &str) -> String {
        format!("{key}: {} (from {})", self.value, self.source)
    }
}

#[derive(Serialize)]
struct TokenStatus {
    source: String,
    name: String,
    username: String,
    scopes: Vec<serde_json::Value>,
    tenant_ids: Vec<String>,
    allowed_project_ids: Option<Vec<String>>,
}

#[derive(Serialize)]
struct Status {
    api_url: Sourced,
    /// 明示が無く、束縛が 1 つのときはトークンの束縛先（由来は `token`）
    tenant: Option<Sourced>,
    project: Option<Sourced>,
    token: TokenStatus,
}

/// 解決される行き先とその由来、トークンの素性を表示する。
async fn status(context: &Context, output: OutputOptions) -> Result<()> {
    let (api_url, config) = context.api_url()?;
    let (api_url, api_url_source) = api_url.ok_or_else(config::no_api_url_error)?;
    let (token, token_source) = config::resolve_token(
        &api_url,
        &api_url_source,
        &|key| context.env_var(key),
        &config,
        &context.store().path(),
    )
    .into_result(&api_url)?;
    let tenant = context.tenant(&api_url, &config)?;
    let identity: PersonalTokenIdentityResponse = ApiClient::new(RuntimeConfig {
        api_url: api_url.clone(),
        token: Some(token),
        tenant: None,
    })?
    .get(&["v1", "personal_tokens", "me"], &[])
    .await?;
    let bound = identity.bound_tenant_ids();
    let tenant = match (tenant, bound.as_slice()) {
        (Some((tenant, source)), _) => Some(Sourced::new(tenant, source)),
        (None, [only]) => Some(Sourced::new(only.to_string(), "token")),
        (None, _) => None,
    };
    let project = context.repo_config()?.and_then(|repo| {
        repo.project
            .clone()
            .map(|project| Sourced::new(project, Source::RepoFile(repo.path.clone())))
    });
    let status = Status {
        api_url: Sourced::new(api_url, api_url_source),
        tenant,
        project,
        token: TokenStatus {
            source: token_source.to_string(),
            name: identity.name.clone(),
            username: identity.username.clone(),
            scopes: identity
                .scopes
                .iter()
                .filter_map(|scope| serde_json::to_value(scope).ok())
                .collect(),
            tenant_ids: bound.iter().map(ToString::to_string).collect(),
            allowed_project_ids: identity
                .allowed_project_ids
                .as_ref()
                .map(|ids| ids.iter().map(ToString::to_string).collect()),
        },
    };
    if output.json {
        print(&status, output);
        return Ok(());
    }
    println!("{}", status.api_url.line("api_url"));
    match &status.tenant {
        Some(tenant) => println!("{}", tenant.line("tenant")),
        None => println!(
            "tenant: (not set; this token can be used in {} tenants, choose one with --tenant)",
            status.token.tenant_ids.len()
        ),
    }
    match &status.project {
        Some(project) => println!("{}", project.line("project")),
        None => println!("project: (not set)"),
    }
    let scopes: Vec<&str> = status
        .token
        .scopes
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    println!(
        "token: {} ({}) from {}, scopes: {}",
        status.token.name,
        status.token.username,
        status.token.source,
        if scopes.is_empty() {
            "(none)".to_string()
        } else {
            scopes.join(", ")
        }
    );
    Ok(())
}
