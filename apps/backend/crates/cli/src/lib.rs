//! Task management CLI。
//!
//! API の型（`payload`）と検証の規則（`entity` / `common`）は backend と共有する。
//! CLI 側に写しを置くと、API の変更に追いつかないまま黙って食い違う（#647）。

pub mod api;
pub mod cli;
pub mod commands;
pub mod config;
pub mod error;
pub mod output;
pub mod probe;
pub mod prompt;
pub mod remote;
pub mod repo_config;
pub mod resolve;
pub mod text_input;
pub mod update;

use std::cell::{Cell, OnceCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use api::ApiClient;
use cli::{Cli, Command};
use config::{ConfigStore, ResolvedToken, RuntimeConfig, Source, TaskConfig};
use error::{CliError, Result};
use output::OutputOptions;
use repo_config::RepoConfig;

/// 環境変数の読み取り。テストは実プロセスの環境を見ない実装を差し込む。
type EnvLookup = Rc<dyn Fn(&str) -> Option<String>>;

/// 設定ファイルと環境変数の出どころ。
///
/// テストが実プロセスの環境変数に左右されないよう、読み取り先を値で持つ。
pub struct Context {
    store: ConfigStore,
    env: EnvLookup,
    /// 新しい版の確認と `self-update` の相手。`Context::new` では `None`（外へ出る経路が無い）。
    /// 実プロセスだけが `from_process` で入れる
    updater: Option<update::Updater>,
    /// `.koyori-task.yaml` を探す起点。`None` は探さない（`Context::new` の既定。
    /// テストがこのリポジトリ自身のファイルに左右されないため）
    repo_dir: Option<PathBuf>,
    /// 読んだ `.koyori-task.yaml`。1 プロセスで 1 回だけ読み、以降は同じ内容を使う
    repo: OnceCell<Option<RepoConfig>>,
    /// `--api-url` の値（そのまま）。1 回の `run` の間だけ持つ
    api_url_flag: Option<String>,
    /// `--tenant` の値（そのまま）。1 回の `run` の間だけ持つ
    tenant_flag: Option<String>,
    /// 既定値の由来を標準エラーに出したか（1 回の実行で 1 回だけ出す）
    announced: Cell<bool>,
    /// 端末への問い合わせ（`task init`）。`Context::new` では「端末でなく、何も読めない」
    prompt: Rc<dyn prompt::Prompt>,
}

impl Context {
    pub fn from_process() -> Result<Self> {
        let mut context = Self::new(ConfigStore::discover()?, |key| std::env::var(key).ok());
        // cwd が取れない（消されたディレクトリなど）ときは git の外と同じに扱う。
        // ここで失敗させると `config set` まで動かなくなる
        context.repo_dir = std::env::current_dir().ok();
        context.prompt = Rc::new(prompt::TerminalPrompt);
        context.updater = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .ok()
            .map(|exe| update::Updater {
                source: update::ReleaseSource::github(),
                installed: update::Installed {
                    version: env!("TASK_CLI_VERSION").to_string(),
                    target: env!("TASK_CLI_TARGET").to_string(),
                    exe,
                    from_release: env!("TASK_CLI_VERSION_SOURCE") == "env",
                },
            });
        Ok(context)
    }

    pub fn new(store: ConfigStore, env: impl Fn(&str) -> Option<String> + 'static) -> Self {
        Self {
            store,
            env: Rc::new(env),
            updater: None,
            repo_dir: None,
            repo: OnceCell::new(),
            api_url_flag: None,
            tenant_flag: None,
            announced: Cell::new(false),
            prompt: Rc::new(prompt::NoPrompt),
        }
    }

    /// 端末への問い合わせを差し込む（テスト用。実プロセスは `from_process` が端末を入れる）。
    pub fn with_prompt(mut self, prompt: Rc<dyn prompt::Prompt>) -> Self {
        self.prompt = prompt;
        self
    }

    pub(crate) fn prompt(&self) -> &dyn prompt::Prompt {
        self.prompt.as_ref()
    }

    /// `.koyori-task.yaml` を探す起点。`None` は探さない
    pub(crate) fn repo_dir(&self) -> Option<&Path> {
        self.repo_dir.as_deref()
    }

    /// `.koyori-task.yaml` を探す起点を差し込む（テスト用。実プロセスは `from_process` が cwd を入れる）。
    pub fn with_repo_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.repo_dir = Some(dir.into());
        self
    }

    /// `.koyori-task.yaml` を（まだなら）読む。失敗は覚えずに返す。
    pub(crate) fn repo_config(&self) -> Result<Option<&RepoConfig>> {
        if let Some(config) = self.repo.get() {
            return Ok(config.as_ref());
        }
        let config = match &self.repo_dir {
            None => None,
            Some(dir) => repo_config::load(dir)?,
        };
        if let Some(config) = &config {
            for key in &config.unknown_keys {
                eprintln!(
                    "warning: unknown key \"{key}\" in {} (ignored)",
                    config.path.display()
                );
            }
        }
        Ok(self.repo.get_or_init(|| config).as_ref())
    }

    /// 明示が無ければ `.koyori-task.yaml` の `project`。どちらも無ければ `None`。
    /// 既定値を使ったときだけ、由来を標準エラーに 1 行出す（`--json` の出力は変えない）
    pub(crate) fn project_or_default(&self, explicit: Option<String>) -> Result<Option<String>> {
        if explicit.is_some() {
            // ファイルはここでは読まない。接続（`runtime`）が必ず読む
            return Ok(explicit);
        }
        let Some(config) = self.repo_config()? else {
            return Ok(None);
        };
        let Some(project) = config.project.clone() else {
            return Ok(None);
        };
        eprintln!("{}", config.source_line("project", &project));
        Ok(Some(project))
    }

    /// `--project` を省ける口のプロジェクト。明示 > `.koyori-task.yaml` > エラー。
    pub(crate) fn project(&self, explicit: Option<String>) -> Result<String> {
        self.project_or_default(explicit)?.ok_or_else(|| {
            CliError::validation(format!(
                "--project is required: pass --project <key or UUID>, or put `project: <key or UUID>` in {} at the repository root",
                repo_config::FILE_NAME
            ))
        })
    }

    /// 新しい版の確認と `self-update` の相手を差し込む（テスト用。実プロセスは `from_process`）。
    pub fn with_updater(mut self, updater: update::Updater) -> Self {
        self.updater = Some(updater);
        self
    }

    pub fn store(&self) -> &ConfigStore {
        &self.store
    }

    /// `--tenant` の値。`review pull-requests` はこれだけを見る（env とリポジトリの既定は使わない）
    pub(crate) fn tenant_flag(&self) -> Option<&str> {
        self.tenant_flag.as_deref()
    }

    pub(crate) fn env_var(&self, key: &str) -> Option<String> {
        (self.env)(key)
    }

    /// 1 回の `run` 用の Context。フラグをここにだけ持たせ、使い回す Context に残さない。
    fn for_run(&self, api_url_flag: Option<String>, tenant_flag: Option<String>) -> Self {
        Self {
            store: self.store.clone(),
            env: Rc::clone(&self.env),
            updater: None,
            repo_dir: self.repo_dir.clone(),
            repo: self.repo.clone(),
            api_url_flag,
            tenant_flag,
            announced: Cell::new(false),
            prompt: Rc::clone(&self.prompt),
        }
    }

    /// 行き先の `api_url`（フラグ > `TASK_API_URL` > `.koyori-task.yaml` > `default_host`）と、読んだホームの設定。
    pub(crate) fn api_url(&self) -> Result<(Option<(String, Source)>, TaskConfig)> {
        // 要求を送る口は全部ここを通る。フラグや env の指定があっても、壊れたファイルや
        // 廃止したキーを見逃さないよう、先に読む
        let repo = self.repo_config()?;
        let config = self.store.load()?;
        let api_url = config::resolve_api_url(
            self.api_url_flag.as_deref(),
            &|key| (self.env)(key),
            repo,
            &config,
            &self.store.path(),
        )?;
        Ok((api_url, config))
    }

    /// 明示のテナント（フラグ > `TASK_TENANT` > `.koyori-task.yaml` > ホストの `default_tenant`）。
    pub(crate) fn tenant(
        &self,
        api_url: &str,
        config: &TaskConfig,
    ) -> Result<Option<(String, Source)>> {
        Ok(config::resolve_tenant(
            self.tenant_flag.as_deref(),
            &|key| (self.env)(key),
            self.repo_config()?,
            config.host(api_url),
            &self.store.path(),
        ))
    }

    /// 接続の設定とトークン解決の結果。`with_tenant` が偽ならテナントを見ない
    /// （テナントを含まないパスだけを叩く口）。
    fn runtime_parts(&self, with_tenant: bool) -> Result<(RuntimeConfig, ResolvedToken, Source)> {
        let (api_url, config) = self.api_url()?;
        let (api_url, api_url_source) = api_url.ok_or_else(config::no_api_url_error)?;
        let resolved = config::resolve_token(
            &api_url,
            &api_url_source,
            &|key| (self.env)(key),
            &config,
            &self.store.path(),
        );
        let token = match &resolved {
            ResolvedToken::Token { token, .. } => Some(token.clone()),
            _ => None,
        };
        let tenant = if with_tenant {
            self.tenant(&api_url, &config)?
        } else {
            None
        };
        // 既定値の由来は標準エラーへ（`--json` の出力を壊さない）。リポジトリの外の
        // `default_host` は普段の行き先なので出さない
        if !self.announced.replace(true) {
            let in_repo = self.repo_config()?.is_some();
            if matches!(api_url_source, Source::RepoFile(_))
                || (in_repo && matches!(api_url_source, Source::HomeConfig(_)))
            {
                eprintln!("api_url: {api_url} (from {api_url_source})");
            }
            if let Some((tenant, source @ Source::RepoFile(_))) = &tenant {
                eprintln!("tenant: {tenant} (from {source})");
            }
        }
        Ok((
            RuntimeConfig {
                api_url,
                token,
                tenant,
            },
            resolved,
            api_url_source,
        ))
    }

    /// 接続の設定。トークンが無ければエラー（認証必須の口）。
    fn runtime(&self, with_tenant: bool) -> Result<RuntimeConfig> {
        let (runtime, resolved, _) = self.runtime_parts(with_tenant)?;
        resolved.into_result(&runtime.api_url)?;
        Ok(runtime)
    }

    /// テナント付きのパスを叩く API クライアントを作る。テナントの明示が無ければ
    /// `personal_tokens/me` を 1 回叩いて埋める。設定の不足を、引数の検証より先に
    /// 報告しないよう呼ぶのは各コマンドが実際に送る直前にする。
    pub(crate) async fn connect(&self) -> Result<ApiClient> {
        ApiClient::new(self.runtime(true)?)?.resolve_tenant().await
    }

    /// 公開読み取り用の接続。トークンがあれば `connect` と同じ経路を使い、無ければ
    /// 行き先を明示（`--api-url` / `TASK_API_URL`）したときだけ匿名でつなぐ。
    /// 匿名ではテナントに display_id を要求する。
    pub(crate) async fn connect_read_project(&self) -> Result<ApiClient> {
        let (mut runtime, resolved, api_url_source) = self.runtime_parts(true)?;
        match resolved {
            ResolvedToken::Token { .. } => ApiClient::new(runtime)?.resolve_tenant().await,
            ResolvedToken::NotSendable(err) => Err(err),
            ResolvedToken::Missing => {
                if !matches!(api_url_source, Source::Flag(_) | Source::Env(_)) {
                    return Err(CliError::validation(format!(
                        "Not logged in to {}; run `task auth login --api-url {}`",
                        runtime.api_url, runtime.api_url
                    )));
                }
                let Some((tenant, tenant_source)) = runtime.tenant.take() else {
                    return Err(CliError::validation(
                        "Anonymous mode needs a tenant display_id: pass --tenant <display_id>, set TASK_TENANT, or put `tenant` in .koyori-task.yaml",
                    ));
                };
                if tenant.trim().is_empty() {
                    return Err(CliError::validation(
                        "Anonymous mode needs a tenant display_id",
                    ));
                }
                runtime.tenant = Some((tenant, tenant_source));
                ApiClient::new(runtime)?.resolve_tenant().await
            }
        }
    }

    /// この実行が匿名（行き先の明示があり、使えるトークンが無い）なら、その行き先を返す。
    pub(crate) fn anonymous_api_url(&self) -> Result<Option<String>> {
        let (api_url, config) = self.api_url()?;
        let Some((api_url, api_url_source)) = api_url else {
            return Ok(None);
        };
        if !matches!(api_url_source, Source::Flag(_) | Source::Env(_)) {
            return Ok(None);
        }
        Ok(matches!(
            config::resolve_token(
                &api_url,
                &api_url_source,
                &|key| (self.env)(key),
                &config,
                &self.store.path(),
            ),
            ResolvedToken::Missing
        )
        .then_some(api_url))
    }

    /// テナントを含まないパスだけを叩く口（`auth whoami` と通知）。テナントを引かない。
    pub(crate) fn connect_token_only(&self) -> Result<ApiClient> {
        ApiClient::new(self.runtime(false)?)
    }
}

