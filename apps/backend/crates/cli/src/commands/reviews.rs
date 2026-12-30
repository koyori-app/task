//! レビュー指摘のコマンド。仕様は `docs/dev/features/review-findings/index.md` の「CLI」 が正。
//!
//! 送信前の検証をここで持つのは、AI が生成した JSON の取り違え（severity の綴り、
//! キーの綴り、必須項目の欠落）をサーバーの検証に任せきりにすると、どこを直せばよいかの
//! 手がかりが薄くなるため。綴りと規則は backend の型（`entity` / `common`）を
//! そのまま使い、CLI 側に写しを作らない。

use std::io::Read;
use std::process::Stdio;

use common::forge_repo::{OwnerShape, split_repo};
use entity::review_findings::{FindingSeverity, FindingState};
use payload::reviews::{
    CarryOverReviewRequest, CarryOverReviewResponse, CreateFindingInput, CreateReviewRequest,
    CrossTenantReviewedPullRequest, CrossTenantReviewedPullRequestsResponse, FindingResponse,
    ReviewDetailResponse, ReviewProjectSummary, ReviewResponse, ReviewSummaryResponse,
    ReviewTenantSummary, ReviewedPrState, ReviewedPullRequest, UpdateFindingContentRequest,
    UpdateFindingStateRequest,
};
use sea_orm::Iterable;
use serde::Serialize;
use serde_json::Value;
use validator::{Validate, ValidationError, ValidationErrors, ValidationErrorsKind};

use crate::Context;
use crate::cli::ReviewCommand;
use crate::commands::tasks::{check_limit, offset_for, page_summary};
use crate::error::{CliError, Result};
use crate::output::{OutputOptions, print};
use crate::resolve::{is_uuid, resolve_project, resolve_project_key};
use crate::text_input::resolve_body;

