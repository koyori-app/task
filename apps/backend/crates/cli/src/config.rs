//! `~/.config/task/config.yaml` の読み書きと、接続先・資格情報の解決。
//!
//! ホームには資格情報（`hosts.<api_url>.token`）と既定値（`default_host`・`default_tenant`）だけを置く。
//! 行き先（`api_url`・`tenant`・`project`）はリポジトリの `.koyori-task.yaml` に書く。
//! トークンは、保存したときの `api_url` にしか送らない。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CliError, Result};
use crate::probe::{display_url, normalize_api_url};
use crate::repo_config::RepoConfig;

/// `config get` / `set` / `unset` が触れるキー。トークンは `auth login` / `auth logout` だけが扱う。
pub const CONFIG_KEYS: [&str; 2] = ["default_host", "default_tenant"];

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskConfig {
    /// リポジトリの外（`.koyori-task.yaml` に `api_url` が無いとき）で使う接続先
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_host: Option<String>,
    /// 正規化した `api_url` ごとの資格情報
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "hosts_or_empty"
    )]
    pub hosts: BTreeMap<String, HostEntry>,
}

/// 1 つの `api_url` の資格情報と既定値。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// リポジトリの外で、複数のテナントに束縛されたトークンを使うときの既定
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_tenant: Option<String>,
}

/// `hosts:` だけの行（null）や URL だけの行（null）を空として読む。
fn hosts_or_empty<'de, D>(
    deserializer: D,
) -> std::result::Result<BTreeMap<String, HostEntry>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<BTreeMap<String, Option<HostEntry>>>::deserialize(deserializer)?;
    Ok(raw
        .unwrap_or_default()
        .into_iter()
        .map(|(url, entry)| (url, entry.unwrap_or_default()))
        .collect())
}

impl TaskConfig {
    /// 正規化した `api_url` に一致する登録のキー。手で書いたキーも正規化して比べる
    fn host_key(&self, api_url: &str) -> Option<&String> {
        self.hosts
            .keys()
            .find(|key| normalize_api_url(key).is_ok_and(|key| key == api_url))
    }

    /// 正規化した `api_url` の登録。
    pub fn host(&self, api_url: &str) -> Option<&HostEntry> {
        self.host_key(api_url).map(|key| &self.hosts[key])
    }

    /// 正規化した `api_url` の登録。無ければ作る。
    pub fn host_mut(&mut self, api_url: &str) -> &mut HostEntry {
        let key = self
            .host_key(api_url)
            .cloned()
            .unwrap_or_else(|| api_url.to_string());
        self.hosts.entry(key).or_default()
    }

    /// 中身の無くなった登録を消す。
    pub fn drop_empty_hosts(&mut self) {
        self.hosts
            .retain(|_, entry| entry.token.is_some() || entry.default_tenant.is_some());
    }
}

/// 旧形式（トップレベルの `api_url` / `token` / `tenant_id` と `profiles`）を見分けるための読み取り。
#[derive(Deserialize)]
struct Stored {
    #[serde(flatten)]
    config: TaskConfig,
    #[serde(default)]
    api_url: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    token: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    tenant_id: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    profiles: Option<serde_yaml_ng::Value>,
}

impl Stored {
    /// 旧形式なら、移行の案内のエラー。自動では移さない（どのトークンをどの URL に残すかを決めない）
    fn legacy_error(&self, path: &Path) -> Option<CliError> {
        if self.api_url.is_none()
            && self.token.is_none()
            && self.tenant_id.is_none()
            && self.profiles.is_none()
        {
            return None;
        }
        let url_of = |value: Option<&serde_yaml_ng::Value>| {
            value
                .and_then(serde_yaml_ng::Value::as_str)
                .map(display_url)
        };
        let mut urls: Vec<String> = url_of(self.api_url.as_ref()).into_iter().collect();
        if let Some(serde_yaml_ng::Value::Mapping(profiles)) = &self.profiles {
            urls.extend(
                profiles
                    .values()
                    .filter_map(|profile| url_of(profile.get("api_url"))),
            );
        }
        urls.dedup();
        let path = path.display();
        let mut message = format!(
            "{path} uses the old format (api_url / token / tenant_id / profiles), which this version no longer reads; it was left unchanged.\n\
             Move it aside (`mv {path} {path}.old`) and log in again:"
        );
        if urls.is_empty() {
            message.push_str("\n  task auth login --api-url <url>");
        }
        for url in urls {
            message.push_str(&format!("\n  task auth login --api-url {url}"));
        }
        Some(CliError::validation(message))
    }
}

/// 設定ファイルの置き場所。テストが一時ディレクトリを指せるよう値で持つ。
#[derive(Debug, Clone)]
pub struct ConfigStore {
    dir: PathBuf,
}

impl ConfigStore {
    pub fn from_home(home: &Path) -> Self {
        Self {
            dir: home.join(".config").join("task"),
        }
    }

    pub fn discover() -> Result<Self> {
        Self::discover_with(|key| std::env::var(key).ok(), std::env::home_dir)
    }

    /// ホームディレクトリを決める。`from_process` が振り分けより先に呼ぶので、
    /// ここで失敗すると `config set` すら実行できない。
    fn discover_with(
        env: impl Fn(&str) -> Option<String>,
        from_os: impl FnOnce() -> Option<PathBuf>,
    ) -> Result<Self> {
        home_from_env(env)
            .or_else(from_os)
            .map(|home| Self::from_home(&home))
            .ok_or_else(|| {
                CliError::validation(
                    "Cannot locate the home directory (set HOME, or USERPROFILE on Windows)",
                )
            })
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("config.yaml")
    }

