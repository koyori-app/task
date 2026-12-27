//! `task init`。未ログインならログインを挟み、リポジトリの `.koyori-task.yaml` を作る。
//!
//! - ホームの設定: 未ログイン（`TASK_TOKEN` も保存済みのトークンも無い）のときだけ、`auth login` と
//!   同じ手順で確かめてから `hosts.<api_url>.token` を保存する。既定のテナントは書かない。
//! - `.koyori-task.yaml`: 探索経路に 1 つも無いときだけ、`api_url`・`tenant`（UUID）・`project` を
//!   git の根に新しく作る。プロジェクトは API で取れたものだけを書く。
//!
//! 問いと案内は標準エラー、結果は標準出力に出す（`--json` の出力を 1 つの JSON に保つ）。

use std::path::Path;

use payload::personal_tokens::PersonalTokenIdentityResponse;
use payload::projects::ProjectResponse;
use serde_json::json;

use crate::Context;
use crate::api::ApiClient;
use crate::cli::InitArgs;
use crate::commands::auth;
use crate::config::{self, RuntimeConfig, Source};
use crate::error::{CliError, Result};
use crate::output::{OutputOptions, print};
use crate::prompt::Prompt;
use crate::remote;
use crate::repo_config::{self, FILE_NAME, RepoFileBody};
use crate::resolve::{
    RESTRICTED_TOKEN_HINT, is_uuid, list_projects, resolve_project, restricted_token_error,
};

pub async fn run(context: &Context, args: InitArgs, output: OutputOptions) -> Result<i32> {
    // 1. 既存のファイル。あれば（読めなくても、解析できなくても）作らず、接続もしない。
    //    根に作っても、以後に使われるのは最も近いファイルなので意味が無い
    if let Some(dir) = context.repo_dir()
        && let Some(path) = repo_config::locate(dir)?
    {
        show_existing(&path, output);
        return Ok(0);
    }

    // 2. 接続。行き先（--api-url > TASK_API_URL > default_host）にトークンが無ければログインする
    let (api_url, config) = context.api_url()?;
    let token = match &api_url {
        Some((url, source)) => match config::resolve_token(
            url,
            source,
            &|key| context.env_var(key),
            &config,
            &context.store().path(),
        ) {
            config::ResolvedToken::Token { token, source } => Some((token, source)),
            config::ResolvedToken::Missing => None,
            // TASK_TOKEN を default_host へ送らない案内は、ログインに流さずにそのまま返す
            config::ResolvedToken::NotSendable(err) => match context.env_var("TASK_TOKEN") {
                Some(value) if !value.trim().is_empty() => return Err(err),
                _ => None,
            },
        },
        None => None,
    };
    let (api_url, token, identity) = match (api_url, token) {
        (Some((api_url, _)), Some((token, _))) => {
            let identity: PersonalTokenIdentityResponse = ApiClient::new(RuntimeConfig {
                api_url: api_url.clone(),
                token: Some(token.clone()),
                tenant: None,
            })?
            .get(&["v1", "personal_tokens", "me"], &[])
            .await?;
            (api_url, token, identity)
        }
        (api_url, _) => auth::login(context, api_url.map(|(url, _)| url)).await?,
    };
    eprintln!(
        "Token: {} ({}), scopes: {}",
        identity.name,
        identity.username,
        scopes_line(&identity)
    );

    // 3. git の根。外ならログインだけで終える
    let root = match context.repo_dir() {
        Some(dir) => repo_config::git_root(dir)?,
        None => None,
    };
    let Some(root) = root else {
        if output.json {
            print(&json!({ "path": null, "created": false }), output);
        } else {
            println!("Not inside a git repository; skipped {FILE_NAME}.");
        }
        return Ok(0);
    };

    // 4. テナント
    let api = connect_with_tenant(context, &api_url, token, &identity).await?;

    // 5. プロジェクト。決まらなければ、ここで止まって何も書かない
    let restricted = identity.allowed_project_ids.is_some();
    let project = choose_project(context, &api, &args, &identity, &root).await?;

    // 6. 書く。制限付きのトークンはキーを引けないので UUID を書く。テナントは slug の変更や
    //    `read:tenant` の無いトークンでも壊れないよう UUID で書き、slug は引ければコメントに添える
    let body = RepoFileBody {
        api_url,
        tenant: api.tenant_id().to_string(),
        project: if restricted {
            project.id.to_string()
        } else {
            project.key.clone()
        },
        tenant_slug: api.tenant_slug().await?,
    };
    let path = repo_config::write_new(&root, &body)?;
    if output.json {
        print(
            &json!({
                "path": path.display().to_string(),
                "api_url": body.api_url,
                "tenant": body.tenant,
                "project": body.project,
                "created": true,
            }),
            output,
        );
    } else {
        println!("Created {}", path.display());
        print!("{}", body.to_yaml()?);
    }
    Ok(0)
}