/// 実行後に呼び出し側へ返す終了コード。ゲートは通してよい理由が揃わなければ 1 で終わる。
pub async fn run(context: &Context, command: ReviewCommand, output: OutputOptions) -> Result<i32> {
    match command {
        ReviewCommand::PullRequests {
            project,
            state,
            unresolved,
            author,
            limit,
            page,
        } => {
            let state = validate_csv(state.as_deref(), &ReviewedPrState::ALL, "state")?;
            let limit = check_limit(limit, 200)?;
            let offset = offset_for(page, limit)?;
            // 匿名は明示 --project のときだけプロジェクト内の一覧を読み、絞り込みと
            // ページ指定は CLI 側で行う（プロジェクト内の API はクエリを受け取らない）
            if context.anonymous_api_url()?.is_some() {
                let Some(key) = project.as_deref() else {
                    return Err(CliError::validation(
                        "Anonymous mode needs --project <KEY> for `review pull-requests`",
                    ));
                };
                let api = context.connect_read_project().await?;
                let project = resolve_project(&api, key).await?;
                let all: Vec<ReviewedPullRequest> = api
                    .get(
                        &[
                            "v1",
                            "tenants",
                            api.tenant_id(),
                            "projects",
                            &project.id.to_string(),
                            "reviews",
                            "pull-requests",
                        ],
                        &[],
                    )
                    .await?;
                let filtered = filter_reviewed_pull_requests(
                    all,
                    state.as_deref(),
                    unresolved,
                    author.as_deref(),
                );
                let total = filtered.len() as u64;
                let rows: Vec<ReviewedPullRequest> = filtered
                    .into_iter()
                    .skip(usize::try_from(offset).unwrap_or(usize::MAX))
                    .take(limit as usize)
                    .collect();
                if output.json {
                    let response = CrossTenantReviewedPullRequestsResponse {
                        total,
                        pull_requests: rows
                            .into_iter()
                            .map(|pull_request| CrossTenantReviewedPullRequest {
                                tenant: ReviewTenantSummary {
                                    id: project.tenant_id,
                                    display_id: api.display_tenant().to_string(),
                                    name: String::new(),
                                },
                                project: ReviewProjectSummary {
                                    id: project.id,
                                    key: project.key.clone(),
                                    name: project.name.clone(),
                                },
                                latest_head_sha: None,
                                pull_request,
                            })
                            .collect(),
                    };
                    print(&response, output);
                } else {
                    let shown = rows.len();
                    for pr in rows {
                        let rounds = if pr.rounds == 0 {
                            "-".to_string()
                        } else {
                            format!("R{}", pr.rounds)
                        };
                        let title = pr
                            .pr_title
                            .unwrap_or_default()
                            .replace(['\r', '\n', '\t'], " ");
                        println!(
                            "{}/{}\tPR #{}\t{}\t{rounds}\tunresolved={}\tblocking={}\tfixed={}\t{}\t{title}",
                            api.display_tenant(),
                            project.key,
                            pr.pr_number,
                            pr.state,
                            pr.unresolved,
                            pr.blocking,
                            pr.unresolved_fixed,
                            pr.repository.as_deref().unwrap_or("-"),
                        );
                    }
                    println!(
                        "{}",
                        page_summary(
                            shown,
                            total,
                            page,
                            offset.saturating_add(shown as u64) < total
                        )
                    );
                }
                return Ok(0);
            }
            // テナント横断の一覧なので、絞り込みは明示の `--tenant` だけ（TASK_TENANT と
            // `.koyori-task.yaml` の `tenant` は使わない）
            let tenant = context.tenant_flag().map(str::to_owned);
            let (api, tenant_id, project_id) = match (tenant, project) {
                (None, Some(key)) if !is_uuid(&key) => {
                    let api = context.connect_read_project().await?;
                    let project = resolve_project(&api, &key).await?;
                    let tenant_id = api.tenant_id().to_owned();
                    (api, Some(tenant_id), Some(project.id.to_string()))
                }
                (tenant, project) => {
                    let api = context.connect_token_only()?;
                    let tenant_id = match tenant {
                        Some(tenant) => Some(api.resolve_tenant_arg(&tenant).await?),
                        None => None,
                    };
                    let project_id = match (&tenant_id, project) {
                        (Some(tenant_id), Some(key)) if !is_uuid(&key) => Some(
                            resolve_project_key(&api, tenant_id, &key)
                                .await?
                                .id
                                .to_string(),
                        ),
                        (_, project) => project,
                    };
                    (api, tenant_id, project_id)
                }
            };
            let mut query = vec![("limit", limit.to_string()), ("offset", offset.to_string())];
            query.extend(
                [
                    ("tenant_id", tenant_id),
                    ("project_id", project_id),
                    ("state", state),
                    ("unresolved", unresolved.map(|value| value.to_string())),
                    ("author", author),
                ]
                .into_iter()
                .filter_map(|(key, value)| Some((key, value?))),
            );
            let response: CrossTenantReviewedPullRequestsResponse = api
                .get(&["v1", "users", "me", "reviews", "pull-requests"], &query)
                .await?;
            if output.json {
                print(&response, output);
            } else {
                let shown = response.pull_requests.len();
                for row in response.pull_requests {
                    let pr = row.pull_request;
                    let rounds = if pr.rounds == 0 {
                        "-".to_string()
                    } else {
                        format!("R{}", pr.rounds)
                    };
                    let title = pr
                        .pr_title
                        .unwrap_or_default()
                        .replace(['\r', '\n', '\t'], " ");
                    println!(
                        "{}/{}\tPR #{}\t{}\t{rounds}\tunresolved={}\tblocking={}\tfixed={}\t{}\t{title}",
                        row.tenant.display_id,
                        row.project.key,
                        pr.pr_number,
                        pr.state,
                        pr.unresolved,
                        pr.blocking,
                        pr.unresolved_fixed,
                        pr.repository.as_deref().unwrap_or("-"),
                    );
                }
                println!(
                    "{}",
                    page_summary(
                        shown,
                        response.total,
                        page,
                        offset.saturating_add(shown as u64) < response.total
                    )
                );
            }
        }
        ReviewCommand::Submit { file, project, pr } => {
            let pr = pr.as_deref().map(parse_pr_number).transpose()?;
            let payload = parse_submit_payload(&read_json_input(&file)?, pr)?;
            // 検証を終えてから接続する。設定不足で、直せる誤りの指摘を隠さない
            let project = context.project(project)?;
            let api = &context.connect().await?;
            let project = resolve_project(api, &project).await?;
            let created: ReviewDetailResponse = api
                .post(
                    &[
                        "v1",
                        "tenants",
                        api.tenant_id(),
                        "projects",
                        &project.id.to_string(),
                        "reviews",
                    ],
                    &payload,
                )
                .await?;
            print(&created, output);
        }
        ReviewCommand::CarryOver {
            project,
            from_pr,
            to_pr,
            from_repo,
            from_host,
            from_host_url,
        } => {
            let from_pr = parse_pr_flag("--from-pr", &from_pr)?;
            let to_pr = parse_pr_flag("--to-pr", &to_pr)?;
            let from_repo =
                validate_repo_flag("--from-repo", from_repo.as_deref(), from_host.as_deref())?;
            // 元のリポジトリを指していなければ、サーバーは現在の連携先と見る。
            // 同じ PR 番号はその場合だけ「同じ PR」になる（明示した別リポジトリなら通る）
            if from_pr == to_pr && from_repo.is_none() {
                return Err(CliError::validation(
                    "--from-pr and --to-pr must be different pull requests".to_string(),
                ));
            }
            // 検証を終えてから接続する。設定不足で、直せる誤りの指摘を隠さない
            let project = context.project(project)?;
            let api = &context.connect().await?;
            let project = resolve_project(api, &project).await?;
            let carried: CarryOverReviewResponse = api
                .post(
                    &[
                        "v1",
                        "tenants",
                        api.tenant_id(),
                        "projects",
                        &project.id.to_string(),
                        "reviews",
                        "carry-over",
                    ],
                    &CarryOverReviewRequest {
                        from_pr_number: from_pr,
                        from_repo,
                        from_host,
                        from_host_url,
                        to_pr_number: to_pr,
                    },
                )
                .await?;
            print(&carried, output);
        }
        ReviewCommand::List {
            project,
            pr,
            repo,
            host,
            host_url,
            state,
            severity,
        } => {
            let pr = parse_pr_number(&pr)?;
            let repo = validate_repo(repo.as_deref(), host.as_deref())?;
            let state = validate_csv(
                state.as_deref(),
                &FindingState::iter().collect::<Vec<_>>(),
                "state",
            )?;
            let severity = validate_csv(
                severity.as_deref(),
                &FindingSeverity::iter().collect::<Vec<_>>(),
                "severity",
            )?;
            // 検証を終えてから接続する。設定不足で、直せる誤りの指摘を隠さない
            let project = context.project(project)?;
            let api = &context.connect_read_project().await?;
            let project = resolve_project(api, &project).await?;

            let mut query = vec![("pr", pr.to_string())];
            push_optional(&mut query, "repo", repo);
            push_optional(&mut query, "host", host);
            push_optional(&mut query, "host_url", host_url);
            push_optional(&mut query, "state", state);
            push_optional(&mut query, "severity", severity);

            let findings: Vec<FindingResponse> = api
                .get(
                    &[
                        "v1",
                        "tenants",
                        api.tenant_id(),
                        "projects",
                        &project.id.to_string(),
                        "review-findings",
                    ],
                    &query,
                )
                .await?;
            if output.json {
                print(&findings, output);
            } else {
                for finding in &findings {
                    println!("{}", format_finding(finding));
                }
            }
        }
        ReviewCommand::Rounds {
            project,
            pr,
            repo,
            host,
            host_url,
        } => {
            let pr = parse_pr_number(&pr)?;
            let repo = validate_repo(repo.as_deref(), host.as_deref())?;
            // 検証を終えてから接続する。設定不足で、直せる誤りの指摘を隠さない
            let project = context.project(project)?;
            let api = &context.connect_read_project().await?;
            let project = resolve_project(api, &project).await?;

            let base_query = {
                let mut query = vec![("pr", pr.to_string())];
                push_optional(&mut query, "repo", repo);
                push_optional(&mut query, "host", host);
                push_optional(&mut query, "host_url", host_url);
                query
            };
            let segments = [
                "v1",
                "tenants",
                api.tenant_id(),
                "projects",
                &project.id.to_string(),
                "reviews",
            ];
            let mut cursor: Option<String> = None;
            let mut seen = std::collections::HashSet::new();
            let mut rounds: Vec<ReviewResponse> = Vec::new();
            loop {
                let mut query = base_query.clone();
                if let Some(cursor) = &cursor {
                    query.push(("cursor", cursor.clone()));
                }
                let (page, next): (Vec<ReviewResponse>, Option<String>) =
                    api.get_page(&segments, &query).await?;
                rounds.extend(page);
                match next {
                    Some(next) if seen.insert(next.clone()) => cursor = Some(next),
                    Some(_) => {
                        return Err(CliError::new(
                            "API returned a repeated cursor; aborting to avoid an infinite loop",
                        ));
                    }
                    None => break,
                }
            }
            if output.json {
                print(&rounds, output);
            } else {
                for round in &rounds {
                    println!("{}", format_round(round));
                }
            }
        }
        ReviewCommand::Resolve {
            id,
            project,
            state,
            note,
        } => {
            let state = parse_state(&state)?;
            // 検証を終えてから接続する。設定不足で、直せる誤りの指摘を隠さない
            let project = context.project(project)?;
            let api = &context.connect().await?;
            let project = resolve_project(api, &project).await?;
            let updated: FindingResponse = api
                .patch(
                    &[
                        "v1",
                        "tenants",
                        api.tenant_id(),
                        "projects",
                        &project.id.to_string(),
                        "review-findings",
                        &id,
                    ],
                    &UpdateFindingStateRequest { state, note },
                )
                .await?;
            print(&updated, output);
        }
        ReviewCommand::Edit {
            id,
            project,
            title,
            body,
            body_file,
            file,
            clear_file,
            line,
            clear_line,
        } => {
            let request = UpdateFindingContentRequest {
                // 重大度は直せない（旗も持たない）。送らなければ API も断らない
                severity: None,
                title,
                body: resolve_body(body, body_file, "finding body")?,
                // 消すのは明示の旗だけ。空文字を「消す」と読むと、打ち間違いで位置が消える
                file: if clear_file {
                    Some(None)
                } else {
                    file.map(Some)
                },
                line: if clear_line {
                    Some(None)
                } else {
                    line.as_deref()
                        .map(|raw| parse_pr_flag("--line", raw).map(Some))
                        .transpose()?
                },
            };
            check_content_rules(&request)?;
            // 検証を終えてから接続する。設定不足で、直せる誤りの指摘を隠さない
            let project = context.project(project)?;
            let api = &context.connect().await?;
            let project = resolve_project(api, &project).await?;
            let updated: FindingResponse = api
                .patch(
                    &[
                        "v1",
                        "tenants",
                        api.tenant_id(),
                        "projects",
                        &project.id.to_string(),
                        "review-findings",
                        &id,
                        "content",
                    ],
                    &request,
                )
                .await?;
            print(&updated, output);
        }
        ReviewCommand::Summary {
            project,
            pr,
            repo,
            host,
            host_url,
            head,
            no_head_check,
            allow_unlinked,
        } => {
            let pr = parse_pr_number(&pr)?;
            let repo = validate_repo(repo.as_deref(), host.as_deref())?;
            // 検証を終えてから接続する。設定不足で、直せる誤りの指摘を隠さない
            let project = context.project(project)?;
            let api = &context.connect_read_project().await?;
            let project = resolve_project(api, &project).await?;

            let mut query = vec![("pr", pr.to_string())];
            push_optional(&mut query, "repo", repo);
            push_optional(&mut query, "host", host);
            push_optional(&mut query, "host_url", host_url);

            let summary: ReviewSummaryResponse = api
                .get(
                    &[
                        "v1",
                        "tenants",
                        api.tenant_id(),
                        "projects",
                        &project.id.to_string(),
                        "reviews",
                        "summary",
                    ],
                    &query,
                )
                .await?;

            let check_head = !no_head_check;
            let head = check_head.then(|| resolve_head(head.as_deref())).flatten();
            let failure = gate_failure(&summary, head.as_deref(), check_head, allow_unlinked);

            if output.json {
                print(
                    &SummaryOutput {
                        summary: &summary,
                        head: head.as_deref(),
                        blocked_reason: failure.as_deref(),
                    },
                    output,
                );
            } else {
                println!("{}", format_summary(&summary, failure.as_deref()));
            }
            // マージ前ゲートとして使えるよう、通してよい理由が揃わなければ非 0 で終わる
            if failure.is_some() {
                return Ok(1);
            }
        }
    }
    Ok(0)
}