    /// 新しい版を最後に確かめた時刻の置き場所。
    pub fn update_state_path(&self) -> PathBuf {
        self.dir.join("update-check.json")
    }

    pub fn load(&self) -> Result<TaskConfig> {
        let path = self.path();
        if !path.exists() {
            return Ok(TaskConfig::default());
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|err| CliError::new(format!("Cannot read {}: {err}", path.display())))?;
        // 空ファイルは YAML の null になる。設定が無い状態として扱う。
        let Some(stored) = serde_yaml_ng::from_str::<Option<Stored>>(&raw).map_err(|err| {
            CliError::validation(format!("Cannot parse {}: {err}", path.display()))
        })?
        else {
            return Ok(TaskConfig::default());
        };
        match stored.legacy_error(&path) {
            Some(err) => Err(err),
            None => Ok(stored.config),
        }
    }

    pub fn save(&self, config: &TaskConfig) -> Result<()> {
        create_private_dir(&self.dir)
            .map_err(|err| CliError::new(format!("Cannot create {}: {err}", self.dir.display())))?;
        let path = self.path();
        let body = serde_yaml_ng::to_string(config)
            .map_err(|err| CliError::new(format!("Cannot serialize config: {err}")))?;
        write_private(&path, &body)
    }
}

/// ホームディレクトリを環境変数から引く。
///
/// Windows の PowerShell や cmd では `HOME` が無く `USERPROFILE` だけがあることが多い。
/// `HOME` しか見ないと、設定を作る `config set` も含めて全コマンドが起動できなくなる。
fn home_from_env(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    home_from_env_ordered(env, cfg!(windows))
}

/// 上と同じだが、優先順位を引数で選ぶ。実際の OS と切り離してどちらも試せるようにする。
///
/// 順番は移植元の Node（libuv の `uv_os_homedir`）に合わせる。Windows は
/// `USERPROFILE` が先で、POSIX は `HOME` が先。逆にすると、Git Bash や MSYS のように
/// 両方が別の値で設定されている Windows で、旧 CLI が保存したトークンを見失う。
/// 空文字はホームとして使えないので無いものとして扱う。
fn home_from_env_ordered(env: impl Fn(&str) -> Option<String>, windows: bool) -> Option<PathBuf> {
    let lookup = |key: &str| env(key).filter(|value| !value.is_empty());

    if !windows {
        // POSIX の Node は HOME だけを見て、無ければ passwd へ落ちる（呼び出し側の
        // `from_os` がその役)。Windows 用の変数はここでは見ない
        return lookup("HOME").map(PathBuf::from);
    }
    if let Some(profile) = lookup("USERPROFILE") {
        return Some(PathBuf::from(profile));
    }
    if let (Some(drive), Some(path)) = (lookup("HOMEDRIVE"), lookup("HOMEPATH")) {
        return Some(PathBuf::from(format!("{drive}{path}")));
    }
    // USERPROFILE が無い Windows は稀だが、MSYS 系が置いた HOME があれば拾う
    lookup("HOME").map(PathBuf::from)
}

/// 設定ディレクトリを（無ければ）所有者だけが入れる権限（0700）で作る。
/// 既にあるディレクトリの権限は変えない。
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// 同じディレクトリの一時ファイルに書いて rename で置き換える。
///
/// その場で切り詰めると、書き込みの途中で止まったときに既存の設定（全ホストのトークン）が
/// 空か壊れた YAML になる。`tempfile::NamedTempFile` は Unix では作成時点から 0600 なので、
/// 緩い権限の既存ファイルに新しいトークンを書く間も他者に読まれず、置き換えた後も 0600 のまま。
///
/// `path` がシンボリックリンクなら、リンク自体は残し、リンク先の実体を置き換える
/// （リンクを通常ファイルにすると、リンク先に古いトークンが残る）。壊れたリンクは
/// リンク先のパスへ新しく作る（親ディレクトリが無ければエラーで、リンクは触らない）。
fn write_private(path: &Path, body: &str) -> Result<()> {
    write_private_with(path, |file| {
        use std::io::Write;
        file.write_all(body.as_bytes())
    })
}

/// `write_private` の書き込み部分。途中で失敗させて元のファイルが残ることを試せるように分ける。
fn write_private_with(
    path: &Path,
    write_fn: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<()> {
    let write_error = |err: &dyn std::fmt::Display| {
        CliError::new(format!("Cannot write {}: {err}", path.display()))
    };
    let target = resolve_symlink(path).map_err(|err| write_error(&err))?;
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|err| write_error(&err))?;
    write_fn(tmp.as_file_mut()).map_err(|err| write_error(&err))?;
    tmp.as_file().sync_all().map_err(|err| write_error(&err))?;
    tmp.persist(&target)
        .map_err(|err| write_error(&err.error))?;
    Ok(())
}