fn show_existing(path: &Path, output: OutputOptions) {
    if output.json {
        print(
            &json!({ "path": path.display().to_string(), "created": false }),
            output,
        );
        return;
    }
    println!("{} already exists; left it unchanged.", path.display());
    match std::fs::read_to_string(path) {
        Ok(contents) => print!("{contents}"),
        Err(err) => println!("(cannot read it: {err})"),
    }
}

fn scopes_line(identity: &PersonalTokenIdentityResponse) -> String {
    let scopes: Vec<String> = identity
        .scopes
        .iter()
        .filter_map(|scope| serde_json::to_value(scope).ok())
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();
    if scopes.is_empty() {
        "(none)".to_string()
    } else {
        scopes.join(", ")
    }
}

fn ask(prompt: &dyn Prompt, label: &str) -> Result<Option<String>> {
    Ok(prompt.line(label)?.map(|answer| answer.trim().to_string()))
}

/// 書くテナントを決めて接続する。
///
/// 明示（--tenant > TASK_TENANT > ホストの default_tenant）があればそれ。無ければ束縛が 1 つなら
/// それ。束縛が複数なら、端末のときだけ選ばせる（ホームには保存しない。`.koyori-task.yaml` に書く）。
/// それ以外は明示を求めて止まる（終了コード 2）。
async fn connect_with_tenant(
    context: &Context,
    api_url: &str,
    token: String,
    identity: &PersonalTokenIdentityResponse,
) -> Result<ApiClient> {
    let prompt = context.prompt();
    let config = context.store().load()?;
    let mut runtime = RuntimeConfig {
        api_url: api_url.to_string(),
        token: Some(token),
        tenant: context.tenant(api_url, &config)?,
    };
    let bound = identity.bound_tenant_ids();
    if runtime.tenant.is_some() || bound.len() <= 1 || !prompt.interactive() {
        return ApiClient::new(runtime)?.resolve_tenant().await;
    }

    // 名前は補足。`read:tenant` が無ければ（403）ID だけで選ばせる
    let names = match ApiClient::new(runtime.clone())?.list_tenants().await {
        Ok(tenants) => tenants,
        Err(err) if err.exit_code == 4 => Vec::new(),
        Err(err) => return Err(err),
    };
    eprintln!("This token can be used in {} tenants:", bound.len());
    for (index, id) in bound.iter().enumerate() {
        match names.iter().find(|tenant| tenant.id == *id) {
            Some(tenant) => eprintln!(
                "  {}  {}  {}  ({id})",
                index + 1,
                tenant.display_id,
                tenant.name
            ),
            None => eprintln!("  {}  {id}", index + 1),
        }
    }
    let answer = ask(prompt, &format!("Tenant [1-{}]: ", bound.len()))?;
    let picked = answer
        .and_then(|answer| answer.parse::<usize>().ok())
        .filter(|number| (1..=bound.len()).contains(number))
        .ok_or_else(|| {
            CliError::validation(format!(
                "No tenant chosen: expected a number from 1 to {}; nothing was written",
                bound.len()
            ))
        })?;
    runtime.tenant = Some((bound[picked - 1].to_string(), Source::Flag("--tenant")));
    ApiClient::new(runtime)?.resolve_tenant().await
}

fn linked_label(project: &ProjectResponse) -> Option<String> {
    project.repository.as_ref().map(|repository| {
        repository
            .html_url
            .strip_prefix("https://")
            .unwrap_or(&repository.html_url)
            .to_string()
    })
}