/// プロセスの終了コードを返す。0 以外はゲート不成立か失敗。
pub async fn run(cli: Cli, context: &Context) -> Result<i32> {
    let json = cli.json_request()?;
    let output = OutputOptions::new(json.enabled);
    let fields = json.fields;
    // 項目を選べるのは `tasks list` だけ。ほかで黙って無視すると、絞れたつもりで全部を読んでしまう
    let is_task_list = matches!(
        &cli.command,
        Command::Tasks { command } if matches!(**command, cli::TasksCommand::List { .. })
    );
    if fields.is_some() && !is_task_list {
        return Err(CliError::validation(
            "--json <fields> is supported only by `tasks list`; use --json without fields here",
        ));
    }

    // 廃止したプロファイルを選んだつもりの実行を、別の接続先へ送る前に止める
    if (context.env)("TASK_PROFILE").is_some_and(|value| !value.is_empty()) {
        return Err(CliError::validation(
            "TASK_PROFILE is no longer supported: unset it. Put api_url (and tenant) in .koyori-task.yaml, or pass --api-url / --tenant",
        ));
    }
    let base = context;
    // フラグはこの実行の Context にだけ持たせる（使い回す Context に前の実行の値を残さない）
    let context = &base.for_run(cli.api_url.clone(), cli.tenant.clone());

    // 匿名（トークン無し）で読めるのは公開 API の読み取りだけ。書き込みや一覧の解決を
    // 要する口は、入力を読んだり API を叩いたりする前に 2 で止める。
    // 接続を要らないコマンドは、リポジトリの設定ファイルも読まずにそのまま通す
    let local_command = matches!(
        cli.command,
        Command::Auth { .. } | Command::Config { .. } | Command::Init(..) | Command::SelfUpdate
    );
    if !local_command
        && !anonymous_allowed(&cli.command)
        && let Some(api_url) = context.anonymous_api_url()?
    {
        return Err(CliError::validation(format!(
            "Not logged in to {api_url}; run `task auth login --api-url {api_url}`"
        )));
    }

    // 設定を要らないコマンド（`config` と `auth login` / `logout`）を、設定不足で落とさない。
    // 落とすと、トークンを保存する前に何もできなくなる
    match cli.command {
        Command::Init(args) => commands::init::run(context, args, output).await,
        Command::Config { command } => commands::config::run(command, context, output).await,
        Command::Auth { command } => commands::auth::run(command, context, output).await,
        Command::Projects { command } => commands::projects::run(context, command, output).await,
        Command::Tasks { command } => commands::tasks::run(context, *command, output, fields).await,
        Command::My { command } => commands::my::run(context, command, output).await,
        Command::Sprints { command } => commands::sprints::run(context, command, output).await,
        Command::Review { command } => commands::reviews::run(context, command, output).await,
        Command::Notifications { command } => {
            commands::notifications::run(context, command, output).await
        }
        Command::Tenants { command } => commands::tenants::run(context, command, output).await,
        Command::SelfUpdate => match &base.updater {
            Some(updater) => update::self_update(updater, output).await,
            None => Err(error::CliError::new(
                "self-update is not available in this build",
            )),
        },
    }
}