/// シンボリックリンクなら、連鎖の終わりの書き込み先を返す。
///
/// 存在すれば `fs::canonicalize` で実体へ解決する。壊れた連鎖は `read_link` を上限付きで
/// たどり、最後のリンク先（まだ無いパス）を返す。循環で無限にたどらないよう上限を設ける。
fn resolve_symlink(path: &Path) -> std::io::Result<PathBuf> {
    const MAX_SYMLINK_HOPS: usize = 40;
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        let is_symlink =
            std::fs::symlink_metadata(&current).is_ok_and(|meta| meta.file_type().is_symlink());
        if !is_symlink {
            return Ok(current);
        }
        match std::fs::canonicalize(&current) {
            Ok(real) => return Ok(real),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let link = std::fs::read_link(&current)?;
                current = if link.is_absolute() {
                    link
                } else {
                    current
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link)
                };
            }
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "too many levels of symbolic links",
    ))
}

/// 値をどこから取ったか。由来の表示（標準エラー・`auth status`）と 403 の案内に使う。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// コマンドラインのフラグ（名前を持つ）
    Flag(&'static str),
    /// 環境変数（名前を持つ）
    Env(&'static str),
    /// `.koyori-task.yaml`
    RepoFile(PathBuf),
    /// `~/.config/task/config.yaml`
    HomeConfig(PathBuf),
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Flag(name) | Self::Env(name) => f.write_str(name),
            Self::RepoFile(path) | Self::HomeConfig(path) => write!(f, "{}", path.display()),
        }
    }
}

impl Source {
    /// 明示したテナントで 403 を受けたときの案内。403 だけでは束縛の食い違いと断定できないので、
    /// 条件付きの文にする。上位の指定は下位に勝つので、外すべきものを由来ごとに出し分ける
    pub fn forbidden_hint(&self) -> String {
        let fix = match self {
            Self::Flag(name) => format!("pass another {name}"),
            Self::Env(name) => format!("unset {name}"),
            Self::RepoFile(path) => format!(
                "fix `tenant` in {} or pass --tenant <name or UUID>",
                path.display()
            ),
            Self::HomeConfig(_) => "run `task config unset default_tenant`".to_string(),
        };
        format!(
            "The tenant was chosen by {self}; if the token cannot be used in that tenant, {fix}"
        )
    }
}

/// API を呼ぶのに必要な設定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub api_url: String,
    /// 資格情報。`None` は匿名（トークン無しで公開 API だけを読む）
    pub token: Option<String>,
    /// 明示されたテナント（名前か UUID）と由来。無ければトークンの束縛先を `/me` から引く
    pub tenant: Option<(String, Source)>,
}

/// トークン解決の結果。「資格情報がない」と「指定したが送信できない」を分ける。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedToken {
    Token { token: String, source: Source },
    Missing,
    NotSendable(CliError),
}

impl ResolvedToken {
    pub fn into_result(self, api_url: &str) -> Result<(String, Source)> {
        match self {
            Self::Token { token, source } => Ok((token, source)),
            Self::Missing => Err(CliError::validation(format!(
                "Not logged in to {api_url}; run `task auth login --api-url {api_url}`"
            ))),
            Self::NotSendable(err) => Err(err),
        }
    }
}

/// 空文字は未設定として扱う（`TASK_TOKEN=` で外したつもりの値を拾わない）。
fn var(env: &dyn Fn(&str) -> Option<String>, key: &str) -> Option<String> {
    env(key).filter(|value| !value.trim().is_empty())
}

/// 行き先の `api_url` を決める。フラグ > `TASK_API_URL` > `.koyori-task.yaml` > `default_host`。
///
/// 正規化して返す。どれも無ければ `None`。`api_url` の無い旧い `.koyori-task.yaml` の中では、
/// 登録が 2 件以上あると `default_host` がそのリポジトリの行き先とは限らないので、明示を求めて止める。
pub fn resolve_api_url(
    flag: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    repo: Option<&RepoConfig>,
    config: &TaskConfig,
    config_path: &Path,
) -> Result<Option<(String, Source)>> {
    if let Some(url) = flag {
        return Ok(Some((normalize_api_url(url)?, Source::Flag("--api-url"))));
    }
    if let Some(url) = var(env, "TASK_API_URL") {
        return Ok(Some((
            normalize_api_url(&url)?,
            Source::Env("TASK_API_URL"),
        )));
    }
    if let Some(repo) = repo {
        if let Some(url) = &repo.api_url {
            return Ok(Some((url.clone(), Source::RepoFile(repo.path.clone()))));
        }
        if config.hosts.len() >= 2 {
            return Err(CliError::validation(format!(
                "{} has no api_url, and {} has {} hosts. Add `api_url: <API URL>` to it, or pass --api-url <url>.",
                repo.path.display(),
                config_path.display(),
                config.hosts.len()
            )));
        }
    }
    config
        .default_host
        .as_deref()
        .map(|url| {
            normalize_api_url(url)
                .map(|url| (url, Source::HomeConfig(config_path.to_path_buf())))
                .map_err(|err| {
                    CliError::validation(format!(
                        "default_host in {}: {}",
                        config_path.display(),
                        err.message
                    ))
                })
        })
        .transpose()
}

/// `api_url` が決まらなかったときのエラー。
pub fn no_api_url_error() -> CliError {
    CliError::validation(
        "No API URL is set. Run `task auth login --api-url <url>`, or pass --api-url, set TASK_API_URL, or put `api_url` in .koyori-task.yaml.",
    )
}