/// `--json` のときだけ足す判定結果。集計そのものはサーバーの型のまま出す。
#[derive(Serialize)]
struct SummaryOutput<'a> {
    #[serde(flatten)]
    summary: &'a ReviewSummaryResponse,
    head: Option<&'a str>,
    blocked_reason: Option<&'a str>,
}

fn push_optional(
    query: &mut Vec<(&'static str, String)>,
    key: &'static str,
    value: Option<String>,
) {
    if let Some(value) = value {
        query.push((key, value));
    }
}

fn parse_pr_number(raw: &str) -> Result<i32> {
    parse_pr_flag("--pr", raw)
}

/// PR 番号のフラグを検証する。メッセージにはどのフラグが誤りかを入れる。
fn parse_pr_flag(flag: &str, raw: &str) -> Result<i32> {
    raw.parse::<i32>()
        .ok()
        .filter(|value| *value >= 1)
        .ok_or_else(|| {
            CliError::validation(format!("{flag} must be a positive integer (got: {raw})"))
        })
}

fn parse_state(raw: &str) -> Result<FindingState> {
    raw.parse::<FindingState>().map_err(|_| {
        CliError::validation(format!(
            "unknown state: {raw} (expected one of {})",
            join(&FindingState::iter().collect::<Vec<_>>())
        ))
    })
}

/// カンマ区切りの絞り込みを検証する。綴り違いを黙って通すと結果を誤読する。
fn validate_csv<T: Spelled + Copy>(
    raw: Option<&str>,
    allowed: &[T],
    label: &str,
) -> Result<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let values: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    for value in &values {
        if !allowed
            .iter()
            .any(|candidate| candidate.spelling() == *value)
        {
            return Err(CliError::validation(format!(
                "unknown {label}: {value} (expected one of {})",
                join(allowed)
            )));
        }
    }
    Ok((!values.is_empty()).then(|| values.join(",")))
}

/// 読み取りの視界にするリポジトリを検証する。未指定ならサーバーの既定（現在の連携先）。
///
/// 連携を差し替えると旧リポジトリのラウンドが既定の視界から外れるので、過去の
/// 連携先を明示して読めるようにする。空文字は「連携を張る前に溜めたラウンド」を指す
/// （サーバーが空文字列で控えている）ため、未指定に丸めない。
///
/// owner の形は `host` で決まる。`gitlab` なら入れ子の名前空間（`group/sub/name`）を許し、
/// ほか（未指定を含む）は一段の `owner/name` だけ。
fn validate_repo(raw: Option<&str>, host: Option<&str>) -> Result<Option<String>> {
    validate_repo_flag("--repo", raw, host)
}

/// [`validate_repo`] の本体。メッセージにはどのフラグが誤りかを入れる。
fn validate_repo_flag(flag: &str, raw: Option<&str>, host: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = raw else { return Ok(None) };
    let value = raw.trim();
    if value.is_empty() {
        return Ok(Some(String::new()));
    }
    if split_repo(value, OwnerShape::for_host(host)).is_none() {
        return Err(CliError::validation(format!(
            "{flag} must be owner/name, or \"\" for rounds recorded before the integration (got: {raw})"
        )));
    }
    Ok(Some(value.to_string()))
}

/// ファイルか標準入力から JSON を読む。`-` は標準入力。
pub(crate) fn read_json_input(file: &str) -> Result<Value> {
    let raw = if file == "-" {
        let mut buffer = String::new();
        std::io::stdin()
            .read_to_string(&mut buffer)
            .map_err(|err| CliError::validation(format!("cannot read stdin: {err}")))?;
        buffer
    } else {
        std::fs::read_to_string(file)
            .map_err(|err| CliError::validation(format!("cannot read {file}: {err}")))?
    };
    let where_ = if file == "-" { "stdin" } else { file };
    serde_json::from_str(&raw)
        .map_err(|err| CliError::validation(format!("invalid JSON in {where_}: {err}")))
}

/// 投入 JSON の最上位で受けるキー。
const ROUND_KEYS: &[&str] = &["pr", "pr_number", "head_sha", "summary", "findings"];
/// 指摘 1 件で受けるキー。
const FINDING_KEYS: &[&str] = &["severity", "title", "body", "file", "line"];

/// 知らないキーを断る。`findings` は省けるので、綴りの誤りを捨てると指摘 0 件のラウンドになる。
fn reject_unknown_keys(
    record: &serde_json::Map<String, Value>,
    allowed: &[&str],
    prefix: &str,
) -> Result<()> {
    let unknown: Vec<String> = record
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .map(|key| {
            if prefix.is_empty() {
                format!("`{key}`")
            } else {
                format!("`{prefix}.{key}`")
            }
        })
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(CliError::validation(format!(
        "unknown key {}; allowed keys: {}",
        unknown.join(", "),
        allowed.join(", ")
    )))
}