/// 匿名モードで許すコマンドか（公開 API で読める範囲）。
fn anonymous_allowed(command: &Command) -> bool {
    match command {
        Command::Tasks { command } => match command.as_ref() {
            cli::TasksCommand::List { .. }
            | cli::TasksCommand::Search { .. }
            | cli::TasksCommand::Show { .. }
            | cli::TasksCommand::Comments { .. } => true,
            cli::TasksCommand::Pr { command } => matches!(command, cli::TaskPrCommand::List { .. }),
            cli::TasksCommand::Relations { command } => {
                matches!(command, cli::TaskRelationsCommand::List { .. })
            }
            _ => false,
        },
        Command::Projects { command } => matches!(
            command,
            cli::ProjectsCommand::Show { .. }
                | cli::ProjectsCommand::Statuses { .. }
                | cli::ProjectsCommand::Labels { .. }
        ),
        Command::Sprints { command } => matches!(
            command,
            cli::SprintsCommand::List { .. }
                | cli::SprintsCommand::Show { .. }
                | cli::SprintsCommand::Burndown { .. }
        ),
        Command::Review { command } => match command {
            cli::ReviewCommand::List { .. }
            | cli::ReviewCommand::Rounds { .. }
            | cli::ReviewCommand::Summary { .. } => true,
            // 横断の PR 一覧は匿名では明示 --project のときだけ
            cli::ReviewCommand::PullRequests { project, .. } => project.is_some(),
            _ => false,
        },
        _ => false,
    }
}

/// 新しい版があるときの 1 行（標準エラーに出す）。コマンドの結果にかかわらず、最後に呼ぶ。
/// 失敗は全部 `None` で、本体の結果を変えない。
pub async fn update_notice(context: &Context) -> Option<String> {
    let updater = context.updater.as_ref()?;
    update::notice(
        updater,
        &context.store.update_state_path(),
        chrono::Utc::now(),
        &|key| (context.env)(key),
    )
    .await
}