/// トークンを決める。`TASK_TOKEN` > `hosts[<api_url>].token`。
///
/// `TASK_TOKEN` は、行き先を `--api-url` か `TASK_API_URL` で明示したときだけ使う
/// （`.koyori-task.yaml` の `api_url` を書き換えられても、env のトークンが漏れない）。
/// 保存したトークンは、保存したときの `api_url` にしか送らない。無ければ要求を送らずに止める
/// （リポジトリが別のホストを指していても、手元のトークンが漏れない）。
pub fn resolve_token(
    api_url: &str,
    api_url_source: &Source,
    env: &dyn Fn(&str) -> Option<String>,
    config: &TaskConfig,
    config_path: &Path,
) -> ResolvedToken {
    let env_token = var(env, "TASK_TOKEN");
    if let Some(token) = &env_token
        && matches!(api_url_source, Source::Flag(_) | Source::Env(_))
    {
        return ResolvedToken::Token {
            token: token.trim().to_string(),
            source: Source::Env("TASK_TOKEN"),
        };
    }
    if let Some(token) = config.host(api_url).and_then(|entry| entry.token.clone()) {
        return ResolvedToken::Token {
            token,
            source: Source::HomeConfig(config_path.to_path_buf()),
        };
    }
    if env_token.is_some() {
        return ResolvedToken::NotSendable(CliError::validation(format!(
            "TASK_TOKEN is not sent to {api_url}, which was chosen by {api_url_source}; to use TASK_TOKEN, set the destination explicitly with TASK_API_URL or --api-url"
        )));
    }
    ResolvedToken::Missing
}