/// 投入 JSON を検証して API のリクエストへ変換する。
pub fn parse_submit_payload(
    input: &Value,
    pr_override: Option<i32>,
) -> Result<CreateReviewRequest> {
    let Some(record) = input.as_object() else {
        return Err(CliError::validation("review JSON must be an object"));
    };
    reject_unknown_keys(record, ROUND_KEYS, "")?;

    let pr_number = match pr_override {
        Some(value) => value,
        None => {
            let raw = non_null(record.get("pr")).or_else(|| non_null(record.get("pr_number")));
            raw.and_then(Value::as_i64)
                .and_then(|value| i32::try_from(value).ok())
                .filter(|value| *value >= 1)
                .ok_or_else(|| CliError::validation("review JSON needs a positive integer `pr`"))?
        }
    };

    let head_sha = record
        .get("head_sha")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CliError::validation("review JSON needs `head_sha` (the reviewed commit)")
        })?;
    // ゲートは head_sha を厳密一致で比べる。`git log --oneline` が見せるのは短縮 SHA
    // なので "60cdd77" と書くのは自然だが、それで確定したラウンドは指摘を全部
    // 解消しても通らなくなる。しかも出るのは「同じ commit に見えるのに再レビューが
    // 要る」という読み解きにくい形なので、投入時に弾く
    if !common::validation::COMMIT_SHA_REGEX.is_match(head_sha) {
        let raw = record
            .get("head_sha")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Err(CliError::validation(format!(
            "`head_sha` must be {} (got: {raw})",
            common::validation::COMMIT_SHA_EXPECTED
        )));
    }

    let summary = match record.get("summary") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(CliError::validation("`summary` must be a string")),
    };

    let findings = match non_null(record.get("findings")) {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| parse_finding(item, index))
            .collect::<Result<Vec<_>>>()?,
        Some(_) => return Err(CliError::validation("`findings` must be an array")),
    };

    let request = CreateReviewRequest {
        pr_number,
        head_sha: head_sha.to_string(),
        summary,
        findings,
    };
    // 上限・範囲（summary 20000 字、指摘 200 件、title 200 字、line >= 1 …）は
    // DTO に付いている規則をそのまま走らせる。ここで写しを持つと backend と二重管理になり、
    // 走らせないと「findings[137].line が 0」を 400 の一文から辿る羽目になる
    check_payload_rules(&request)?;
    Ok(request)
}

/// payload の `Validate` を走らせ、違反をフィールドのパス付きで返す。
fn check_payload_rules(request: &CreateReviewRequest) -> Result<()> {
    let Err(errors) = request.validate() else {
        return Ok(());
    };
    let mut lines = Vec::new();
    collect_violations(&errors, "", &mut lines);
    Err(CliError::validation(format!(
        "review JSON does not satisfy the API's limits:\n{}",
        lines.join("\n")
    )))
}

/// 直しの要求を送る前に、API と同じ規則（[`UpdateFindingContentRequest`] の検証）で見る。
fn check_content_rules(request: &UpdateFindingContentRequest) -> Result<()> {
    let Err(errors) = request.validate() else {
        return Ok(());
    };
    let mut lines = Vec::new();
    collect_violations(&errors, "", &mut lines);
    // 欄をまたぐ規則（直す欄が無い・file と line の上限）は欄の名を持たないので、文だけを出す
    let lines: Vec<String> = lines
        .into_iter()
        .map(|line| line.replacen("  __all__: ", "  ", 1))
        .collect();
    Err(CliError::validation(format!(
        "the edit does not satisfy the API's limits:\n{}",
        lines.join("\n")
    )))
}

/// `findings[0].line` の形になるよう、入れ子とリストを辿ってパスを組み立てる。
fn collect_violations(errors: &ValidationErrors, prefix: &str, out: &mut Vec<String>) {
    for (field, kind) in errors.errors() {
        match kind {
            ValidationErrorsKind::Field(violations) => {
                for violation in violations {
                    out.push(format!("  {prefix}{field}: {}", describe(violation)));
                }
            }
            ValidationErrorsKind::Struct(nested) => {
                collect_violations(nested, &format!("{prefix}{field}."), out);
            }
            ValidationErrorsKind::List(entries) => {
                for (index, nested) in entries {
                    collect_violations(nested, &format!("{prefix}{field}[{index}]."), out);
                }
            }
        }
    }
}

fn describe(violation: &ValidationError) -> String {
    if let Some(message) = &violation.message {
        return message.to_string();
    }
    let mut described = violation.code.to_string();
    for key in ["min", "max", "equal"] {
        if let Some(value) = violation.params.get(key) {
            described.push_str(&format!(" {key}: {value}"));
        }
    }
    described
}

fn parse_finding(item: &Value, index: usize) -> Result<CreateFindingInput> {
    let where_ = format!("findings[{index}]");
    let Some(finding) = item.as_object() else {
        return Err(CliError::validation(format!("{where_} must be an object")));
    };
    reject_unknown_keys(finding, FINDING_KEYS, &where_)?;

    let severity = finding
        .get("severity")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<FindingSeverity>().ok())
        .ok_or_else(|| {
            CliError::validation(format!(
                "{where_}.severity must be one of {}",
                join(&FindingSeverity::iter().collect::<Vec<_>>())
            ))
        })?;

    let mut text = [("title", String::new()), ("body", String::new())];
    for (key, slot) in &mut text {
        let value = finding
            .get(*key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| CliError::validation(format!("{where_}.{key} is required")))?;
        *slot = value.to_string();
    }
    let [(_, title), (_, body)] = text;

    let file = match non_null(finding.get("file")) {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => {
            return Err(CliError::validation(format!(
                "{where_}.file must be a string"
            )));
        }
    };
    let line = match non_null(finding.get("line")) {
        None => None,
        Some(value) => Some(
            value
                .as_i64()
                .and_then(|value| i32::try_from(value).ok())
                .ok_or_else(|| CliError::validation(format!("{where_}.line must be an integer")))?,
        ),
    };

    Ok(CreateFindingInput {
        severity,
        title,
        body,
        file,
        line,
    })
}

/// 未指定と `null` を同じ「無い」として扱う（JSON の生成側で揺れやすいため）。
fn non_null(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

/// 人間向けの 1 行表示。`--json` のときは使わない。
fn format_finding(finding: &FindingResponse) -> String {
    let location = match (&finding.file, finding.line) {
        (Some(file), Some(line)) => format!(" {file}:{line}"),
        (Some(file), None) => format!(" {file}"),
        (None, _) => String::new(),
    };
    let mut line = format!(
        "{}\t{:<6}\t{:<8}\tR{}\t{}{}",
        finding.id,
        finding.severity.as_str().to_uppercase(),
        finding.state.as_str(),
        finding.round,
        finding.title,
        location,
    );
    if let Some(source) = finding.carried_from_finding_id {
        line.push_str(&format!("\tcarried from finding {source}"));
    }
    if let Some(edited_at) = finding.edited_at {
        line.push_str(&format!(
            "\tedited {}",
            edited_at.format("%Y-%m-%d %H:%M UTC")
        ));
    }
    line
}

fn format_round(round: &ReviewResponse) -> String {
    let mut line = format!(
        "R{}\t{}\t{}\t{} findings",
        round.round,
        &round.head_sha[..round.head_sha.len().min(12)],
        round.reviewer.username,
        round.finding_count
    );
    if let Some(actor) = &round.carried_by {
        if let Some(from) = &round.carried_from {
            line.push_str(&format!(
                "\tcarried from PR #{} R{} by {}",
                from.pr_number, from.round, actor.username
            ));
        } else {
            line.push_str(&format!(
                "\tcarried from deleted round by {}",
                actor.username
            ));
        }
    }
    line
}

/// 照合する HEAD。`--head` があればそれ、無ければ実行ディレクトリの HEAD。
///
/// GitHub へ取りに行かないのは、CI でも手元でも「いま検査している木」の SHA が
/// そこにあるからで、余計な依存と権限を増やさないため（仕様 §6）。
fn resolve_head(explicit: Option<&str>) -> Option<String> {
    // 比較は厳密一致なので、大文字で渡された SHA が別物にならないよう揃える
    if let Some(explicit) = explicit {
        let value = explicit.trim().to_lowercase();
        return (!value.is_empty()).then_some(value);
    }
    let output = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?.trim().to_lowercase();
    (!value.is_empty()).then_some(value)
}

/// マージ前ゲートとしての判定。通してよい理由が揃わなければ通さない。
fn gate_failure(
    summary: &ReviewSummaryResponse,
    head: Option<&str>,
    check_head: bool,
    allow_unlinked: bool,
) -> Option<String> {
    // 集計の視界は現在の連携先で決まる。連携が無いと視界が空になり、空のラウンド
    // 1 本で「レビュー済み・指摘なし」を作れてしまうので、確定しない集計は通さない
    if summary.repository.is_none() && !allow_unlinked {
        return Some(
            "this project has no GitHub integration, so the reviewed repository is unknown (pass --allow-unlinked to skip)"
                .to_string(),
        );
    }
    if summary.rounds == 0 {
        return Some("this pull request has not been reviewed yet (no rounds)".to_string());
    }
    if !summary.mergeable {
        return Some(format!(
            "{} high/medium finding(s) still unresolved",
            summary.blocking
        ));
    }
    if !check_head {
        return None;
    }
    let Some(head) = head else {
        return Some(
            "cannot determine the HEAD to compare (pass --head or --no-head-check)".to_string(),
        );
    };
    let reviewed = summary.latest_head_sha.as_deref();
    if reviewed.map(str::to_lowercase).as_deref() != Some(head) {
        return Some(format!(
            "reviewed {} but HEAD is {head}; re-review is needed",
            reviewed.unwrap_or("(none)")
        ));
    }
    None
}

fn format_summary(summary: &ReviewSummaryResponse, failure: Option<&str>) -> String {
    let verdict = match failure {
        Some(reason) => format!("blocked ({reason})"),
        None => "mergeable".to_string(),
    };
    let mut lines = vec![format!(
        "PR #{}\trounds: R{}\t{verdict}",
        summary.pr_number, summary.rounds
    )];
    for entry in &summary.counts {
        lines.push(format!(
            "  {}\t{}\t{}",
            entry.severity.as_str(),
            entry.state.as_str(),
            entry.count
        ));
    }
    lines.join("\n")
}

/// 綴りを 1 か所（entity の `as_str`）から取るための橋渡し。
trait Spelled {
    fn spelling(&self) -> &'static str;
}

impl Spelled for FindingSeverity {
    fn spelling(&self) -> &'static str {
        self.as_str()
    }
}