/// 書くプロジェクトを 1 つに決める。どの経路でも、API で取れたものだけを返す。
async fn choose_project(
    context: &Context,
    api: &ApiClient,
    args: &InitArgs,
    identity: &PersonalTokenIdentityResponse,
    root: &Path,
) -> Result<ProjectResponse> {
    let prompt = context.prompt();
    let allowed = identity.allowed_project_ids.as_deref();

    if let Some(project) = &args.project {
        // 制限付きのトークンは一覧を読めないので、キーは引けない（一覧を叩く前に止める）
        if allowed.is_some() && !is_uuid(project) {
            return Err(restricted_token_error());
        }
        return resolve_project(api, project).await;
    }

    if let Some(allowed) = allowed {
        eprintln!("{RESTRICTED_TOKEN_HINT}");
        eprintln!("Projects this token can use:");
        for id in allowed {
            eprintln!("  {id}");
        }
        if !prompt.interactive() {
            return Err(CliError::validation(
                "Pass --project <UUID>: this token is limited to specific projects, and stdin is not a terminal",
            ));
        }
        let id = ask(prompt, "Project UUID: ")?
            .filter(|answer| is_uuid(answer))
            .ok_or_else(|| {
                CliError::validation(
                    "No project chosen: expected a project UUID; nothing was written",
                )
            })?;
        return resolve_project(api, &id).await;
    }

    let mut projects = list_projects(api).await.map_err(|mut err| {
        if err.exit_code == 4 {
            err.message
                .push_str(" Choosing a project needs the read:project scope.");
        }
        err
    })?;
    if projects.is_empty() {
        return Err(CliError::validation(
            "No projects are visible to this token; nothing was written",
        ));
    }
    projects.sort_by(|a, b| a.key.cmp(&b.key));

    // origin が読めなければ（解釈できない形・origin 無し・git 無し）一致なしとして扱う
    let origin = remote::origin_url(root).and_then(|url| remote::parse_git_remote(&url));
    let matched: Vec<usize> = projects
        .iter()
        .enumerate()
        .filter(|(_, project)| match (&origin, &project.repository) {
            (Some(origin), Some(repository)) => remote::matches(origin, repository),
            _ => false,
        })
        .map(|(index, _)| index)
        .collect();

    if let [only] = matched[..] {
        let project = &projects[only];
        if !args.yes {
            let linked = linked_label(project).unwrap_or_default();
            if !prompt.interactive() {
                return Err(CliError::validation(format!(
                    "Project {} is linked to {linked}. Pass --yes to use it, or --project <key or UUID>; stdin is not a terminal.",
                    project.key
                )));
            }
            let answer = ask(
                prompt,
                &format!(
                    "Use project {} ({}) — linked to {linked}? [Y/n] ",
                    project.key, project.name
                ),
            )?
            .map(|answer| answer.to_ascii_lowercase());
            if !matches!(answer.as_deref(), Some("" | "y" | "yes")) {
                return Err(CliError::validation(
                    "No project chosen; nothing was written. Pass --project <key or UUID> to choose another.",
                ));
            }
        }
        return Ok(projects.swap_remove(only));
    }

    let found = format!("{} projects are linked to the origin remote", matched.len());
    if args.yes {
        return Err(CliError::validation(format!(
            "--yes needs exactly one project linked to the origin remote, but {found}. Pass --project <key or UUID>."
        )));
    }
    if !prompt.interactive() {
        return Err(CliError::validation(format!(
            "Pass --project <key or UUID>: {found}, and stdin is not a terminal"
        )));
    }

    let width = projects.len().to_string().len();
    for (index, project) in projects.iter().enumerate() {
        let mark = if matched.contains(&index) { "*" } else { " " };
        let linked = linked_label(project)
            .map(|label| format!("  [{label}]"))
            .unwrap_or_default();
        eprintln!(
            "{mark} {:>width$}  {}  {}{linked}",
            index + 1,
            project.key,
            project.name
        );
    }
    let answer = ask(prompt, "Project (number or key): ")?.unwrap_or_default();
    let picked = match answer.parse::<usize>() {
        Ok(number) => (1..=projects.len()).contains(&number).then(|| number - 1),
        Err(_) => projects
            .iter()
            .position(|project| project.key.eq_ignore_ascii_case(&answer)),
    };
    let picked = picked.ok_or_else(|| {
        CliError::validation(format!(
            "No project chosen: expected a number from 1 to {} or a project key; nothing was written",
            projects.len()
        ))
    })?;
    Ok(projects.swap_remove(picked))
}