/// 明示のテナントを決める。フラグ > `TASK_TENANT` > `.koyori-task.yaml` > `hosts[<api_url>].default_tenant`。
/// どれも無ければ `None`（トークンの束縛先から引く）。
pub fn resolve_tenant(
    flag: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    repo: Option<&RepoConfig>,
    host: Option<&HostEntry>,
    config_path: &Path,
) -> Option<(String, Source)> {
    if let Some(tenant) = flag {
        return Some((tenant.trim().to_string(), Source::Flag("--tenant")));
    }
    if let Some(tenant) = var(env, "TASK_TENANT") {
        return Some((tenant.trim().to_string(), Source::Env("TASK_TENANT")));
    }
    if let Some(repo) = repo
        && let Some(tenant) = &repo.tenant
    {
        return Some((tenant.clone(), Source::RepoFile(repo.path.clone())));
    }
    host.and_then(|entry| entry.default_tenant.clone())
        .map(|tenant| (tenant, Source::HomeConfig(config_path.to_path_buf())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, ConfigStore) {
        let home = tempfile::tempdir().unwrap();
        let store = ConfigStore::from_home(home.path());
        (home, store)
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        }
    }

    fn logged_in(api_url: &str, token: &str) -> TaskConfig {
        TaskConfig {
            default_host: Some(api_url.into()),
            hosts: [(
                api_url.to_string(),
                HostEntry {
                    token: Some(token.into()),
                    default_tenant: None,
                },
            )]
            .into(),
        }
    }

    fn none_from_os() -> Option<PathBuf> {
        None
    }

    const WINDOWS: bool = true;
    const POSIX: bool = false;

    /// Windows の PowerShell / cmd では HOME が無く USERPROFILE だけがある。
    ///
    /// `discover` は振り分けより先に走るので、ここで落ちると設定を作る
    /// `config set` すら実行できない。
    #[test]
    fn finds_the_home_directory_on_windows_where_only_userprofile_is_set() {
        let home = home_from_env_ordered(env_of(&[("USERPROFILE", "C:\\Users\\yupix")]), WINDOWS);
        assert_eq!(home, Some(PathBuf::from("C:\\Users\\yupix")));
    }

    /// 優先順位は移植元の Node（libuv）と同じにする。
    ///
    /// Windows で両方が別の値だと、HOME を先に見た時点で旧 CLI が保存したトークンを
    /// 見失う。逆に POSIX で USERPROFILE を拾うと、Node が使っていた場所とずれる。
    #[test]
    fn follows_the_platforms_own_precedence_when_both_are_set() {
        let both = [("HOME", "/home/yupix"), ("USERPROFILE", "C:\\Users\\yupix")];

        assert_eq!(
            home_from_env_ordered(env_of(&both), WINDOWS),
            Some(PathBuf::from("C:\\Users\\yupix"))
        );
        assert_eq!(
            home_from_env_ordered(env_of(&both), POSIX),
            Some(PathBuf::from("/home/yupix"))
        );
    }

    /// POSIX では Windows 用の変数を見ない（Node も見ない）。
    #[test]
    fn ignores_the_windows_variables_on_posix() {
        let windows_only = [
            ("USERPROFILE", "C:\\Users\\yupix"),
            ("HOMEDRIVE", "C:"),
            ("HOMEPATH", "\\Users\\yupix"),
        ];
        assert_eq!(home_from_env_ordered(env_of(&windows_only), POSIX), None);
    }

    #[test]
    fn falls_back_to_homedrive_and_homepath_on_windows() {
        let home = home_from_env_ordered(
            env_of(&[("HOMEDRIVE", "C:"), ("HOMEPATH", "\\Users\\yupix")]),
            WINDOWS,
        );
        assert_eq!(home, Some(PathBuf::from("C:\\Users\\yupix")));

        // 片方だけでは組み立てられない
        assert_eq!(
            home_from_env_ordered(env_of(&[("HOMEDRIVE", "C:")]), WINDOWS),
            None
        );
        assert_eq!(
            home_from_env_ordered(env_of(&[("HOMEPATH", "\\Users\\yupix")]), WINDOWS),
            None
        );
    }

    /// 空文字はホームとして使えない。設定がおかしな場所へ落ちるのを避ける。
    #[test]
    fn treats_an_empty_variable_as_unset() {
        assert_eq!(
            home_from_env_ordered(
                env_of(&[("USERPROFILE", ""), ("HOME", "C:\\msys\\home")]),
                WINDOWS
            ),
            Some(PathBuf::from("C:\\msys\\home"))
        );
        assert_eq!(
            home_from_env_ordered(env_of(&[("HOME", ""), ("USERPROFILE", "")]), WINDOWS),
            None
        );
        assert_eq!(home_from_env_ordered(env_of(&[("HOME", "")]), POSIX), None);
    }

    /// 環境変数が無ければ OS に聞く（Unix なら passwd）。
    #[test]
    fn asks_the_operating_system_when_no_variable_is_set() {
        let store =
            ConfigStore::discover_with(env_of(&[]), || Some(PathBuf::from("/var/lib/task")))
                .unwrap();
        assert_eq!(
            store.path(),
            Path::new("/var/lib/task/.config/task/config.yaml")
        );
    }

    #[test]
    fn reports_that_the_home_directory_could_not_be_found() {
        let err = ConfigStore::discover_with(env_of(&[]), none_from_os).unwrap_err();

        assert_eq!(err.exit_code, 2);
        assert!(err.message.contains("USERPROFILE"), "{}", err.message);
    }

    #[test]
    fn reads_and_writes_only_below_the_given_home() {
        let (home, store) = store();
        assert_eq!(store.path(), home.path().join(".config/task/config.yaml"));
        assert_eq!(store.load().unwrap(), TaskConfig::default());

        store
            .save(&logged_in("https://task.invalid", "secret"))
            .unwrap();

        assert_eq!(
            store.load().unwrap().hosts["https://task.invalid"]
                .token
                .as_deref(),
            Some("secret")
        );
    }

    /// 作成した瞬間から 0600 であること。
    ///
    /// `fs::write` で作ると 0644 で生まれ、chmod が走るまでの間、同じマシンの
    /// 他の利用者にトークンが読める。書き込みだけを直接呼んで、あとからの
    /// chmod に頼らずに閉じていることを確かめる。
    #[cfg(unix)]
    #[test]
    fn creates_the_config_directory_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let (_home, store) = store();
        store.save(&TaskConfig::default()).unwrap();

        let dir = store.path().parent().unwrap().to_path_buf();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn creates_the_token_file_already_restricted_without_relying_on_chmod() {
        use std::os::unix::fs::PermissionsExt;

        let (_home, store) = store();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();

        write_private(&store.path(), "token: secret\n").unwrap();

        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// 緩い権限で作られていた既存の設定も、rename で置き換えた後は 0600 になる。
    #[cfg(unix)]
    #[test]
    fn tightens_a_config_file_that_was_already_world_readable() {
        use std::os::unix::fs::PermissionsExt;

        let (_home, store) = store();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        std::fs::write(store.path(), "token: old\n").unwrap();
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();

        store
            .save(&logged_in("https://task.invalid", "new"))
            .unwrap();

        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_token_file_readable_only_by_its_owner_across_rewrites() {
        use std::os::unix::fs::PermissionsExt;

        let (_home, store) = store();
        store.save(&logged_in("https://task.invalid", "a")).unwrap();
        // 上書き時にモード指定が効かない経路を踏ませる（2 回目でも 0600 のままか）
        store.save(&logged_in("https://task.invalid", "b")).unwrap();

        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// 書き込みの途中で失敗しても、既存の設定はそのまま残り、一時ファイルも残らない。
    #[test]
    fn a_failed_write_keeps_the_previous_config_and_leaves_no_temp_file() {
        use std::io::Write;

        let (_home, store) = store();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        std::fs::write(store.path(), "token: old\n").unwrap();

        let result = write_private_with(&store.path(), |file| {
            file.write_all(b"token: half")?;
            Err(std::io::Error::other("disk full"))
        });

        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(store.path()).unwrap(),
            "token: old\n"
        );
        let entries: Vec<_> = std::fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.yaml")]);
    }

    /// 置き換え（rename）に失敗しても、置き換え先は変わらず一時ファイルも残らない。
    #[test]
    fn a_failed_persist_leaves_the_target_and_no_temp_file() {
        let (_home, store) = store();
        let dir = store.path();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keep"), "old").unwrap();

        let result = store.save(&logged_in("https://task.invalid", "new"));

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(dir.join("keep")).unwrap(), "old");
        // 一時ファイルは親ディレクトリに作られるので、そちらに残っていないことを見る
        let entries: Vec<_> = std::fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("config.yaml")]);
        let inner: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(inner, vec![std::ffi::OsString::from("keep")]);
    }

    /// 設定がシンボリックリンクでも、リンクを保ったままリンク先の実体を置き換える。
    #[cfg(unix)]
    #[test]
    fn keeps_a_symlinked_config_as_a_link_and_replaces_its_target() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let (home, store) = store();
        let real_dir = home.path().join("dotfiles");
        std::fs::create_dir_all(&real_dir).unwrap();
        let real = real_dir.join("task-config.yaml");
        std::fs::write(&real, "token: old\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        symlink(&real, store.path()).unwrap();

        store
            .save(&logged_in("https://task.invalid", "new-token"))
            .unwrap();

        assert!(
            std::fs::symlink_metadata(store.path())
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_link(store.path()).unwrap(), real);
        let raw = std::fs::read_to_string(&real).unwrap();
        assert!(raw.contains("new-token"), "{raw}");
        assert_eq!(
            std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            store.load().unwrap().hosts["https://task.invalid"]
                .token
                .as_deref(),
            Some("new-token")
        );
        let entries: Vec<_> = std::fs::read_dir(real_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![std::ffi::OsString::from("task-config.yaml")]);
    }

    /// 壊れたリンクはリンク先のパスに新しく作る（リンクは残る）。
    #[cfg(unix)]
    #[test]
    fn a_broken_symlink_stays_a_link_and_the_target_is_created() {
        use std::os::unix::fs::symlink;

        let (home, store) = store();
        let real = home.path().join("missing-config.yaml");
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        symlink(&real, store.path()).unwrap();

        store
            .save(&logged_in("https://task.invalid", "new-token"))
            .unwrap();

        assert!(
            std::fs::symlink_metadata(store.path())
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            std::fs::read_to_string(&real)
                .unwrap()
                .contains("new-token")
        );
        assert_eq!(
            store.load().unwrap().hosts["https://task.invalid"]
                .token
                .as_deref(),
            Some("new-token")
        );
    }

    /// リンクが連鎖していても、中間のリンクを通常ファイルにせず最後の実体を置き換える。
    #[cfg(unix)]
    #[test]
    fn a_symlink_chain_keeps_every_link_and_replaces_the_final_target() {
        use std::os::unix::fs::symlink;

        let (home, store) = store();
        let real_dir = home.path().join("dotfiles");
        std::fs::create_dir_all(&real_dir).unwrap();
        let real = real_dir.join("task-config.yaml");
        std::fs::write(&real, "token: old\n").unwrap();
        let link_c = real_dir.join("link-c");
        let link_b = real_dir.join("link-b");
        symlink("task-config.yaml", &link_c).unwrap();
        symlink("link-c", &link_b).unwrap();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        symlink(&link_b, store.path()).unwrap();

        store
            .save(&logged_in("https://task.invalid", "new-token"))
            .unwrap();

        for link in [store.path(), link_b.clone(), link_c.clone()] {
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{}",
                link.display()
            );
        }
        assert!(
            std::fs::read_to_string(&real)
                .unwrap()
                .contains("new-token")
        );
        assert_eq!(
            store.load().unwrap().hosts["https://task.invalid"]
                .token
                .as_deref(),
            Some("new-token")
        );
    }

    /// 壊れたリンクの連鎖は、最後のリンク先に作られ、途中のリンクも残る。
    #[cfg(unix)]
    #[test]
    fn a_broken_symlink_chain_stays_links_and_creates_the_final_target() {
        use std::os::unix::fs::symlink;

        let (home, store) = store();
        let dir = home.path().join("links");
        std::fs::create_dir_all(&dir).unwrap();
        let final_target = dir.join("config.yaml");
        let link_b = dir.join("link-b");
        symlink("config.yaml", &link_b).unwrap();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        symlink(&link_b, store.path()).unwrap();

        store
            .save(&logged_in("https://task.invalid", "new-token"))
            .unwrap();

        for link in [store.path(), link_b.clone()] {
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "{}",
                link.display()
            );
        }
        assert!(
            std::fs::read_to_string(&final_target)
                .unwrap()
                .contains("new-token")
        );
        assert_eq!(
            store.load().unwrap().hosts["https://task.invalid"]
                .token
                .as_deref(),
            Some("new-token")
        );
    }

    /// 循環するリンクはエラーにし、リンクも中身も変えない。
    #[cfg(unix)]
    #[test]
    fn a_symlink_loop_is_an_error_and_changes_nothing() {
        use std::os::unix::fs::symlink;

        let (_home, store) = store();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        let link_b = store.path().parent().unwrap().join("link-b");
        symlink("config.yaml", &link_b).unwrap();
        symlink("link-b", store.path()).unwrap();

        let result = store.save(&logged_in("https://task.invalid", "new-token"));

        assert!(result.is_err());
        for link in [store.path(), link_b] {
            assert!(
                std::fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
        let entries: Vec<_> = std::fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 2);
    }

    /// 緩い権限の既存ファイルは別の inode に置き換える。旧 inode に新しいトークンは書かれない。
    #[cfg(unix)]
    #[test]
    fn replaces_a_world_readable_config_without_writing_into_the_old_file() {
        use std::io::Read;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let (_home, store) = store();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        std::fs::write(store.path(), "token: old\n").unwrap();
        std::fs::set_permissions(store.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        let old_inode = std::fs::metadata(store.path()).unwrap().ino();
        // 置き換えの前から開いている相手（旧 inode）の fd
        let mut old_file = std::fs::File::open(store.path()).unwrap();

        store
            .save(&logged_in("https://task.invalid", "new-token"))
            .unwrap();

        let metadata = std::fs::metadata(store.path()).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_ne!(metadata.ino(), old_inode);
        let mut old_contents = String::new();
        old_file.read_to_string(&mut old_contents).unwrap();
        assert!(!old_contents.contains("new-token"));
    }

    #[test]
    fn treats_an_empty_config_file_as_no_configuration() {
        let (_home, store) = store();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        std::fs::write(store.path(), "").unwrap();

        assert_eq!(store.load().unwrap(), TaskConfig::default());
    }

    fn repo(api_url: Option<&str>, tenant: Option<&str>) -> RepoConfig {
        RepoConfig {
            path: "/repo/.koyori-task.yaml".into(),
            api_url: api_url.map(Into::into),
            tenant: tenant.map(Into::into),
            project: None,
            unknown_keys: Vec::new(),
        }
    }

    fn two_hosts() -> TaskConfig {
        let mut config = logged_in("https://a.invalid", "a-token");
        config.host_mut("https://b.invalid").token = Some("b-token".into());
        config
    }

    const PATH: &str = "/home/me/.config/task/config.yaml";

    fn api_url_of(
        flag: Option<&str>,
        env: &[(&str, &str)],
        repo: Option<&RepoConfig>,
        config: &TaskConfig,
    ) -> Result<Option<(String, Source)>> {
        resolve_api_url(flag, &env_of(env), repo, config, Path::new(PATH))
    }

    /// フラグ > TASK_API_URL > .koyori-task.yaml > default_host。どれも正規化して返す。
    #[test]
    fn the_api_url_comes_from_the_flag_then_the_env_then_the_repository_then_the_home() {
        let config = logged_in("https://home.invalid", "t");
        let file = repo(Some("https://repo.invalid"), None);
        let env = [("TASK_API_URL", "HTTPS://Env.invalid:443/")];

        assert_eq!(
            api_url_of(Some("https://flag.invalid/"), &env, Some(&file), &config).unwrap(),
            Some(("https://flag.invalid".into(), Source::Flag("--api-url")))
        );
        assert_eq!(
            api_url_of(None, &env, Some(&file), &config).unwrap(),
            Some(("https://env.invalid".into(), Source::Env("TASK_API_URL")))
        );
        assert_eq!(
            api_url_of(None, &[("TASK_API_URL", "")], Some(&file), &config).unwrap(),
            Some((
                "https://repo.invalid".into(),
                Source::RepoFile("/repo/.koyori-task.yaml".into())
            ))
        );
        assert_eq!(
            api_url_of(None, &[], None, &config).unwrap(),
            Some((
                "https://home.invalid".into(),
                Source::HomeConfig(PATH.into())
            ))
        );
        assert_eq!(
            api_url_of(None, &[], None, &TaskConfig::default()).unwrap(),
            None
        );
        let err = api_url_of(Some("https://u:p@h"), &[], None, &config).unwrap_err();
        assert_eq!(err.exit_code, 2);
    }

    /// `api_url` の無い旧い `.koyori-task.yaml` は、登録が 1 件なら default_host を使い、
    /// 2 件以上なら明示を求めて止める（どのホストのリポジトリか決められない）。
    #[test]
    fn an_old_repository_file_uses_the_default_host_only_with_a_single_host() {
        let old = repo(None, None);
        assert_eq!(
            api_url_of(None, &[], Some(&old), &logged_in("https://a.invalid", "t"))
                .unwrap()
                .map(|(url, _)| url),
            Some("https://a.invalid".into())
        );

        let err = api_url_of(None, &[], Some(&old), &two_hosts()).unwrap_err();
        assert_eq!(err.exit_code, 2);
        assert!(err.message.contains("has no api_url"), "{}", err.message);
        assert!(err.message.contains("2 hosts"), "{}", err.message);

        // 明示があれば止めない。リポジトリの外では default_host をそのまま使う
        assert!(api_url_of(Some("https://b.invalid"), &[], Some(&old), &two_hosts()).is_ok());
        assert!(api_url_of(None, &[], None, &two_hosts()).unwrap().is_some());
    }

    /// 保存したトークンは、保存したときの `api_url` にしか使わない。
    #[test]
    fn a_saved_token_is_used_only_for_its_own_api_url() {
        let config = two_hosts();
        let path = Path::new(PATH);
        let home = Source::HomeConfig(path.into());
        let token = |api_url: &str, env: &[(&str, &str)]| {
            resolve_token(api_url, &home, &env_of(env), &config, path)
        };

        assert!(matches!(
            token("https://b.invalid", &[]),
            ResolvedToken::Token { token, .. } if token == "b-token"
        ));
        assert_eq!(token("https://evil.invalid", &[]), ResolvedToken::Missing);
        // 空文字の TASK_TOKEN は未設定
        assert!(matches!(
            token("https://a.invalid", &[("TASK_TOKEN", "")]),
            ResolvedToken::Token { token, .. } if token == "a-token"
        ));
    }

    /// `TASK_TOKEN` は、行き先を `--api-url` か `TASK_API_URL` で明示したときだけ使う。
    #[test]
    fn task_token_is_used_only_for_an_explicit_api_url() {
        let config = two_hosts();
        let path = Path::new(PATH);
        let env = env_of(&[("TASK_TOKEN", "env-token")]);
        let token =
            |api_url: &str, source: Source| resolve_token(api_url, &source, &env, &config, path);

        // 明示した行き先では、保存した値に勝つ
        for source in [Source::Flag("--api-url"), Source::Env("TASK_API_URL")] {
            assert_eq!(
                token("https://evil.invalid", source.clone()),
                ResolvedToken::Token {
                    token: "env-token".into(),
                    source: Source::Env("TASK_TOKEN")
                }
            );
            assert!(matches!(
                token("https://a.invalid", source),
                ResolvedToken::Token { token, .. } if token == "env-token"
            ));
        }
        // ファイルや default_host が選んだ行き先には送らない。保存した値があればそれを使う
        for source in [
            Source::RepoFile("/repo/.koyori-task.yaml".into()),
            Source::HomeConfig(PATH.into()),
        ] {
            match token("https://evil.invalid", source.clone()) {
                ResolvedToken::NotSendable(err) => {
                    assert_eq!(err.exit_code, 2);
                    assert_eq!(
                        err.message,
                        format!(
                            "TASK_TOKEN is not sent to https://evil.invalid, which was chosen by {source}; to use TASK_TOKEN, set the destination explicitly with TASK_API_URL or --api-url"
                        )
                    );
                }
                other => panic!("expected NotSendable, got {other:?}"),
            }
            assert_eq!(
                token("https://a.invalid", source),
                ResolvedToken::Token {
                    token: "a-token".into(),
                    source: Source::HomeConfig(PATH.into())
                }
            );
        }
    }

    /// 手で書いた登録のキーも正規化して比べる。
    #[test]
    fn host_keys_are_compared_after_normalization() {
        let mut config = TaskConfig::default();
        config.hosts.insert(
            "HTTPS://Task.invalid:443/api/".into(),
            HostEntry {
                token: Some("t".into()),
                default_tenant: None,
            },
        );
        assert!(config.host("https://task.invalid/api").is_some());
        config.host_mut("https://task.invalid/api").default_tenant = Some("acme".into());
        assert_eq!(config.hosts.len(), 1);

        config.host_mut("https://task.invalid/api").token = None;
        config.host_mut("https://task.invalid/api").default_tenant = None;
        config.drop_empty_hosts();
        assert!(config.hosts.is_empty());
    }

    /// フラグ > TASK_TENANT > .koyori-task.yaml > ホストの default_tenant。
    #[test]
    fn the_tenant_comes_from_the_flag_then_the_env_then_the_repository_then_the_host() {
        let file = repo(None, Some("repo-tenant"));
        let host = HostEntry {
            token: None,
            default_tenant: Some("home-tenant".into()),
        };
        let path = Path::new(PATH);
        let env = env_of(&[("TASK_TENANT", "env-tenant")]);
        let none = env_of(&[]);

        assert_eq!(
            resolve_tenant(Some("flag"), &env, Some(&file), Some(&host), path),
            Some(("flag".into(), Source::Flag("--tenant")))
        );
        assert_eq!(
            resolve_tenant(None, &env, Some(&file), Some(&host), path),
            Some(("env-tenant".into(), Source::Env("TASK_TENANT")))
        );
        assert_eq!(
            resolve_tenant(None, &none, Some(&file), Some(&host), path),
            Some((
                "repo-tenant".into(),
                Source::RepoFile("/repo/.koyori-task.yaml".into())
            ))
        );
        assert_eq!(
            resolve_tenant(None, &none, None, Some(&host), path),
            Some(("home-tenant".into(), Source::HomeConfig(path.into())))
        );
        assert_eq!(resolve_tenant(None, &none, None, None, path), None);
    }

    /// 旧形式は自動で移さず、資格情報を落とした URL と `auth login` を案内して止める。
    #[test]
    fn the_old_format_is_rejected_with_the_login_command() {
        let (_home, store) = store();
        std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        let path = store.path().display().to_string();

        for (raw, urls) in [
            (
                "api_url: https://alice:secret@a.invalid/api\ntoken: old\ntenant_id: x\n",
                &["https://a.invalid/api"][..],
            ),
            (
                "profiles:\n  work:\n    api_url: https://b.invalid\n    token: b\n",
                &["https://b.invalid"][..],
            ),
            ("token: t\n", &[][..]),
        ] {
            std::fs::write(store.path(), raw).unwrap();
            let err = store.load().unwrap_err();
            assert_eq!(err.exit_code, 2, "{raw:?}");
            assert!(
                err.message
                    .starts_with(&format!("{path} uses the old format")),
                "{}",
                err.message
            );
            assert!(
                err.message.contains(&format!("mv {path} {path}.old")),
                "{}",
                err.message
            );
            assert!(!err.message.contains("secret"), "{}", err.message);
            for url in urls {
                assert!(
                    err.message
                        .contains(&format!("task auth login --api-url {url}")),
                    "{}",
                    err.message
                );
            }
            // ファイルは書き換えない
            assert_eq!(std::fs::read_to_string(store.path()).unwrap(), raw);
        }
    }

    #[test]
    fn round_trips_hosts_and_reads_null_entries() {
        let (_home, store) = store();
        let config = two_hosts();
        store.save(&config).unwrap();
        assert_eq!(store.load().unwrap(), config);

        std::fs::write(store.path(), "hosts:\n  https://a.invalid:\n").unwrap();
        assert_eq!(
            store.load().unwrap().hosts["https://a.invalid"],
            HostEntry::default()
        );
    }

    #[test]
    fn the_forbidden_hint_names_what_to_change() {
        assert!(
            Source::Env("TASK_TENANT")
                .forbidden_hint()
                .ends_with("unset TASK_TENANT")
        );
        assert!(
            Source::RepoFile("/repo/.koyori-task.yaml".into())
                .forbidden_hint()
                .contains("fix `tenant` in /repo/.koyori-task.yaml")
        );
        assert!(
            Source::HomeConfig(PATH.into())
                .forbidden_hint()
                .ends_with("run `task config unset default_tenant`")
        );
    }
}