impl Spelled for FindingState {
    fn spelling(&self) -> &'static str {
        self.as_str()
    }
}

impl Spelled for ReviewedPrState {
    fn spelling(&self) -> &'static str {
        self.as_str()
    }
}

fn join<T: Spelled>(values: &[T]) -> String {
    values
        .iter()
        .map(Spelled::spelling)
        .collect::<Vec<_>>()
        .join(", ")
}

/// 匿名の `review pull-requests` 用。プロジェクト内 API が受け取らない絞り込みを CLI 側で行う。
fn filter_reviewed_pull_requests(
    rows: Vec<ReviewedPullRequest>,
    state: Option<&str>,
    unresolved: Option<bool>,
    author: Option<&str>,
) -> Vec<ReviewedPullRequest> {
    let states: Option<Vec<&str>> = state.map(|raw| raw.split(',').collect());
    let author = author.map(str::trim).filter(|a| !a.is_empty());
    rows.into_iter()
        .filter(|pr| {
            states.as_ref().is_none_or(|states| {
                let pr_state = pr.state.to_string();
                states.iter().any(|state| *state == pr_state)
            }) && unresolved.is_none_or(|u| u == (pr.unresolved > 0))
                && author.is_none_or(|author| {
                    pr.pr_author
                        .as_deref()
                        .is_some_and(|actual| actual.eq_ignore_ascii_case(author))
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use payload::reviews::SeverityStateCount;
    use serde_json::json;

    /// 40 桁の小文字 16 進（SHA-1）。ゲートが厳密一致で比べるので、短縮 SHA は投入時に弾かれる。
    const HEAD_SHA: &str = "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e";

    fn valid_round() -> Value {
        json!({
            "pr": 618,
            "head_sha": HEAD_SHA,
            "summary": "総評",
            "findings": [{
                "severity": "medium",
                "title": "セレクタが複数一致する",
                "body": "説明文にも一致するため",
                "file": "src/App.vue",
                "line": 42,
            }],
        })
    }

    #[test]
    fn carried_findings_show_the_source() {
        let mut copied = finding(None, None);
        let source = uuid::Uuid::new_v4();
        copied.carried_from_finding_id = Some(source);
        assert!(format_finding(&copied).contains(&format!("carried from finding {source}")));
        assert!(!format_finding(&finding(None, None)).contains("carried from"));
    }

    #[test]
    fn turns_a_valid_round_into_the_api_request() {
        let payload = parse_submit_payload(&valid_round(), None).unwrap();

        assert_eq!(payload.pr_number, 618);
        assert_eq!(payload.head_sha, HEAD_SHA);
        assert_eq!(payload.summary, "総評");
        assert_eq!(payload.findings.len(), 1);
        assert_eq!(payload.findings[0].severity, FindingSeverity::Medium);
        assert_eq!(payload.findings[0].file.as_deref(), Some("src/App.vue"));
        assert_eq!(payload.findings[0].line, Some(42));
    }

    /// SHA-256 の repo の 64 桁も受ける。前後の空白（`git rev-parse` の改行など）は落とす
    #[test]
    fn accepts_a_sha_256_head_sha_and_trims_it() {
        let sha256 = HEAD_SHA.repeat(2)[..64].to_string();
        for raw in [
            sha256.clone(),
            format!("{sha256}\n"),
            format!("{HEAD_SHA}\n"),
        ] {
            let payload = parse_submit_payload(&json!({ "pr": 1, "head_sha": raw }), None)
                .unwrap_or_else(|err| panic!("{raw:?}: {}", err.message));
            assert_eq!(payload.head_sha, raw.trim(), "{raw:?}");
        }
    }

    #[test]
    fn accepts_a_round_with_no_findings_and_no_summary() {
        // 「指摘なし」の記録も 1 ラウンドとして正当
        let payload =
            parse_submit_payload(&json!({ "pr": 1, "head_sha": HEAD_SHA }), None).unwrap();
        assert!(payload.findings.is_empty());
        assert_eq!(payload.summary, "");
    }

    /// `findings` は省けるので、綴りを誤ったキーを捨てると「指摘なし」のラウンドになる
    #[test]
    fn rejects_a_misspelled_findings_key() {
        for key in ["finding", "Findings", "issues", "comments"] {
            let mut round = valid_round();
            let record = round.as_object_mut().unwrap();
            let findings = record.remove("findings").unwrap();
            record.insert(key.into(), findings);
            let err = parse_submit_payload(&round, None).unwrap_err();
            assert_eq!(err.exit_code, 2, "{key}");
            assert!(err.message.contains(&format!("`{key}`")), "{}", err.message);
            assert!(
                err.message
                    .contains("allowed keys: pr, pr_number, head_sha, summary, findings"),
                "{}",
                err.message
            );
        }
    }

    #[test]
    fn rejects_unknown_finding_keys_with_their_position() {
        let mut round = valid_round();
        let finding = round["findings"][0].as_object_mut().unwrap();
        finding.remove("file");
        finding.remove("line");
        finding.insert("path".into(), json!("src/App.vue"));
        finding.insert("start_line".into(), json!(42));
        let err = parse_submit_payload(&round, None).unwrap_err();
        assert_eq!(err.exit_code, 2);
        for part in [
            "`findings[0].path`",
            "`findings[0].start_line`",
            "allowed keys: severity, title, body, file, line",
        ] {
            assert!(err.message.contains(part), "{part}: {}", err.message);
        }

        let mut round = valid_round();
        let good = round["findings"][0].clone();
        let mut bad = good.clone();
        bad.as_object_mut()
            .unwrap()
            .insert("path".into(), Value::Null);
        round["findings"] = json!([good, bad]);
        let err = parse_submit_payload(&round, None).unwrap_err();
        assert!(
            err.message.contains("`findings[1].path`"),
            "{}",
            err.message
        );
    }

    #[test]
    fn accepts_an_empty_findings_array() {
        let payload = parse_submit_payload(
            &json!({ "pr": 1, "head_sha": HEAD_SHA, "findings": [] }),
            None,
        )
        .unwrap();
        assert!(payload.findings.is_empty());
    }

    #[test]
    fn lets_the_pr_option_override_the_json() {
        assert_eq!(
            parse_submit_payload(&valid_round(), Some(999))
                .unwrap()
                .pr_number,
            999
        );
    }

    #[test]
    fn reads_pr_number_as_an_alias_of_pr() {
        let payload =
            parse_submit_payload(&json!({ "pr_number": 7, "head_sha": HEAD_SHA }), None).unwrap();
        assert_eq!(payload.pr_number, 7);
    }

    /// ゲートは head_sha を厳密一致で比べる。`git log --oneline` が見せるのは短縮 SHA
    /// なので書き間違えやすく、通してしまうとそのラウンドは指摘を全部解消しても
    /// 抜けられない（「同じ commit に見えるのに再レビューが要る」と出る）。
    #[test]
    fn rejects_a_head_sha_that_is_not_40_or_64_lowercase_hex_digits() {
        let digits = |len: usize| HEAD_SHA.repeat(2)[..len].to_string();
        let mut cases: Vec<String> = [
            "60cdd77",                                   // 短縮 SHA
            "60CDD7795F94FA4E4148CE996C2EFB4C363E3F5E",  // 大文字
            "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e0", // 41 桁
            "zzcdd7795f94fa4e4148ce996c2efb4c363e3f5e",  // 16 進でない文字
        ]
        .iter()
        .map(|sha| sha.to_string())
        .collect();
        // SHA-1 と SHA-256 の桁数の前後
        cases.extend([39, 41, 63, 65].map(digits));
        cases.push(digits(64).to_uppercase());
        // 二つの SHA が改行で区切られたものは、前後の空白を落としても一つの SHA ではない
        cases.push(format!("{HEAD_SHA}\n{HEAD_SHA}"));
        for sha in cases {
            let err = parse_submit_payload(&json!({ "pr": 1, "head_sha": sha }), None).unwrap_err();
            assert!(
                err.message
                    .contains("must be the full commit SHA (40 or 64 lowercase hex characters)"),
                "{sha}: {}",
                err.message
            );
            assert_eq!(err.exit_code, 2, "{sha}");
        }
    }

    #[test]
    fn rejects_a_round_missing_its_required_fields() {
        let cases: [(Value, &str); 6] = [
            (json!({ "head_sha": HEAD_SHA }), "positive integer `pr`"),
            (
                json!({ "pr": 0, "head_sha": HEAD_SHA }),
                "positive integer `pr`",
            ),
            (
                json!({ "pr": 1.5, "head_sha": HEAD_SHA }),
                "positive integer `pr`",
            ),
            (json!({ "pr": 1 }), "`head_sha`"),
            (json!({ "pr": 1, "head_sha": "   " }), "`head_sha`"),
            (
                json!({ "pr": 1, "head_sha": HEAD_SHA, "findings": {} }),
                "`findings` must be an array",
            ),
        ];
        for (input, expected) in cases {
            let err = parse_submit_payload(&input, None).unwrap_err();
            assert!(err.message.contains(expected), "{input}: {}", err.message);
            assert_eq!(err.exit_code, 2, "{input}");
        }
    }

    #[test]
    fn points_at_the_offending_finding_by_index() {
        let cases: [(Value, &str); 5] = [
            (
                json!({ "severity": "critical", "title": "t", "body": "b" }),
                "severity must be one of",
            ),
            (
                json!({ "severity": "high", "title": "", "body": "b" }),
                "title is required",
            ),
            (
                json!({ "severity": "high", "title": "t" }),
                "body is required",
            ),
            (
                json!({ "severity": "high", "title": "t", "body": "b", "line": 1.5 }),
                "line must be an integer",
            ),
            (
                json!({ "severity": "high", "title": "t", "body": "b", "file": 7 }),
                "file must be a string",
            ),
        ];
        for (finding, expected) in cases {
            let input = json!({ "pr": 1, "head_sha": HEAD_SHA, "findings": [finding] });
            let err = parse_submit_payload(&input, None).unwrap_err();
            assert!(err.message.contains(expected), "{}", err.message);
            // どの指摘が悪いのか分かるように添字を出す
            assert!(err.message.contains("findings[0]"), "{}", err.message);
        }
    }

    #[test]
    fn treats_null_findings_and_null_locations_as_absent() {
        let payload = parse_submit_payload(
            &json!({
                "pr": 1,
                "head_sha": HEAD_SHA,
                "findings": null,
            }),
            None,
        )
        .unwrap();
        assert!(payload.findings.is_empty());

        let payload = parse_submit_payload(
            &json!({
                "pr": 1,
                "head_sha": HEAD_SHA,
                "findings": [{ "severity": "nit", "title": "t", "body": "b", "file": null, "line": null }],
            }),
            None,
        )
        .unwrap();
        assert_eq!(payload.findings[0].file, None);
        assert_eq!(payload.findings[0].line, None);
    }

    /// backend の上限・範囲を送信前に見る。
    ///
    /// 型と綴りだけを借りて規則を走らせないと、200 件超や `line: 0` はサーバーの
    /// 400 でしか分からず、どの指摘が悪いのかを CLI から辿れない。
    #[test]
    fn rejects_values_that_break_the_apis_limits_and_names_the_offending_finding() {
        let cases: [(Value, &str); 4] = [
            (
                json!({ "severity": "high", "title": "t", "body": "b", "line": 0 }),
                "findings[0].line",
            ),
            (
                json!({ "severity": "high", "title": "t", "body": "b", "line": -3 }),
                "findings[0].line",
            ),
            (
                json!({ "severity": "high", "title": "x".repeat(201), "body": "b" }),
                "findings[0].title",
            ),
            (
                json!({ "severity": "high", "title": "t", "body": "b", "file": "f".repeat(1001) }),
                "findings[0].file",
            ),
        ];
        for (finding, expected) in cases {
            let input = json!({ "pr": 1, "head_sha": HEAD_SHA, "findings": [finding] });
            let err = parse_submit_payload(&input, None).unwrap_err();
            assert!(err.message.contains(expected), "{}", err.message);
            assert_eq!(err.exit_code, 2);
        }
    }

    /// 1 ラウンドの指摘は 200 件まで。境界ちょうどは
    /// `accepts_values_that_sit_exactly_on_the_limits` が通す。
    #[test]
    fn rejects_a_round_that_exceeds_the_findings_limit() {
        let round = json!({
            "pr": 1,
            "head_sha": HEAD_SHA,
            "findings": vec![json!({ "severity": "nit", "title": "t", "body": "b" }); 201],
        });

        let err = parse_submit_payload(&round, None).unwrap_err();
        assert!(err.message.contains("findings"), "{}", err.message);
        assert_eq!(err.exit_code, 2);
    }

    #[test]
    fn rejects_a_summary_longer_than_the_api_accepts() {
        let input = json!({
            "pr": 1,
            "head_sha": HEAD_SHA,
            "summary": "あ".repeat(20001),
        });
        let err = parse_submit_payload(&input, None).unwrap_err();
        assert!(err.message.contains("summary"), "{}", err.message);
        assert_eq!(err.exit_code, 2);
    }

    #[test]
    fn accepts_values_that_sit_exactly_on_the_limits() {
        let input = json!({
            "pr": 1,
            "head_sha": HEAD_SHA,
            "summary": "あ".repeat(20000),
            "findings": vec![json!({
                "severity": "high",
                "title": "x".repeat(200),
                "body": "b",
                "file": "f".repeat(1000),
                "line": 1,
            }); 200],
        });
        assert!(parse_submit_payload(&input, None).is_ok());
    }

    #[test]
    fn rejects_input_that_is_not_an_object() {
        for input in [json!([]), json!(null), json!("round")] {
            assert!(
                parse_submit_payload(&input, None)
                    .unwrap_err()
                    .message
                    .contains("must be an object")
            );
        }
    }

    #[test]
    fn rejects_a_non_string_summary_but_accepts_an_absent_one() {
        let err = parse_submit_payload(
            &json!({ "pr": 1, "head_sha": HEAD_SHA, "summary": 7 }),
            None,
        )
        .unwrap_err();
        assert!(
            err.message.contains("`summary` must be a string"),
            "{}",
            err.message
        );
    }

    #[test]
    fn rejects_a_pr_option_that_is_not_a_positive_integer() {
        for raw in ["abc", "0", "-3", "1.5", ""] {
            let err = parse_pr_number(raw).unwrap_err();
            assert!(
                err.message.contains("--pr must be a positive integer"),
                "{raw}"
            );
            assert_eq!(err.exit_code, 2, "{raw}");
        }
        assert_eq!(parse_pr_number("618").unwrap(), 618);
    }

    #[test]
    fn rejects_misspelled_filters_before_sending_them() {
        let states: Vec<FindingState> = FindingState::iter().collect();
        let severities: Vec<FindingSeverity> = FindingSeverity::iter().collect();

        let err = validate_csv(Some("closed"), &states, "state").unwrap_err();
        assert!(
            err.message.starts_with("unknown state: closed"),
            "{}",
            err.message
        );
        assert_eq!(err.exit_code, 2);

        let err = validate_csv(Some("critical"), &severities, "severity").unwrap_err();
        assert!(
            err.message.starts_with("unknown severity: critical"),
            "{}",
            err.message
        );

        assert_eq!(
            validate_csv(Some("open, fixed"), &states, "state")
                .unwrap()
                .as_deref(),
            Some("open,fixed")
        );
        assert_eq!(validate_csv(None, &states, "state").unwrap(), None);
        // 区切りだけの入力は絞り込み無しと同じ
        assert_eq!(validate_csv(Some(" , "), &states, "state").unwrap(), None);
    }

    #[test]
    fn accepts_owner_name_and_the_empty_repository_but_nothing_else() {
        // 一段のホスト（未指定・github・forgejo）は今までどおり owner/name だけ
        for host in [None, Some("github"), Some("forgejo")] {
            assert_eq!(
                validate_repo(Some("acme/old"), host).unwrap().as_deref(),
                Some("acme/old"),
                "{host:?}"
            );
            // 連携を張る前に溜めたラウンドは空文字で指す。未指定に丸めると到達手段が無くなる
            assert_eq!(validate_repo(Some(""), host).unwrap().as_deref(), Some(""));
            assert_eq!(validate_repo(None, host).unwrap(), None);

            for value in ["acme", "acme/", "/old", "acme/old/extra", "acme//old"] {
                let err = validate_repo(Some(value), host).unwrap_err();
                assert!(
                    err.message.starts_with("--repo must be owner/name"),
                    "{value} {host:?}"
                );
                assert_eq!(err.exit_code, 2, "{value}");
            }
        }
    }

    #[test]
    fn gitlab_host_accepts_a_nested_namespace() {
        let gitlab = Some("gitlab");
        for value in ["group/app", "group/sub/app", "Group/Sub/App"] {
            assert_eq!(
                validate_repo(Some(value), gitlab).unwrap().as_deref(),
                Some(value)
            );
        }
        for value in [
            "app",
            "group/",
            "/app",
            "group//app",
            "group/../app",
            "group/s b/app",
        ] {
            let err = validate_repo(Some(value), gitlab).unwrap_err();
            assert!(
                err.message.starts_with("--repo must be owner/name"),
                "{value}"
            );
        }
        // --from-repo は --from-host で形が決まる
        assert_eq!(
            validate_repo_flag("--from-repo", Some("group/sub/app"), gitlab)
                .unwrap()
                .as_deref(),
            Some("group/sub/app")
        );
        let err = validate_repo_flag("--from-repo", Some("group/sub/app"), None).unwrap_err();
        assert!(err.message.starts_with("--from-repo must be owner/name"));
    }

    fn summary(
        rounds: i32,
        blocking: u64,
        repository: Option<&str>,
        mergeable: bool,
    ) -> ReviewSummaryResponse {
        ReviewSummaryResponse {
            pr_number: 618,
            rounds,
            counts: vec![],
            blocking,
            latest_head_sha: (rounds > 0).then(|| HEAD_SHA.to_string()),
            cached_pr_head_sha: None,
            pr_head_checked_at: None,
            owner_override_rejections: 0,
            repository: repository.map(str::to_string),
            mergeable,
            // CLI は gate を見ない（権威のゲートは gate_failure）。形だけ合わせる
            gate: payload::reviews::ReviewGate::StaleUnknown.into(),
        }
    }

    #[test]
    fn passes_only_a_reviewed_clean_and_current_pull_request() {
        let clean = summary(1, 0, Some("acme/app"), true);
        assert_eq!(gate_failure(&clean, Some(HEAD_SHA), true, false), None);
    }

    #[test]
    fn blocks_a_pull_request_with_unresolved_high_or_medium_findings() {
        let blocked = summary(2, 1, Some("acme/app"), false);
        let reason = gate_failure(&blocked, Some(HEAD_SHA), true, false).unwrap();
        assert_eq!(reason, "1 high/medium finding(s) still unresolved");
    }

    #[test]
    fn blocks_a_pull_request_that_has_never_been_reviewed() {
        // 未レビューと「指摘なし」は違う。件数だけで判定すると素通りする
        let unreviewed = summary(0, 0, Some("acme/app"), false);
        let reason = gate_failure(&unreviewed, Some(HEAD_SHA), true, false).unwrap();
        assert!(reason.contains("has not been reviewed yet"), "{reason}");
    }

    #[test]
    fn blocks_a_project_without_a_github_integration_unless_it_is_waived() {
        // 連携を外すと集計の視界が空になり、空のラウンド 1 本で「可」を作れてしまう
        let unlinked = summary(1, 0, None, true);
        assert!(gate_failure(&unlinked, Some(HEAD_SHA), true, false).is_some());
        assert_eq!(gate_failure(&unlinked, Some(HEAD_SHA), true, true), None);
    }

    #[test]
    fn blocks_a_pull_request_that_gained_commits_after_the_review() {
        let clean = summary(1, 0, Some("acme/app"), true);
        let stale = gate_failure(
            &clean,
            Some("0000000000000000000000000000000000000000"),
            true,
            false,
        );
        assert!(stale.unwrap().contains("re-review is needed"));

        // --no-head-check なら鮮度を見ない（明示的に外したときだけ）
        assert_eq!(gate_failure(&clean, None, false, false), None);
    }

    #[test]
    fn blocks_when_the_head_to_compare_cannot_be_determined() {
        let clean = summary(1, 0, Some("acme/app"), true);
        let reason = gate_failure(&clean, None, true, false).unwrap();
        assert!(reason.contains("cannot determine the HEAD"), "{reason}");
    }

    #[test]
    fn compares_the_reviewed_head_case_insensitively() {
        let clean = summary(1, 0, Some("acme/app"), true);
        // resolve_head が小文字へ揃えるので、集計側が大文字でも同じ commit と読む
        assert_eq!(
            resolve_head(Some(&HEAD_SHA.to_uppercase())).as_deref(),
            Some(HEAD_SHA)
        );
        assert_eq!(gate_failure(&clean, Some(HEAD_SHA), true, false), None);
    }

    #[test]
    fn reports_no_reviewed_commit_when_the_summary_has_none() {
        let mut clean = summary(1, 0, Some("acme/app"), true);
        clean.latest_head_sha = None;
        let reason = gate_failure(&clean, Some(HEAD_SHA), true, false).unwrap();
        assert!(
            reason.starts_with("reviewed (none) but HEAD is"),
            "{reason}"
        );
    }

    #[test]
    fn renders_the_verdict_and_the_severity_breakdown() {
        let mut blocked = summary(2, 1, Some("acme/app"), false);
        blocked.counts = vec![SeverityStateCount {
            severity: FindingSeverity::High.into(),
            state: FindingState::Open.into(),
            count: 1,
        }];
        let rendered = format_summary(&blocked, Some("1 high/medium finding(s) still unresolved"));

        assert_eq!(
            rendered,
            "PR #618\trounds: R2\tblocked (1 high/medium finding(s) still unresolved)\n  high\topen\t1"
        );
        assert_eq!(
            format_summary(&summary(1, 0, Some("a/b"), true), None),
            "PR #618\trounds: R1\tmergeable"
        );
    }

    fn finding(file: Option<&str>, line: Option<i32>) -> FindingResponse {
        FindingResponse {
            id: uuid::Uuid::nil(),
            review_id: uuid::Uuid::nil(),
            pr_number: 618,
            round: 2,
            severity: FindingSeverity::Medium.into(),
            title: "セレクタが複数一致する".into(),
            body: "…".into(),
            file: file.map(str::to_string),
            line,
            state: FindingState::Open.into(),
            deferred_task_id: None,
            fixed_by: None,
            carried_from_finding_id: None,
            created_at: Utc.timestamp_opt(0, 0).unwrap(),
            updated_at: Utc.timestamp_opt(0, 0).unwrap(),
            edited_at: None,
            transitions: vec![],
            available_actions: vec![],
        }
    }

    /// 直した指摘は一行の末尾に直した時刻を添える（TASK-577）。直していなければ何も足さない。
    #[test]
    fn renders_when_a_finding_was_edited() {
        let plain = format_finding(&finding(Some("src/App.vue"), Some(42)));
        assert!(!plain.contains("edited"), "{plain}");

        let mut edited = finding(Some("src/App.vue"), Some(42));
        edited.edited_at = Some(Utc.timestamp_opt(1_795_000_000, 0).unwrap());
        let line = format_finding(&edited);
        assert!(line.ends_with("\tedited 2026-11-18 11:06 UTC"), "{line}");
    }

    #[test]
    fn renders_a_finding_with_and_without_a_location() {
        let with_line = format_finding(&finding(Some("src/App.vue"), Some(42)));
        assert!(
            with_line.ends_with("R2\tセレクタが複数一致する src/App.vue:42"),
            "{with_line}"
        );

        let file_only = format_finding(&finding(Some("src/App.vue"), None));
        assert!(file_only.ends_with("src/App.vue"), "{file_only}");

        let no_location = format_finding(&finding(None, Some(42)));
        assert!(
            no_location.ends_with("セレクタが複数一致する"),
            "{no_location}"
        );
        assert!(no_location.contains("MEDIUM"), "{no_location}");
    }

    #[test]
    fn rejects_an_unknown_state_for_resolve() {
        let err = parse_state("done").unwrap_err();
        assert!(
            err.message.starts_with("unknown state: done"),
            "{}",
            err.message
        );
        assert_eq!(err.exit_code, 2);
        assert_eq!(parse_state("deferred").unwrap(), FindingState::Deferred);
        assert_eq!(
            parse_state("help_wanted").unwrap(),
            FindingState::HelpWanted
        );
    }

    #[test]
    fn spells_every_severity_and_state_the_way_the_api_does() {
        // 綴りの一覧は entity から取る。CLI 側に写しを作ると、変種が増えたときに黙ってずれる
        assert_eq!(
            join(&FindingSeverity::iter().collect::<Vec<_>>()),
            "high, medium, low, nit"
        );
        assert_eq!(
            join(&FindingState::iter().collect::<Vec<_>>()),
            "open, fixing, help_wanted, fixed, verified, deferred, rejected"
        );
    }
}

#[cfg(test)]
mod reviewed_pull_request_filter_tests {
    use super::*;
    use entity::forge_pull_requests::PullRequestState;

    fn pr(
        number: i32,
        state: PullRequestState,
        unresolved: u64,
        author: Option<&str>,
    ) -> ReviewedPullRequest {
        ReviewedPullRequest {
            pr_number: number,
            rounds: 1,
            pr_title: None,
            pr_author: author.map(str::to_owned),
            unresolved,
            blocking: 0,
            blocking_fixed: 0,
            unresolved_fixed: 0,
            repository: None,
            host: None,
            host_url: None,
            html_url: None,
            last_reviewed_at: None,
            state: state.into(),
            merged_at: None,
            merge_effects_processed_at: None,
            pull_request_id: None,
        }
    }

    #[test]
    fn filters_by_state_unresolved_and_author_case_insensitively() {
        let rows = vec![
            pr(1, PullRequestState::Open, 2, Some("Alice")),
            pr(2, PullRequestState::Merged, 0, Some("Alice")),
            pr(3, PullRequestState::Open, 0, Some("Bob")),
            pr(4, PullRequestState::Closed, 1, None),
        ];
        let filtered =
            filter_reviewed_pull_requests(rows.clone(), Some("open"), Some(true), Some("alice"));
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].pr_number, 1);
        let merged = filter_reviewed_pull_requests(rows.clone(), Some("merged,closed"), None, None);
        assert_eq!(
            merged.iter().map(|p| p.pr_number).collect::<Vec<_>>(),
            vec![2, 4]
        );
        let resolved = filter_reviewed_pull_requests(rows, None, Some(false), None);
        assert_eq!(
            resolved.iter().map(|p| p.pr_number).collect::<Vec<_>>(),
            vec![2, 3]
        );
    }
}

#[cfg(test)]
mod carried_round_tests {
    use super::*;
    #[test]
    fn labels_carried_rounds() {
        let mut round: ReviewResponse = serde_json::from_value(serde_json::json!({
            "id": uuid::Uuid::nil(), "project_id": uuid::Uuid::nil(), "pr_number": 2,
            "round": 1, "head_sha": "abc", "summary": "", "finding_count": 1,
            "created_at": "2026-01-01T00:00:00Z", "reviewer_left_tenant": false,
            "reviewer": {"id": uuid::Uuid::nil(), "username": "reviewer", "avatar_url": null},
            "carried_by": {"id": uuid::Uuid::nil(), "username": "dev", "avatar_url": null},
            "carried_from": {"review_id": uuid::Uuid::nil(), "pr_number": 790, "round": 3, "repository": null}
        })).unwrap();
        assert!(format_round(&round).contains("carried from PR #790 R3 by dev"));
        round.carried_from = None;
        assert!(format_round(&round).contains("carried from deleted round by dev"));
        round.carried_by = None;
        assert_eq!(format_round(&round), "R1\tabc\treviewer\t1 findings");
    }
}
