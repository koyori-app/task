//! `~/.config/task/config.yaml` の既定値（`default_host`・`default_tenant`）の操作。
//! トークンは `auth login` / `auth logout` だけが触る。

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::json;

use crate::Context;
use crate::cli::ConfigCommand;
use crate::config::{self, CONFIG_KEYS};
use crate::error::{CliError, Result};
use crate::output::{OutputOptions, print};
use crate::probe;

/// `config list` の出力。トークンは出さない（画面やログに残さない）。
#[derive(Serialize)]
struct ConfigListing<'a> {
    default_host: Option<&'a String>,
    hosts: BTreeMap<&'a String, HostListing<'a>>,
}

#[derive(Serialize)]
struct HostListing<'a> {
    logged_in: bool,
    default_tenant: Option<&'a String>,
}

/// 確かめられなかった `default_host` を、そのまま保存する手段の案内。
const NO_VERIFY_HINT: &str =
    "Use `task config set default_host <url> --no-verify` to save it without checking.";

/// `default_tenant` は、行き先の `api_url`（`--api-url` > `TASK_API_URL` > `.koyori-task.yaml` >
/// `default_host`）の登録に書く。
///
/// 外へ出るのは `set default_host`（`--no-verify` なし）だけ。認証なしの要求で、トークンは送らない。
pub async fn run(command: ConfigCommand, context: &Context, output: OutputOptions) -> Result<i32> {
    let store = context.store();
    let path = store.path();
    match command {
        ConfigCommand::List => {
            let config = store.load()?;
            print(
                &ConfigListing {
                    default_host: config.default_host.as_ref(),
                    hosts: config
                        .hosts
                        .iter()
                        .map(|(url, entry)| {
                            (
                                url,
                                HostListing {
                                    logged_in: entry.token.is_some(),
                                    default_tenant: entry.default_tenant.as_ref(),
                                },
                            )
                        })
                        .collect(),
                },
                output,
            );
        }
        ConfigCommand::Get { key } => {
            let value = match check_key(&key)? {
                "default_host" => store.load()?.default_host,
                _ => {
                    let (api_url, config) = target_host(context)?;
                    config
                        .host(&api_url)
                        .and_then(|entry| entry.default_tenant.clone())
                }
            };
            if output.json {
                print(&json!({ "key": key, "value": value }), output);
            } else {
                println!("{}", value.unwrap_or_default());
            }
        }
        ConfigCommand::Set {
            key,
            value,
            no_verify,
        } => match check_key(&key)? {
            "default_host" => {
                // 確認は load より前に置く。確かめられなければ、ファイルを読みも書きもしない
                let saved = if no_verify {
                    probe::normalize_api_url(&value)?
                } else {
                    probe::probe_api_url(&value, NO_VERIFY_HINT).await?
                };
                let mut config = store.load()?;
                config.default_host = Some(saved.clone());
                store.save(&config)?;
                // 入力に `/api` を足した形になることがあるので、保存した値を出す
                println!("Set default_host to {saved} in {}", path.display());
            }
            _ => {
                let value = value.trim().to_string();
                if value.is_empty() {
                    return Err(CliError::validation("default_tenant must not be empty"));
                }
                let (api_url, mut config) = target_host(context)?;
                config.host_mut(&api_url).default_tenant = Some(value.clone());
                store.save(&config)?;
                println!(
                    "Set default_tenant to {value} for {api_url} in {}",
                    path.display()
                );
            }
        },
        ConfigCommand::Unset { key } => match check_key(&key)? {
            "default_host" => {
                let mut config = store.load()?;
                config.default_host = None;
                store.save(&config)?;
                println!("Removed default_host from {}", path.display());
            }
            _ => {
                let (api_url, mut config) = target_host(context)?;
                config.host_mut(&api_url).default_tenant = None;
                config.drop_empty_hosts();
                store.save(&config)?;
                println!(
                    "Removed default_tenant for {api_url} from {}",
                    path.display()
                );
            }
        },
    }
    Ok(0)
}

/// `default_tenant` を読み書きする登録の `api_url`。
fn target_host(context: &Context) -> Result<(String, config::TaskConfig)> {
    let (api_url, config) = context.api_url()?;
    let (api_url, _) = api_url.ok_or_else(config::no_api_url_error)?;
    Ok((api_url, config))
}

fn check_key(key: &str) -> Result<&'static str> {
    CONFIG_KEYS
        .into_iter()
        .find(|allowed| *allowed == key)
        .ok_or_else(|| {
            let hint = match key {
                "api_url" | "token" | "tenant_id" => {
                    " (use `task auth login` for the token, and api_url / tenant in .koyori-task.yaml)"
                }
                _ => "",
            };
            CliError::validation(format!("Unknown config key: {key}{hint}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_key_the_config_file_does_not_have() {
        let err = check_key("api-url").unwrap_err();
        assert!(err.message.contains("Unknown config key: api-url"));
        assert_eq!(err.exit_code, 2);
        // 旧いキーには、代わりの手段を添える
        assert!(
            check_key("token")
                .unwrap_err()
                .message
                .contains("task auth login")
        );
    }

    #[test]
    fn accepts_every_documented_key() {
        for key in CONFIG_KEYS {
            assert_eq!(check_key(key).unwrap(), key);
        }
    }
}
