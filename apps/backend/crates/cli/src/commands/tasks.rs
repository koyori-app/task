//! タスク。

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use entity::tasks::TaskPriority;
use payload::forge::{LinkTaskPullRequestRequest, TaskForgePullRequest, TaskForgeResponse};
use payload::projects::ProjectResponse;
use payload::statuses::ProjectStatusResponse;
use payload::task_comments::{CommentListResponse, CreateCommentRequest, TaskCommentResponse};
use payload::task_extensions::SearchTasksResponse;
use payload::tasks::{
    AddRelationRequest, AssigneeInput, BulkCreateTasksRequest, BulkCreateTasksResponse,
    CreateTaskRequest, RelationEntry, TaskDetailResponse, TaskListResponse, TaskRelationResponse,
    TaskRelationsResponse, TaskResponse, UpdateTaskRequest, Visibility,
};
use sea_orm::ActiveEnum;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use crate::Context;
use crate::api::{ApiClient, WebLocation};
use crate::cli::{TaskClearArgs, TaskFieldArgs, TaskPrCommand, TaskRelationsCommand, TasksCommand};
use crate::commands::projects::single_line;
use crate::error::{CliError, Result};
use crate::output::{OutputOptions, print};
use crate::resolve::lookup_user_ids;
use crate::resolve::{
    TaskRef, default_status_id, find_done_status_id, list_labels, list_milestones, list_sprints,
    list_statuses, list_task_types, parse_task_ref, pick_default_status, pick_label_id,
    pick_milestone_id, pick_sprint_id, pick_status_by_name, pick_task_type_id, resolve_label_id,
    resolve_milestone_id, resolve_project, resolve_sprint_id, resolve_status_id,
    resolve_task_type_id, resolve_user_id,
};

/// タスクの担当者に付く役割。API は自由文字列だが、画面と統合テストはこの綴りを使う。
const ASSIGNEE_ROLE: &str = "assignee";

/// サーバー側の上限。`list_tasks` は超過分を黙って 200 に丸めるので、CLI では手前で断る。
const MAX_LIST_LIMIT: u64 = 200;
/// `search_tasks` の上限。こちらも超過は黙って丸められる。
const MAX_SEARCH_LIMIT: u64 = 100;
use crate::text_input::{read_stdin, resolve_body};

/// `--json <項目>` で選べる、一覧の項目の名前。CLI が足す 3 つ（`key`・`url`・`status`）に、
/// `TaskResponse` の直列化の順を続ける。型が増減したら下のテストが落ちる。
const TASK_LIST_FIELDS: [&str; 32] = [
    "key",
    "url",
    "status",
    "id",
    "project_id",
    "seq_id",
    "title",
    "description",
    "status_id",
    "priority",
    "progress_pct",
    "parent_task_id",
    "milestone_id",
    "sprint_id",
    "soft_deadline",
    "hard_deadline",
    "planned_start_on",
    "require_all_assignees_done",
    "members_only",
    "estimated_minutes",
    "is_archived",
    "created_by",
    "created_via",
    "assignees",
    "labels",
    "task_type",
    "blockers",
    "blocking_count",
    "created_at",
    "updated_at",
    "completed_at",
    "deleted_at",
];

pub async fn run(
    context: &Context,
    command: TasksCommand,
    output: OutputOptions,
    json_fields: Option<Vec<String>>,
) -> Result<i32> {
    match command {
        TasksCommand::List {
            project,
            priority,
            status,
            label,
            task_type,
            assignee,
            unassigned,
            milestone,
            sprint,
            parent,
            planned_start_from,
            planned_start_to,
            archived,
            sort,
            limit,
            page,
        } => {
            // 一覧の絞り込みはクエリ文字列で受ける（`priority=medium`）。値の綴りは
            // 作成・更新の本文と同じなので、ここでも送信前に確かめる
            let priority = priority.as_deref().map(parse_priority).transpose()?;
            let sort = sort.as_deref().map(parse_sort).transpose()?;
            let limit = check_limit(limit, MAX_LIST_LIMIT)?;
            let offset = offset_for(page, limit)?;
            if let Some(fields) = &json_fields {
                check_list_fields(fields)?;
            }

            let project = context.project(project)?;

            let api = &context.connect_read_project().await?;
            if api.is_anonymous() && (task_type.is_some() || assignee.is_some()) {
                return Err(CliError::validation(
                    "--type and --assignee filters need authentication (they resolve names through project-only APIs)",
                ));
            }
            let project = resolve_project(api, &project).await?;
            // 状態の一覧は 1 回だけ取る。`--status` の名前の解決と、表と `status` 項目の表示に使う
            let wants_status = json_fields
                .as_ref()
                .is_some_and(|fields| fields.iter().any(|field| field == "status"));
            let statuses = if status.is_some() || !output.json || wants_status {
                Some(list_statuses(api, project.id).await?)
            } else {
                None
            };

            let mut query: Vec<(&str, String)> = vec![
                ("limit", limit.to_string()),
                ("offset", offset.to_string()),
                ("is_archived", archived.to_string()),
            ];
            if let Some(priority) = priority {
                query.push(("priority", priority.to_value()));
            }
            if let Some(sort) = sort {
                query.push(("sort", sort.to_string()));
            }
            if let (Some(name), Some(statuses)) = (&status, &statuses) {
                let id = pick_status_by_name(statuses, name)?;
                query.push(("status_id", id.to_string()));
            }
            if let Some(name) = &label {
                let id = resolve_label_id(api, project.id, name).await?;
                query.push(("label_id", id.to_string()));
            }
            if let Some(name) = &task_type {
                let id = resolve_task_type_id(api, project.id, name).await?;
                query.push(("task_type_id", id.to_string()));
            }
            if let Some(name) = &assignee {
                let id = resolve_user_id(api, project.id, name).await?;
                query.push(("assignee_id", id.to_string()));
            }
            if unassigned {
                query.push(("unassigned", "true".to_string()));
            }
            if let Some(name) = &milestone {
                let id = resolve_milestone_id(api, project.id, name).await?;
                query.push(("milestone_id", id.to_string()));
            }
            if let Some(name) = &sprint {
                let id = resolve_sprint_id(api, project.id, name).await?;
                query.push(("sprint_id", id.to_string()));
            }
            if let Some(reference) = &parent {
                // 親は `KEY-N` でも指せるようにする。API は UUID を要求するので、
                // 詳細を 1 度引いて ID に直す
                let id = resolve_task_id(api, &project, reference).await?;
                query.push(("parent_task_id", id.to_string()));
            }
            if let Some(date) = planned_start_from {
                query.push(("planned_start_from", date.to_string()));
            }
            if let Some(date) = planned_start_to {
                query.push(("planned_start_to", date.to_string()));
            }

            let tasks: TaskListResponse = api
                .get(&borrow(&tasks_path(api, project.id)), &query)
                .await?;
            let tasks = tasks_for_display(tasks);
            let statuses = statuses.unwrap_or_default();
            match (&json_fields, output.json) {
                (_, false) => print_listing(&project, &tasks, &statuses, page),
                // 項目なしの `--json` は今の出力に `key` を足すだけ（スキルが読む項目は変えない）
                (None, true) => print(&listing_with_keys(&project, &tasks), output),
                (Some(fields), true) => {
                    let web = if fields.iter().any(|field| field == "url") {
                        web_location_for_output(api).await
                    } else {
                        None
                    };
                    print(
                        &picked_listing(&project, &tasks, fields, &statuses, web.as_ref()),
                        output,
                    );
                }
            }
        }
        TasksCommand::Search {
            query,
            project,
            limit,
            page,
        } => {
            let text = query.trim().to_string();
            if text.is_empty() {
                // 空で投げると API が 400 を返すだけなので、手前で理由を出す
                return Err(CliError::validation("Search query is required"));
            }
            let limit = check_limit(limit, MAX_SEARCH_LIMIT)?;
            let offset = offset_for(page, limit)?;

            let project = context.project(project)?;

            let api = &context.connect_read_project().await?;
            let project = resolve_project(api, &project).await?;
            let mut segments = tasks_path(api, project.id);
            segments.push("search".into());
            let hits: SearchTasksResponse = api
                .get(
                    &borrow(&segments),
                    &[
                        ("q", text),
                        ("limit", limit.to_string()),
                        ("offset", offset.to_string()),
                    ],
                )
                .await?;
            if output.json {
                print(&hits, output);
            } else {
                print_hits(&project, &hits, page, limit);
            }
        }
        TasksCommand::Create {
            project,
            title,
            description,
            description_file,
            priority,
            status,
            fields,
            members_only,
        } => {
            let priority = priority.as_deref().map(parse_priority).transpose()?;
            // 本文の読み取りは API を叩く前に済ませる（ファイルが無いときに
            // タスクを作ってから落ちるのを避ける）
            let description = resolve_body(description, description_file, "description")?;
            check_description_not_empty(
                description.as_deref(),
                "Omit --description / --description-file to create a task without one.",
            )?;
            let project = context.project(project)?;
            let api = &context.connect().await?;
            let project = resolve_project(api, &project).await?;
            let status_id = match status {
                Some(status) => resolve_status_id(api, project.id, &status).await?,
                // 作成 API は status_id を必須で受ける。省略時に送らないと必ず 400 になる
                None => default_status_id(api, project.id).await?,
            };
            // 作成には「今あるものへの差分」が無いので、add/remove は受け付けない
            if !fields.add_labels.is_empty() || !fields.remove_labels.is_empty() {
                return Err(CliError::validation(
                    "--add-label / --remove-label work on an existing task; use --label when creating one",
                ));
            }
            let mut resolved = resolve_fields(api, &project, &fields).await?;
            let body = CreateTaskRequest {
                title,
                description,
                status_id,
                priority,
                progress_pct: resolved.progress_pct,
                parent_task_id: resolved.parent_task_id,
                milestone_id: resolved.milestone_id,
                task_type_id: resolved.task_type_id,
                sprint_id: resolved.sprint_id,
                soft_deadline: resolved.soft_deadline,
                hard_deadline: resolved.hard_deadline,
                members_only,
                planned_start_on: resolved.planned_start_on,
                estimated_minutes: resolved.estimated_minutes,
                require_all_assignees_done: false,
                assignees: resolved.assignees.take().unwrap_or_default(),
                label_ids: resolved.set_label_ids.take().unwrap_or_default(),
                custom_field_values: vec![],
            };
            check_deadline_order(body.soft_deadline, body.hard_deadline)?;
            // 画面の URL の取得は作る前に済ませる（作ったあとに叩くと、失敗したときに
            // 呼び出し側が再実行して二重に起票する）。失敗しても作成は止めず、URL だけ付けない
            let web = web_location_for_output(api).await;
            let created: TaskDetailResponse = api
                .post(&borrow(&tasks_path(api, project.id)), &body)
                .await?;
            let created = CreatedTask::new(&project, web.as_ref(), task_for_display(created));
            if output.json {
                print(&created, output);
            } else {
                println!("{}", created.line());
            }
        }
        TasksCommand::BulkCreate {
            project,
            file,
            status,
        } => {
            // ファイルの読み取りと形の確認は API を叩く前に済ませる
            let items = parse_bulk_items(crate::commands::reviews::read_json_input(&file)?)?;
            let prepared = items
                .into_iter()
                .enumerate()
                .map(|(i, item)| prepare_bulk_item(i, item, status.as_deref()))
                .collect::<Result<Vec<_>>>()?;
            let project = context.project(project)?;
            let api = &context.connect().await?;
            let project = resolve_project(api, &project).await?;
            let body = resolve_bulk_request(api, &project, prepared).await?;
            // 作る前に済ませ、失敗しても作成は止めない（`tasks create` と同じ理由）
            let web = web_location_for_output(api).await;
            let created: BulkCreateTasksResponse = api
                .post(&borrow(&bulk_create_path(api, project.id)), &body)
                .await?;
            let created = CreatedTasks {
                tasks: created
                    .tasks
                    .into_iter()
                    .map(|detail| CreatedTask::new(&project, web.as_ref(), detail))
                    .collect(),
            };
            if output.json {
                print(&created, output);
            } else {
                for line in bulk_created_lines(&created) {
                    println!("{line}");
                }
            }
        }
        TasksCommand::Show {
            task_ref,
            project,
            raw,
        } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect_read_project().await?;
            if api.is_anonymous() && !crate::resolve::is_uuid(&target.1) {
                // KEY-N は公開の逆引きで直接読む（プロジェクトの指定もいらない）
                let public: payload::tasks::TaskByDisplayIdsResponse = api
                    .get(
                        &["v1", "public", api.display_tenant(), "tasks", &target.1],
                        &[],
                    )
                    .await?;
                print(&task_for_show(public.task, raw), output);
                return Ok(0);
            }
            let (project, task_id) = resolve_task_target(api, target).await?;
            let task: TaskDetailResponse = api
                .get(&borrow(&task_path(api, project.id, &task_id)), &[])
                .await?;
            print(&task_for_show(task, raw), output);
        }
        TasksCommand::Update {
            task_ref,
            project,
            title,
            description,
            description_file,
            status,
            priority,
            fields,
            clears,
            archive,
            unarchive,
        } => {
            let priority = priority.as_deref().map(parse_priority).transpose()?;
            let description = resolve_body(description, description_file, "description")?;
            check_description_not_empty(
                description.as_deref(),
                "To remove the description, use --clear-description.",
            )?;
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let status_id = match status {
                Some(status) => Some(resolve_status_id(api, project.id, &status).await?),
                None => None,
            };
            let mut resolved = resolve_fields(api, &project, &fields).await?;
            // 全員解除は「0 人へ置き換える」。--assignee は値なしを受けられないので、
            // 専用の解除がないと担当者を空にできない
            if clears.clear_assignees {
                resolved.assignees = Some(Vec::new());
            }
            let body = update_request(UpdateFields {
                title,
                description,
                status_id,
                priority,
                resolved: &resolved,
                clears: &clears,
                label_ids: resolved.set_label_ids.clone(),
                is_archived: archive.then_some(true).or(unarchive.then_some(false)),
            });
            check_deadline_order(body.soft_deadline, body.hard_deadline)?;
            let updated: TaskDetailResponse = api
                .put(&borrow(&task_path(api, project.id, &task_id)), &body)
                .await?;
            print(&task_for_display(updated), output);
        }
        TasksCommand::Complete { task_ref, project } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let status_id = find_done_status_id(api, project.id).await?;
            let body = done_request(status_id);
            let updated: TaskDetailResponse = api
                .put(&borrow(&task_path(api, project.id, &task_id)), &body)
                .await?;
            print(&task_for_display(updated), output);
        }
        TasksCommand::Comment {
            task_ref,
            body,
            body_file,
            project,
            members_only,
        } => {
            // 位置引数・ファイル・標準入力のいずれか。どれも無ければ空のまま送らない
            let body = match resolve_body(body, body_file, "comment body")? {
                Some(text) => text,
                None => read_stdin("comment body")?
                    .unwrap_or_default()
                    .trim_end_matches(['\n', '\r'])
                    .to_string(),
            };
            if body.is_empty() {
                // 引数・投入の検証エラーは 2（README の終了コード表）
                return Err(CliError::validation("Comment body is required"));
            }
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let mut segments = task_path(api, project.id, &task_id);
            segments.push("comments".into());
            let comment: TaskCommentResponse = api
                .post(
                    &borrow(&segments),
                    &CreateCommentRequest {
                        body,
                        parent_comment_id: None,
                        members_only,
                    },
                )
                .await?;
            print(&comment_for_display(comment), output);
        }
        TasksCommand::Comments { task_ref, project } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect_read_project().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let list = comments_for_display(fetch_comments(api, project.id, &task_id).await?);
            if output.json {
                print(&list, output);
            } else {
                for line in comment_lines(&list) {
                    println!("{line}");
                }
            }
        }
        TasksCommand::Delete { task_ref, project } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            api.delete(&borrow(&task_path(api, project.id, &task_id)))
                .await?;
            if output.json {
                print(&json!({ "deleted": task_id }), output);
            } else {
                println!("Deleted {task_id}");
            }
        }
        TasksCommand::Visibility {
            task_ref,
            project,
            comment,
            members_only,
            no_members_only: _,
        } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let mut segments = task_path(api, project.id, &task_id);
            if let Some(comment) = comment {
                segments.extend(["comments".into(), comment.to_string()]);
            }
            segments.push("visibility".into());
            // 権限（作成者・投稿者か Admin 以上）の判定は API に任せる
            let visibility: Visibility = api
                .put(&borrow(&segments), &Visibility { members_only })
                .await?;
            print(&visibility, output);
        }
        TasksCommand::Pr { command } => run_pull_requests(context, command, output).await?,
        TasksCommand::Relations { command } => run_relations(context, command, output).await?,
    }
    Ok(0)
}

/// タスクと PR の連携（docs/dev/features/tasks/github-tasks/index.md の「API」）。
async fn run_pull_requests(
    context: &Context,
    command: TaskPrCommand,
    output: OutputOptions,
) -> Result<()> {
    match command {
        TaskPrCommand::List { task_ref, project } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect_read_project().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let forge = task_forge(api, project.id, &task_id).await?;
            if output.json {
                print(&forge, output);
            } else {
                print_task_forge(&forge);
            }
        }
        TaskPrCommand::Link {
            task_ref,
            number,
            closes,
            project,
        } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let mut segments = task_forge_path(api, project.id, &task_id);
            segments.push("pull-requests".into());
            let linked: TaskForgePullRequest = api
                .post(
                    &borrow(&segments),
                    &LinkTaskPullRequestRequest { number, closes },
                )
                .await?;
            if output.json {
                print(&linked, output);
            } else {
                println!("{}", format_pull_request(&linked));
            }
        }
        TaskPrCommand::Unlink {
            task_ref,
            number,
            project,
        } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            // API は PR の ID で外すので、一覧から番号で引く
            let forge = task_forge(api, project.id, &task_id).await?;
            let pull_request = pick_linked_pull_request(&forge, number, &task_ref)?;
            let mut segments = task_forge_path(api, project.id, &task_id);
            segments.extend(["pull-requests".into(), pull_request.id.to_string()]);
            api.delete(&borrow(&segments)).await?;
            if output.json {
                print(&json!({ "unlinked": pull_request.id }), output);
            } else {
                println!("Unlinked {}", pull_request_name(pull_request));
            }
        }
    }
    Ok(())
}

/// タスクの依存関係（docs/dev/features/tasks/1.core.md の「依存関係」）。
async fn run_relations(
    context: &Context,
    command: TaskRelationsCommand,
    output: OutputOptions,
) -> Result<()> {
    match command {
        TaskRelationsCommand::List { task_ref, project } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect_read_project().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let relations: TaskRelationsResponse = api
                .get(&borrow(&relations_path(api, project.id, &task_id)), &[])
                .await?;
            let relations = relations_for_display(relations);
            if output.json {
                print(&relations, output);
            } else {
                for line in relation_lines(&project, &relations) {
                    println!("{line}");
                }
            }
        }
        TaskRelationsCommand::Add {
            task_ref,
            target: other_ref,
            relation_type,
            project,
        } => {
            let target = check_task_target(context, &task_ref, project)?;
            // 形の誤りは接続の前に返す
            parse_task_ref(&other_ref)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let target_task_id = resolve_task_id(api, &project, &other_ref).await?;
            let body = AddRelationRequest {
                relation_type,
                target_task_id,
            };
            let relation: TaskRelationResponse = api
                .post(&borrow(&relations_path(api, project.id, &task_id)), &body)
                .await?;
            if output.json {
                print(&relation, output);
            } else {
                println!(
                    "Added {}: {task_id} {} {other_ref}",
                    relation.id, body.relation_type
                );
            }
        }
        TaskRelationsCommand::Remove {
            task_ref,
            relation_id,
            project,
        } => {
            let target = check_task_target(context, &task_ref, project)?;
            let api = &context.connect().await?;
            let (project, task_id) = resolve_task_target(api, target).await?;
            let mut segments = relations_path(api, project.id, &task_id);
            segments.push(relation_id.to_string());
            api.delete(&borrow(&segments)).await?;
            if output.json {
                print(&json!({ "removed": relation_id }), output);
            } else {
                println!("Removed {relation_id}");
            }
        }
    }
    Ok(())
}

fn relations_path(api: &ApiClient, project_id: Uuid, task_id: &str) -> Vec<String> {
    let mut segments = task_path(api, project_id, task_id);
    segments.push("relations".into());
    segments
}

/// `{関係}\t{key}\t{関係の ID|-}\t{title}`。親子は関係の ID を持たない（`remove` で外せない）。
fn relation_lines(project: &ProjectResponse, relations: &TaskRelationsResponse) -> Vec<String> {
    let row = |kind: &str, task: &TaskResponse, id: Option<Uuid>| {
        format!(
            "{kind}\t{}\t{}\t{}",
            task_key(project, task.seq_id),
            id.map_or_else(|| "-".to_string(), |id| id.to_string()),
            single_line(&task.title)
        )
    };
    let entry = |kind, entry: &RelationEntry| row(kind, &entry.task, Some(entry.relation_id));
    let mut lines = Vec::new();
    lines.extend(relations.parent.iter().map(|t| row("parent", t, None)));
    lines.extend(relations.subtasks.iter().map(|t| row("subtask", t, None)));
    lines.extend(relations.blocks.iter().map(|e| entry("blocks", e)));
    lines.extend(relations.blocked_by.iter().map(|e| entry("blocked_by", e)));
    if lines.is_empty() {
        lines.push("No relations".to_string());
    }
    lines
}

fn task_forge_path(api: &ApiClient, project_id: Uuid, task_id: &str) -> Vec<String> {
    let mut segments = task_path(api, project_id, task_id);
    segments.push("forge".into());
    segments
}

async fn task_forge(api: &ApiClient, project_id: Uuid, task_id: &str) -> Result<TaskForgeResponse> {
    api.get(&borrow(&task_forge_path(api, project_id, task_id)), &[])
        .await
}

/// 外す PR を番号で選ぶ。連携先の付け替えや、別プロジェクトのリポジトリの PR が `KEY-N` で
/// 結ばれることで、同じ番号が複数並びうる。リンクと同じく現在の連携先のものを優先する。
fn pick_linked_pull_request<'a>(
    forge: &'a TaskForgeResponse,
    number: i32,
    task_ref: &str,
) -> Result<&'a TaskForgePullRequest> {
    let matches: Vec<_> = forge
        .pull_requests
        .iter()
        .filter(|pr| pr.number == number)
        .collect();
    let in_current: Vec<_> = matches
        .iter()
        .copied()
        .filter(|pr| {
            forge.repository.as_ref().is_some_and(|repo| {
                (
                    &repo.host,
                    &repo.host_url,
                    &repo.repo_owner,
                    &repo.repo_name,
                ) == (&pr.host, &pr.host_url, &pr.repo_owner, &pr.repo_name)
            })
        })
        .collect();
    match (matches.as_slice(), in_current.as_slice()) {
        ([only], _) | (_, [only]) => Ok(only),
        ([], _) => Err(CliError::not_found(format!(
            "Pull request #{number} is not linked to {task_ref}"
        ))),
        _ => Err(CliError::validation(format!(
            "Several pull requests #{number} are linked to {task_ref} ({}); unlink it from the web UI",
            matches
                .iter()
                .map(|pr| pull_request_name(pr))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn print_task_forge(forge: &TaskForgeResponse) {
    match &forge.repository {
        Some(repo) => println!(
            "Repository: {}/{} ({})",
            repo.repo_owner, repo.repo_name, repo.html_url
        ),
        None => println!("Repository: none (this project is not connected to GitHub)"),
    }
    if forge.pull_requests.is_empty() {
        println!("No linked pull requests");
    }
    for pull_request in &forge.pull_requests {
        println!("{}", format_pull_request(pull_request));
    }
}

/// `{owner}/{name}#{番号}\t{状態}\t{closes|-}\t{リンク元}\t{タイトル}`
fn format_pull_request(pull_request: &TaskForgePullRequest) -> String {
    format!(
        "{}\t{}\t{}\t{}\t{}",
        pull_request_name(pull_request),
        pull_request.state,
        if pull_request.closes { "closes" } else { "-" },
        pull_request
            .sources
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(","),
        pull_request.title,
    )
}

fn pull_request_name(pull_request: &TaskForgePullRequest) -> String {
    format!(
        "{}/{}#{}",
        pull_request.repo_owner, pull_request.repo_name, pull_request.number
    )
}

/// 状態だけを完了へ動かす更新本文（`tasks complete` と `my complete` が共有する）。
pub(crate) fn done_request(status_id: Uuid) -> UpdateTaskRequest {
    update_request(UpdateFields {
        title: None,
        description: None,
        status_id: Some(status_id),
        priority: None,
        resolved: &ResolvedFields::empty(),
        clears: &TaskClearArgs::none(),
        label_ids: None,
        is_archived: None,
    })
}

struct UpdateFields<'a> {
    title: Option<String>,
    description: Option<String>,
    status_id: Option<Uuid>,
    priority: Option<TaskPriority>,
    resolved: &'a ResolvedFields,
    clears: &'a TaskClearArgs,
    label_ids: Option<Vec<Uuid>>,
    is_archived: Option<bool>,
}

/// 更新は「渡されたものだけ変える」。`clear_*` は明示的な解除用なので、
/// 指定されたときだけ立てる。未指定のフィールドは送らない（既存値を消さない）。
fn update_request(fields: UpdateFields) -> UpdateTaskRequest {
    let resolved = fields.resolved;
    let clears = fields.clears;
    UpdateTaskRequest {
        title: fields.title,
        description: fields.description,
        clear_description: clears.clear_description,
        status_id: fields.status_id,
        priority: fields.priority,
        progress_pct: resolved.progress_pct,
        parent_task_id: resolved.parent_task_id,
        clear_parent_task_id: clears.clear_parent,
        milestone_id: resolved.milestone_id,
        clear_milestone_id: clears.clear_milestone,
        task_type_id: resolved.task_type_id,
        clear_task_type_id: clears.clear_type,
        sprint_id: resolved.sprint_id,
        clear_sprint_id: clears.clear_sprint,
        soft_deadline: resolved.soft_deadline,
        clear_soft_deadline: clears.clear_soft_deadline,
        hard_deadline: resolved.hard_deadline,
        clear_hard_deadline: clears.clear_hard_deadline,
        planned_start_on: resolved.planned_start_on,
        clear_planned_start_on: clears.clear_planned_start,
        require_all_assignees_done: None,
        estimated_minutes: resolved.estimated_minutes,
        clear_estimated_minutes: clears.clear_estimate,
        is_archived: fields.is_archived,
        label_ids: fields.label_ids,
        add_label_ids: resolved.add_label_ids.clone(),
        remove_label_ids: resolved.remove_label_ids.clone(),
        assignees: resolved.assignees.clone(),
        custom_field_values: None,
    }
}

/// 名前・参照を ID に直したあとの値。作成と更新で同じものを使う。
#[derive(Default)]
struct ResolvedFields {
    soft_deadline: Option<DateTime<Utc>>,
    hard_deadline: Option<DateTime<Utc>>,
    planned_start_on: Option<NaiveDate>,
    estimated_minutes: Option<i32>,
    progress_pct: Option<i16>,
    parent_task_id: Option<Uuid>,
    milestone_id: Option<Uuid>,
    task_type_id: Option<Uuid>,
    sprint_id: Option<Uuid>,
    /// `--label` による置き換え。未指定なら None（ラベルを触らない）
    set_label_ids: Option<Vec<Uuid>>,
    add_label_ids: Vec<Uuid>,
    remove_label_ids: Vec<Uuid>,
    assignees: Option<Vec<AssigneeInput>>,
}

impl ResolvedFields {
    fn empty() -> Self {
        Self::default()
    }
}

impl TaskClearArgs {
    /// 解除を一つも指定していない状態（`complete` のように本文を組み立てるだけの経路で使う）。
    fn none() -> Self {
        Self {
            clear_description: false,
            clear_soft_deadline: false,
            clear_hard_deadline: false,
            clear_planned_start: false,
            clear_estimate: false,
            clear_parent: false,
            clear_milestone: false,
            clear_type: false,
            clear_sprint: false,
            clear_assignees: false,
        }
    }
}

/// `tasks bulk-create` の JSON の 1 要素。`tasks create` のフラグと同じ名前・値。
/// `description_file` は持たない。綴りの誤りは黙って捨てず、送信前に断る。
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkItem {
    title: String,
    description: Option<String>,
    priority: Option<String>,
    status: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    assignees: Vec<String>,
    parent: Option<String>,
    soft_deadline: Option<String>,
    hard_deadline: Option<String>,
    planned_start: Option<NaiveDate>,
    estimate: Option<i32>,
    progress: Option<i16>,
    milestone: Option<String>,
    sprint: Option<String>,
    #[serde(rename = "type")]
    task_type: Option<String>,
    #[serde(default)]
    members_only: bool,
}

/// 名前の解決より前にできる検査を終えた要素。
struct PreparedItem {
    index: usize,
    title: String,
    description: Option<String>,
    priority: Option<TaskPriority>,
    /// 要素の `status`、無ければ `--status`。どちらも無ければ None（プロジェクト既定）
    status: Option<String>,
    fields: TaskFieldArgs,
    members_only: bool,
}

/// 失敗を `tasks[i]: …` の位置つきにする。名前が見つからない（5）は投入 JSON の誤りなので 2 に
/// 揃え、認証・権限・通信の失敗は元の終了コードを残す（再試行してよい失敗を入力の誤りと混ぜない）。
fn at_item(index: usize, err: CliError) -> CliError {
    CliError {
        message: format!("tasks[{index}]: {}", err.message),
        exit_code: if err.exit_code == 5 { 2 } else { err.exit_code },
    }
}

/// 要素の `status` を優先し、無いときだけ `--status` を使う。
fn effective_status(item: Option<&str>, default: Option<&str>) -> Option<String> {
    item.or(default).map(str::to_string)
}

fn parse_bulk_items(value: serde_json::Value) -> Result<Vec<BulkItem>> {
    let serde_json::Value::Array(values) = value else {
        return Err(CliError::validation(
            "The file must be a JSON array of tasks",
        ));
    };
    let max = payload::tasks::BULK_CREATE_MAX_TASKS as usize;
    if values.is_empty() {
        return Err(CliError::validation("The file has no tasks"));
    }
    if values.len() > max {
        return Err(CliError::validation(format!(
            "Too many tasks: {} (at most {max} at once)",
            values.len()
        )));
    }
    values
        .into_iter()
        .enumerate()
        .map(|(i, value)| {
            serde_json::from_value(value)
                .map_err(|err| at_item(i, CliError::validation(err.to_string())))
        })
        .collect()
}

fn prepare_bulk_item(
    index: usize,
    item: BulkItem,
    default_status: Option<&str>,
) -> Result<PreparedItem> {
    let priority = item
        .priority
        .as_deref()
        .map(parse_priority)
        .transpose()
        .map_err(|err| at_item(index, err))?;
    Ok(PreparedItem {
        index,
        title: item.title,
        description: item.description,
        priority,
        status: effective_status(item.status.as_deref(), default_status),
        fields: TaskFieldArgs {
            soft_deadline: item.soft_deadline,
            hard_deadline: item.hard_deadline,
            planned_start: item.planned_start,
            estimate: item.estimate,
            progress: item.progress,
            parent: item.parent,
            milestone: item.milestone,
            sprint: item.sprint,
            task_type: item.task_type,
            labels: item.labels,
            add_labels: vec![],
            remove_labels: vec![],
            assignees: item.assignees,
        },
        members_only: item.members_only,
    })
}

/// 全要素を ID に直して送る本文にする。1 つでも解決できなければそこで止まる
/// （API は叩かない）。状態・ラベル等の一覧はプロジェクト単位で 1 回だけ取る。
async fn resolve_bulk_request(
    api: &ApiClient,
    project: &ProjectResponse,
    items: Vec<PreparedItem>,
) -> Result<BulkCreateTasksRequest> {
    let mut resolver = FieldResolver::new(api, project);
    resolver
        .prefetch_users(
            items
                .iter()
                .flat_map(|item| item.fields.assignees.iter().map(String::as_str)),
        )
        .await;
    let mut statuses = None;
    let mut tasks = Vec::with_capacity(items.len());
    for item in items {
        let index = item.index;
        let request = resolve_bulk_item(&mut resolver, &mut statuses, item)
            .await
            .map_err(|err| at_item(index, err))?;
        tasks.push(request);
    }
    Ok(BulkCreateTasksRequest { tasks })
}

async fn resolve_bulk_item(
    resolver: &mut FieldResolver<'_>,
    statuses: &mut Option<Vec<payload::statuses::ProjectStatusResponse>>,
    item: PreparedItem,
) -> Result<CreateTaskRequest> {
    if statuses.is_none() {
        *statuses = Some(list_statuses(resolver.api, resolver.project.id).await?);
    }
    let known = statuses.as_deref().unwrap_or_default();
    let status_id = match &item.status {
        Some(name) => pick_status_by_name(known, name)?,
        None => pick_default_status(known)?,
    };
    let mut resolved = resolve_fields_with(resolver, &item.fields).await?;
    check_deadline_order(resolved.soft_deadline, resolved.hard_deadline)?;
    Ok(CreateTaskRequest {
        title: item.title,
        description: item.description,
        status_id,
        priority: item.priority,
        progress_pct: resolved.progress_pct,
        parent_task_id: resolved.parent_task_id,
        milestone_id: resolved.milestone_id,
        task_type_id: resolved.task_type_id,
        sprint_id: resolved.sprint_id,
        soft_deadline: resolved.soft_deadline,
        hard_deadline: resolved.hard_deadline,
        planned_start_on: resolved.planned_start_on,
        estimated_minutes: resolved.estimated_minutes,
        require_all_assignees_done: false,
        members_only: item.members_only,
        assignees: resolved.assignees.take().unwrap_or_default(),
        label_ids: resolved.set_label_ids.take().unwrap_or_default(),
        custom_field_values: vec![],
    })
}

fn bulk_create_path(api: &ApiClient, project_id: Uuid) -> Vec<String> {
    let mut segments = tasks_path(api, project_id);
    segments.push("bulk-create".into());
    segments
}

/// 作成の応答。起票した番号と画面の URL を、`list` を取り直さずに知れるよう、
/// 今までの項目（`TaskDetailResponse`）の前に足す。
#[derive(Serialize)]
struct CreatedTask {
    /// `TASK-532` の形
    key: String,
    /// 画面の URL。`api_url` が `<画面の URL>/api` の形でない、またはトークンに `read:tenant` が
    /// 無いと `null`
    url: Option<String>,
    #[serde(flatten)]
    task: TaskDetailResponse,
}

impl CreatedTask {
    fn new(project: &ProjectResponse, web: Option<&WebLocation>, task: TaskDetailResponse) -> Self {
        let seq_id = task.task.seq_id;
        Self {
            key: task_key(project, seq_id),
            url: web.map(|web| web.task_url(&project.key, seq_id)),
            task,
        }
    }

    /// `{key}\t{url}`。URL が無ければ `{key}` だけ。
    fn line(&self) -> String {
        match &self.url {
            Some(url) => format!("{}\t{url}", self.key),
            None => self.key.clone(),
        }
    }
}

/// `BulkCreateTasksResponse` と同じ包み。
#[derive(Serialize)]
struct CreatedTasks {
    tasks: Vec<CreatedTask>,
}

fn task_key(project: &ProjectResponse, seq_id: i32) -> String {
    format!("{}-{seq_id}", project.key)
}

/// `{key}\t{url}\t{title}` を入力順に。URL が無ければ空の列。
fn bulk_created_lines(created: &CreatedTasks) -> Vec<String> {
    created
        .tasks
        .iter()
        .map(|task| {
            format!(
                "{}\t{}\t{}",
                task.key,
                task.url.as_deref().unwrap_or(""),
                single_line(&task.task.task.title)
            )
        })
        .collect()
}

/// 名前で渡された値を ID に直す。API を呼ぶ前に範囲の検証も済ませる。
async fn resolve_fields(
    api: &ApiClient,
    project: &ProjectResponse,
    fields: &TaskFieldArgs,
) -> Result<ResolvedFields> {
    resolve_fields_with(&mut FieldResolver::new(api, project), fields).await
}

/// プロジェクトごとの参照先（ラベル・マイルストーン・スプリント・担当者・親）を
/// 一度引いたら使い回す引き手。一括作成が要素ごとに一覧を取り直さないためのもの。
struct FieldResolver<'a> {
    api: &'a ApiClient,
    project: &'a ProjectResponse,
    labels: Option<Vec<payload::labels::LabelResponse>>,
    milestones: Option<Vec<payload::milestones::MilestoneResponse>>,
    sprints: Option<Vec<payload::sprints::SprintResponse>>,
    task_types: Option<Vec<payload::task_types::TaskTypeResponse>>,
    users: std::collections::HashMap<String, Uuid>,
    /// `prefetch_users` で引けなかった名前の失敗。順番の走査がその位置で返す。
    failed_users: std::collections::HashMap<String, CliError>,
    parents: std::collections::HashMap<String, Uuid>,
}

impl<'a> FieldResolver<'a> {
    fn new(api: &'a ApiClient, project: &'a ProjectResponse) -> Self {
        Self {
            api,
            project,
            labels: None,
            milestones: None,
            sprints: None,
            task_types: None,
            users: Default::default(),
            failed_users: Default::default(),
            parents: Default::default(),
        }
    }

    async fn label(&mut self, name: &str) -> Result<Uuid> {
        // UUID は一覧を取らずにそのまま使う（単体の解決と同じ）
        if let Ok(uuid) = Uuid::parse_str(name) {
            return Ok(uuid);
        }
        if self.labels.is_none() {
            self.labels = Some(list_labels(self.api, self.project.id).await?);
        }
        pick_label_id(self.labels.as_deref().unwrap_or_default(), name)
    }

    async fn milestone(&mut self, name: &str) -> Result<Uuid> {
        // UUID は一覧を取らずにそのまま使う（単体の解決と同じ）
        if let Ok(uuid) = Uuid::parse_str(name) {
            return Ok(uuid);
        }
        if self.milestones.is_none() {
            self.milestones = Some(list_milestones(self.api, self.project.id).await?);
        }
        pick_milestone_id(self.milestones.as_deref().unwrap_or_default(), name)
    }

    async fn sprint(&mut self, name: &str) -> Result<Uuid> {
        // UUID は一覧を取らずにそのまま使う（単体の解決と同じ）
        if let Ok(uuid) = Uuid::parse_str(name) {
            return Ok(uuid);
        }
        if self.sprints.is_none() {
            self.sprints = Some(list_sprints(self.api, self.project.id).await?);
        }
        pick_sprint_id(self.sprints.as_deref().unwrap_or_default(), name)
    }

    async fn task_type(&mut self, name: &str) -> Result<Uuid> {
        // UUID は一覧を取らずにそのまま使う（単体の解決と同じ）
        if let Ok(uuid) = Uuid::parse_str(name) {
            return Ok(uuid);
        }
        if self.task_types.is_none() {
            self.task_types = Some(list_task_types(self.api, self.project.id).await?);
        }
        pick_task_type_id(self.task_types.as_deref().unwrap_or_default(), name)
    }

    async fn user(&mut self, name: &str) -> Result<Uuid> {
        if let Some(id) = self.users.get(name) {
            return Ok(*id);
        }
        if let Some(err) = self.failed_users.remove(name) {
            return Err(err);
        }
        let id = resolve_user_id(self.api, self.project.id, name).await?;
        self.users.insert(name.to_string(), id);
        Ok(id)
    }

    /// 異なる担当者名を、まとめた照会（`?usernames=`、上限ごと）で引いて覚える。
    ///
    /// 一括作成は名前の数だけ照会していたので、名前の数によらず一度（上限を超えれば
    /// 上限ごとに一度）にする（TASK-627）。使う権限は名前引きと同じ（候補の一覧は引かない）。
    /// UUID は照会しない。曖昧な名前の失敗はここでは返さず取っておき、`user` が要素の
    /// 順に走る位置で返す。一致しなかった名前と、まとめた照会そのものの失敗は覚えず、
    /// `user` が名前ごとの照会（`resolve_user_id`）で引き直して、今までどおりの文で返す。
    async fn prefetch_users<'n>(&mut self, names: impl IntoIterator<Item = &'n str>) {
        let mut seen = std::collections::HashSet::new();
        let pending: Vec<&str> = names
            .into_iter()
            .filter(|name| {
                Uuid::parse_str(name).is_err()
                    && !self.users.contains_key(*name)
                    && seen.insert(*name)
            })
            .collect();
        if pending.len() < 2 {
            return;
        }
        for chunk in pending.chunks(payload::project_members::ASSIGNABLE_USERNAMES_MAX) {
            let Ok(results) = lookup_user_ids(self.api, self.project.id, chunk).await else {
                continue;
            };
            for (name, result) in results {
                match result {
                    Ok(id) => {
                        self.users.insert(name, id);
                    }
                    Err(err) => {
                        self.failed_users.insert(name, err);
                    }
                }
            }
        }
    }

    async fn parent(&mut self, reference: &str) -> Result<Uuid> {
        if let Some(id) = self.parents.get(reference) {
            return Ok(*id);
        }
        let id = resolve_task_id(self.api, self.project, reference).await?;
        self.parents.insert(reference.to_string(), id);
        Ok(id)
    }

    async fn labels(&mut self, names: &[String]) -> Result<Vec<Uuid>> {
        let mut ids = Vec::with_capacity(names.len());
        for name in names {
            ids.push(self.label(name).await?);
        }
        Ok(ids)
    }
}

async fn resolve_fields_with(
    resolver: &mut FieldResolver<'_>,
    fields: &TaskFieldArgs,
) -> Result<ResolvedFields> {
    if let Some(progress) = fields.progress
        && !(0..=100).contains(&progress)
    {
        return Err(CliError::validation(format!(
            "--progress must be between 0 and 100 (got {progress})"
        )));
    }
    if let Some(estimate) = fields.estimate
        && estimate < 1
    {
        return Err(CliError::validation(format!(
            "--estimate must be 1 minute or more (got {estimate})"
        )));
    }

    let mut resolved = ResolvedFields {
        soft_deadline: fields
            .soft_deadline
            .as_deref()
            .map(|raw| parse_deadline("--soft-deadline", raw))
            .transpose()?,
        hard_deadline: fields
            .hard_deadline
            .as_deref()
            .map(|raw| parse_deadline("--hard-deadline", raw))
            .transpose()?,
        planned_start_on: fields.planned_start,
        estimated_minutes: fields.estimate,
        progress_pct: fields.progress,
        ..ResolvedFields::default()
    };

    if let Some(reference) = &fields.parent {
        resolved.parent_task_id = Some(resolver.parent(reference).await?);
    }
    if let Some(name) = &fields.milestone {
        resolved.milestone_id = Some(resolver.milestone(name).await?);
    }
    if let Some(name) = &fields.sprint {
        resolved.sprint_id = Some(resolver.sprint(name).await?);
    }
    if let Some(name) = &fields.task_type {
        resolved.task_type_id = Some(resolver.task_type(name).await?);
    }
    if !fields.labels.is_empty() {
        resolved.set_label_ids = Some(resolver.labels(&fields.labels).await?);
    }
    resolved.add_label_ids = resolver.labels(&fields.add_labels).await?;
    resolved.remove_label_ids = resolver.labels(&fields.remove_labels).await?;
    if !fields.assignees.is_empty() {
        let mut assignees = Vec::with_capacity(fields.assignees.len());
        let mut seen = std::collections::HashSet::new();
        for name in &fields.assignees {
            let user_id = resolver.user(name).await?;
            if !seen.insert(user_id) {
                continue;
            }
            assignees.push(AssigneeInput {
                user_id,
                role: ASSIGNEE_ROLE.to_string(),
            });
        }
        resolved.assignees = Some(assignees);
    }
    Ok(resolved)
}

/// API が UUID を要求する親タスクと依存の相手は、`KEY-N` でも指せる。`KEY-N` なら詳細を 1 度引く。
async fn resolve_task_id(
    api: &ApiClient,
    project: &ProjectResponse,
    reference: &str,
) -> Result<Uuid> {
    match parse_task_ref(reference)? {
        TaskRef::Uuid(uuid) => Ok(uuid),
        TaskRef::Seq { task_id, .. } => {
            let parent: TaskDetailResponse = api
                .get(&borrow(&task_path(api, project.id, &task_id)), &[])
                .await?;
            Ok(parent.task.id)
        }
    }
}

/// 期限は RFC 3339、または `YYYY-MM-DD`（Web UI と同じ日の始まりを UTC で取る）。
///
/// Web の日付ピッカーは `localDateInputToIso`（frontend の `task-display.ts`）で
/// `T00:00:00.000Z` を書く。CLI で日の終わりを取ると、同じ日付を指定したのに保存される
/// 瞬間が別になり、UTC より東の時間帯では Web の表示が翌日へずれる。
fn parse_deadline(flag: &str, raw: &str) -> Result<DateTime<Utc>> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(raw) {
        return Ok(parsed.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Ok(Utc.from_utc_datetime(&date.and_time(NaiveTime::MIN)));
    }
    Err(CliError::validation(format!(
        "{flag}: expected RFC 3339 (2026-09-30T12:00:00Z) or a date (2026-09-30), got {raw}"
    )))
}

/// API も同じ関係を弾くが、往復する前に理由を出す。
fn check_deadline_order(soft: Option<DateTime<Utc>>, hard: Option<DateTime<Utc>>) -> Result<()> {
    if let (Some(soft), Some(hard)) = (soft, hard)
        && soft >= hard
    {
        return Err(CliError::validation(
            "--soft-deadline must be earlier than --hard-deadline",
        ));
    }
    Ok(())
}

/// 並び順。綴りを外したときに何が使えるか出す。
fn parse_sort(raw: &str) -> Result<&'static str> {
    const SORTS: [&str; 3] = ["created_at_desc", "priority_asc", "deadline_asc"];
    SORTS
        .iter()
        .find(|sort| sort.eq_ignore_ascii_case(raw))
        .copied()
        .ok_or_else(|| {
            CliError::validation(format!(
                "unknown sort: {raw} (expected one of {})",
                SORTS.join(", ")
            ))
        })
}

/// サーバーは上限を超えた要求を黙って丸めるので、頼んだ件数と返る件数がずれる。
/// 気付けないままページを送ると行が飛ぶので、手前で断る。
pub(crate) fn check_limit(limit: u64, max: u64) -> Result<u64> {
    if limit == 0 || limit > max {
        return Err(CliError::validation(format!(
            "--limit must be between 1 and {max} (got {limit})"
        )));
    }
    Ok(limit)
}

pub(crate) fn offset_for(page: u64, limit: u64) -> Result<u64> {
    if page == 0 {
        return Err(CliError::validation("--page starts at 1"));
    }
    // API は i64 を越える offset を 400 にする。積が u64 で巻き戻ると先頭のページが返ってしまう
    (page - 1)
        .checked_mul(limit)
        .filter(|offset| i64::try_from(*offset).is_ok())
        .ok_or_else(|| CliError::validation(format!("--page is too large (got {page})")))
}

/// 人間向けの一覧。総件数を出さないと、既定の 50 件で切れていることに気付けない。
/// 本文は出さない（長い本文が一覧の読み取りを埋める）。要るときは `--json` か `tasks show`。
fn print_listing(
    project: &ProjectResponse,
    tasks: &TaskListResponse,
    statuses: &[ProjectStatusResponse],
    page: u64,
) {
    for task in &tasks.tasks {
        println!("{}", task_row(project, task, statuses));
    }
    println!("{}", listing_summary(tasks, page));
}

/// `{key}\t{状態}\t{title}\t{ラベル}\t{更新日時}`。状態が一覧に無ければ `status_id`。
/// タイトルとラベル名は改行・タブを空白に畳む（1 件 1 行・タブ区切りを崩さない）。
fn task_row(
    project: &ProjectResponse,
    task: &TaskResponse,
    statuses: &[ProjectStatusResponse],
) -> String {
    let status =
        status_name(statuses, task.status_id).unwrap_or_else(|| task.status_id.to_string());
    let labels = task
        .labels
        .iter()
        .map(|label| single_line(&label.name))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{}\t{}\t{}\t{}\t{}",
        task_key(project, task.seq_id),
        single_line(&status),
        single_line(&task.title),
        labels,
        task.updated_at
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    )
}

fn status_name(statuses: &[ProjectStatusResponse], id: Uuid) -> Option<String> {
    statuses
        .iter()
        .find(|status| status.id == id)
        .map(|status| status.name.clone())
}

/// 項目なしの `--json`。`TaskListResponse` の形のまま、各行に `key` だけを足す。
#[derive(Serialize)]
struct ListedTask<'a> {
    key: String,
    #[serde(flatten)]
    task: &'a TaskResponse,
}

#[derive(Serialize)]
struct TaskListing<'a> {
    tasks: Vec<ListedTask<'a>>,
    total: u64,
    next_cursor: &'a Option<String>,
}

fn listing_with_keys<'a>(project: &ProjectResponse, list: &'a TaskListResponse) -> TaskListing<'a> {
    TaskListing {
        tasks: list
            .tasks
            .iter()
            .map(|task| ListedTask {
                key: task_key(project, task.seq_id),
                task,
            })
            .collect(),
        total: list.total,
        next_cursor: &list.next_cursor,
    }
}

/// 選んだ項目だけの 1 行。serde_json の `Map` は順を保たないので、指定の順を自分で持つ。
struct Picked(Vec<(String, serde_json::Value)>);

impl Serialize for Picked {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(name, value)| (name, value)))
    }
}

#[derive(Serialize)]
struct PickedListing<'a> {
    tasks: Vec<Picked>,
    total: u64,
    next_cursor: &'a Option<String>,
}

/// `--json key,title`。包み（`tasks` / `total` / `next_cursor`）は項目なしと同じにして、
/// jq の道筋を揃える。各行は指定した項目だけを、指定した順で出す。
fn picked_listing<'a>(
    project: &ProjectResponse,
    list: &'a TaskListResponse,
    fields: &[String],
    statuses: &[ProjectStatusResponse],
    web: Option<&WebLocation>,
) -> PickedListing<'a> {
    // 同じ項目を 2 回書いても、JSON の同じキーを 2 つ出さない
    let mut names: Vec<&String> = Vec::new();
    for field in fields {
        if !names.contains(&field) {
            names.push(field);
        }
    }
    let tasks = list
        .tasks
        .iter()
        .map(|task| {
            let serde_json::Value::Object(mut all) =
                serde_json::to_value(task).unwrap_or(serde_json::Value::Null)
            else {
                return Picked(Vec::new());
            };
            all.insert("key".into(), json!(task_key(project, task.seq_id)));
            all.insert(
                "status".into(),
                status_name(statuses, task.status_id).map_or(serde_json::Value::Null, Into::into),
            );
            all.insert(
                "url".into(),
                web.map_or(serde_json::Value::Null, |web| {
                    web.task_url(&project.key, task.seq_id).into()
                }),
            );
            Picked(
                names
                    .iter()
                    .map(|name| {
                        let value = all.get(*name).cloned().unwrap_or(serde_json::Value::Null);
                        ((*name).clone(), value)
                    })
                    .collect(),
            )
        })
        .collect();
    PickedListing {
        tasks,
        total: list.total,
        next_cursor: &list.next_cursor,
    }
}

/// 選べない名前は、選べる項目を並べて断る（送信前）。
fn check_list_fields(fields: &[String]) -> Result<()> {
    match fields
        .iter()
        .find(|field| !TASK_LIST_FIELDS.contains(&field.as_str()))
    {
        Some(unknown) => Err(CliError::validation(format!(
            "Unknown JSON field: {unknown}. Available fields: {}",
            TASK_LIST_FIELDS.join(", ")
        ))),
        None => Ok(()),
    }
}

fn print_hits(project: &ProjectResponse, hits: &SearchTasksResponse, page: u64, limit: u64) {
    for hit in &hits.tasks {
        println!("{}-{}	{}", project.key, hit.seq_id, hit.title);
        let snippet = plain_snippet(&hit.highlight);
        if !snippet.trim().is_empty() {
            println!("	{}", snippet.trim());
        }
    }
    println!(
        "{}",
        page_summary(
            hits.tasks.len(),
            hits.total,
            page,
            page.saturating_sub(1)
                .saturating_mul(limit)
                .saturating_add(hits.tasks.len() as u64)
                < hits.total
        )
    );
}

/// 検索の抜粋は画面用の HTML（一致箇所が `<em>`、本文は実体参照）で返る。
/// 端末にはタグを外し、実体参照を元の文字へ戻して出す。`--json` は API の値のまま。
fn plain_snippet(highlight: &str) -> String {
    const ENTITIES: [(&str, char); 5] = [
        ("&amp;", '&'),
        ("&lt;", '<'),
        ("&gt;", '>'),
        ("&quot;", '"'),
        ("&#39;", '\''),
    ];
    // 元テキストの `<em>` は `&lt;em&gt;` になっているので、タグを先に外して取り違えない
    let without_tags = highlight.replace("<em>", "").replace("</em>", "");
    let mut out = String::with_capacity(without_tags.len());
    let mut rest = without_tags.as_str();
    // `&amp;lt;` のような二重の escape を戻しすぎないよう、左から一度だけ読む
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        rest = &rest[index..];
        match ENTITIES.iter().find(|(entity, _)| rest.starts_with(entity)) {
            Some((entity, character)) => {
                out.push(*character);
                rest = &rest[entity.len()..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn listing_summary(tasks: &TaskListResponse, page: u64) -> String {
    page_summary(
        tasks.tasks.len(),
        tasks.total,
        page,
        tasks.next_cursor.is_some(),
    )
}

pub(crate) fn page_summary(shown: usize, total: u64, page: u64, has_next: bool) -> String {
    if has_next {
        format!(
            "{shown} 件表示 / 全 {total} 件（--page {} で続き）",
            page + 1
        )
    } else {
        format!("{shown} 件表示 / 全 {total} 件")
    }
}

/// 一覧・作成の応答に入れる画面の URL の元。作成時の参照は POST の前に済ませる。
///
/// URL は付加情報なので、403 以外の失敗（テナント一覧の 5xx・通信）でも一覧・作成は止めない。
/// 止めると、作れるはずのタスクが作れず、再実行を促すだけになる。注意を標準エラーに 1 行出して `url: null` で続ける。
async fn web_location_for_output(api: &ApiClient) -> Option<WebLocation> {
    match api.web_location().await {
        Ok(web) => web,
        Err(err) => {
            eprintln!(
                "warning: cannot look up the web URL, so the result has no url: {}",
                err.message
            );
            None
        }
    }
}

/// 空（空白だけ）の本文は、途中のコマンドが失敗して空のファイルができた結果のことが多い。
/// そのまま送ると本文が消えるので、API を叩く前に断る。
///
/// 空白とみなすのは `trim` の対象に加えて、BOM（U+FEFF。Windows のエディタや PowerShell の
/// リダイレクトが先頭に付ける）とゼロ幅の文字（U+200B〜U+200D・U+2060）。
fn check_description_not_empty(description: Option<&str>, hint: &str) -> Result<()> {
    let blank = |text: &str| {
        text.chars().all(|c| {
            c.is_whitespace() || matches!(c, '\u{feff}' | '\u{200b}'..='\u{200d}' | '\u{2060}')
        })
    };
    if description.is_some_and(blank) {
        return Err(CliError::validation(format!(
            "The description is empty. {hint}"
        )));
    }
    Ok(())
}

/// 綴りは entity の `string_value` を正とする。CLI に一覧を写さない。
fn parse_priority(raw: &str) -> Result<TaskPriority> {
    TaskPriority::try_from_value(&raw.to_ascii_lowercase()).map_err(|_| {
        CliError::validation(format!(
            "unknown priority: {raw} (expected one of {})",
            TaskPriority::values().join(", ")
        ))
    })
}

fn tasks_path(api: &ApiClient, project_id: Uuid) -> Vec<String> {
    vec![
        "v1".into(),
        "tenants".into(),
        api.tenant_id().into(),
        "projects".into(),
        project_id.to_string(),
        "tasks".into(),
    ]
}

fn task_path(api: &ApiClient, project_id: Uuid, task_id: &str) -> Vec<String> {
    let mut segments = tasks_path(api, project_id);
    segments.push(task_id.to_string());
    segments
}

fn borrow(segments: &[String]) -> Vec<&str> {
    segments.iter().map(String::as_str).collect()
}

/// 参照から「どのプロジェクトのどのタスクか」を、API を呼ばずに決められる範囲で決める。
///
/// UUID 指定は所属プロジェクトを含まないので `--project`（か `.koyori-task.yaml` の `project`）が
/// 要る。ここで弾かないと、直せる誤りが接続や設定の失敗に隠れる。`KEY-N` は参照内のキーを使い、
/// 既定値を見ない（別のプロジェクトのタスクを指せなくなるため）。
fn check_task_target(
    context: &Context,
    task_ref: &str,
    project: Option<String>,
) -> Result<(String, String)> {
    match parse_task_ref(task_ref)? {
        TaskRef::Uuid(uuid) => {
            let project_key = context.project_or_default(project)?.ok_or_else(|| {
                CliError::validation(format!(
                    "--project is required when using a task UUID (or put `project` in {})",
                    crate::repo_config::FILE_NAME
                ))
            })?;
            Ok((project_key, uuid.to_string()))
        }
        TaskRef::Seq {
            project_key,
            task_id,
        } => Ok((project_key, task_id)),
    }
}

async fn resolve_task_target(
    api: &ApiClient,
    (project_key, task_id): (String, String),
) -> Result<(ProjectResponse, String)> {
    Ok((resolve_project(api, &project_key).await?, task_id))
}

/// 作成したコメントを人に見せる形にする。本文のメンション印（`<@利用者ID>`）は id を含むので、
/// 利用者の画面の外へ出す口は `@今の名` に戻してから出す（`payload::mentions::to_plain`）。
fn comment_for_display(mut comment: TaskCommentResponse) -> TaskCommentResponse {
    comment.body = payload::mentions::to_plain(&comment.body, &comment.mentions);
    comment
}

/// タスクのコメントをスレッドごと取る。`tasks show --full`（TASK-327）が同じ取得を使えるよう、
/// コマンドから切り離しておく。
async fn fetch_comments(
    api: &ApiClient,
    project_id: Uuid,
    task_id: &str,
) -> Result<CommentListResponse> {
    let mut segments = task_path(api, project_id, task_id);
    segments.push("comments".into());
    let mut cursor: Option<String> = None;
    let mut seen = std::collections::HashSet::new();
    let mut comments = Vec::new();
    let mut mentions = payload::mentions::MentionMap::new();
    loop {
        let query: Vec<(&str, String)> = cursor
            .iter()
            .map(|cursor| ("cursor", cursor.clone()))
            .collect();
        let (page, next): (CommentListResponse, Option<String>) =
            api.get_page(&borrow(&segments), &query).await?;
        comments.extend(page.comments);
        mentions.extend(page.mentions);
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
    Ok(CommentListResponse { comments, mentions })
}

/// コメント一覧を人に見せる形にする。親と返信の本文のメンション印は `@今の名` に戻す
/// （`comment_for_display` と同じ規則）。順序と形は変えない。
fn comments_for_display(mut list: CommentListResponse) -> CommentListResponse {
    let mentions = &list.mentions;
    for thread in &mut list.comments {
        if let Some(body) = &thread.body {
            thread.body = Some(payload::mentions::to_plain(body, mentions));
        }
        for reply in &mut thread.replies {
            if let Some(body) = &reply.body {
                reply.body = Some(payload::mentions::to_plain(body, mentions));
            }
        }
    }
    list
}

/// コメントを古い順の文章にする。返信は親の下に 4 字深く出す。
/// 本文は改行で分けて字下げするだけで、Markdown は解釈しない。
fn comment_lines(list: &CommentListResponse) -> Vec<String> {
    if list.comments.is_empty() {
        return vec!["No comments".to_string()];
    }
    // API は親が新しい順で来る。読むときは古い順にする
    let mut threads: Vec<_> = list.comments.iter().collect();
    threads.sort_by_key(|thread| thread.created_at);
    let mut lines = Vec::new();
    for (index, thread) in threads.into_iter().enumerate() {
        if index > 0 {
            lines.push(String::new());
        }
        push_comment(
            &mut lines,
            0,
            &thread.user.name,
            thread.created_at,
            thread.body.as_deref(),
        );
        for reply in &thread.replies {
            push_comment(
                &mut lines,
                4,
                &reply.user.name,
                reply.created_at,
                reply.body.as_deref(),
            );
        }
    }
    lines
}

fn push_comment(
    lines: &mut Vec<String>,
    depth: usize,
    author: &str,
    created_at: DateTime<Utc>,
    body: Option<&str>,
) {
    let pad = " ".repeat(depth);
    // 作成者名の改行やタブで行が増える・列がずれると、別の発言に見える
    lines.push(format!(
        "{pad}{}\t{}",
        single_line(author),
        created_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    ));
    // 削除済みは本文が無い。CRLF の `\r` は端末で行頭へ戻る制御になるので落とす
    let body = body.unwrap_or("(deleted)").replace('\r', "");
    for line in body.split('\n') {
        lines.push(format!("{pad}  {line}"));
    }
}

/// 作成・取得・更新したタスクを人に見せる形にする。説明文のメンション印は `@今の名` に戻す
/// （コメントと同じ `payload::mentions::to_plain`）。
fn task_for_display(mut detail: TaskDetailResponse) -> TaskDetailResponse {
    detail.task.description = detail
        .task
        .description
        .map(|body| payload::mentions::to_plain(&body, &detail.mentions));
    detail
}

/// `tasks show` の出す形。既定は `@今の名` に戻す。`--raw` なら保存されたままの本文（印を含む）を出す。
/// 印のままの本文は、書き換えて `tasks update` へ戻しても、メンションが名の文字に落ちぬ。
/// `--json` でも同じに従う（`mentions` の表はどちらでも載る）。
fn task_for_show(detail: TaskDetailResponse, raw: bool) -> TaskDetailResponse {
    if raw {
        detail
    } else {
        task_for_display(detail)
    }
}

/// 一覧は説明文の `mentions` の表を持たぬので、印は id を出さぬ定型の句に落とす。
fn tasks_for_display(mut list: TaskListResponse) -> TaskListResponse {
    list.tasks.iter_mut().for_each(hide_mentions);
    list
}

/// 依存関係の応答も `mentions` の表を持たないので、一覧と同じく印を落とす。
fn relations_for_display(mut relations: TaskRelationsResponse) -> TaskRelationsResponse {
    relations.parent.iter_mut().for_each(hide_mentions);
    relations.subtasks.iter_mut().for_each(hide_mentions);
    for entry in relations.blocks.iter_mut().chain(&mut relations.blocked_by) {
        hide_mentions(&mut entry.task);
    }
    relations
}

fn hide_mentions(task: &mut TaskResponse) {
    let none = payload::mentions::MentionMap::new();
    task.description = task
        .description
        .take()
        .map(|body| payload::mentions::to_plain(&body, &none));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk_items(json: serde_json::Value) -> Result<Vec<BulkItem>> {
        parse_bulk_items(json)
    }

    #[test]
    fn bulk_status_prefers_the_element_then_the_flag_then_the_project_default() {
        assert_eq!(
            effective_status(Some("Doing"), Some("Todo")).as_deref(),
            Some("Doing")
        );
        assert_eq!(
            effective_status(None, Some("Todo")).as_deref(),
            Some("Todo")
        );
        assert_eq!(effective_status(None, None), None);

        let items = bulk_items(json!([{"title": "a"}, {"title": "b", "status": "Doing"}])).unwrap();
        let statuses: Vec<_> = items
            .into_iter()
            .enumerate()
            .map(|(i, item)| prepare_bulk_item(i, item, Some("Todo")).unwrap().status)
            .collect();
        assert_eq!(
            statuses,
            vec![Some("Todo".to_string()), Some("Doing".to_string())]
        );
    }

    #[test]
    fn bulk_failure_is_reported_at_the_failing_element_with_the_validation_exit_code() {
        let items = bulk_items(json!([
            {"title": "ok", "priority": "high"},
            {"title": "bad", "priority": "urgent-ish"},
            {"title": "never reached", "priority": "nope"}
        ]))
        .unwrap();
        let err = items
            .into_iter()
            .enumerate()
            .map(|(i, item)| prepare_bulk_item(i, item, None))
            .collect::<Result<Vec<_>>>()
            .map(|_| ())
            .unwrap_err();
        assert!(err.message.starts_with("tasks[1]: "), "{}", err.message);
        assert_eq!(err.exit_code, 2);
    }

    #[test]
    fn at_item_positions_the_failure_and_keeps_auth_and_transport_exit_codes() {
        let err = at_item(3, CliError::not_found("Label not found: x"));
        assert_eq!(err.message, "tasks[3]: Label not found: x");
        assert_eq!(err.exit_code, 2);
        assert_eq!(at_item(0, CliError::validation("x")).exit_code, 2);
        assert_eq!(at_item(0, CliError::http(401, "")).exit_code, 3);
        assert_eq!(at_item(0, CliError::http(403, "")).exit_code, 4);
        assert_eq!(at_item(0, CliError::http(500, "")).exit_code, 1);
    }

    #[test]
    fn bulk_input_must_be_a_non_empty_array_within_the_limit() {
        assert!(bulk_items(json!({"title": "a"})).is_err());
        assert!(bulk_items(json!([])).is_err());
        let many: Vec<_> = (0..101).map(|_| json!({"title": "a"})).collect();
        assert!(bulk_items(json!(many)).is_err());
        let max: Vec<_> = (0..100).map(|_| json!({"title": "a"})).collect();
        assert_eq!(bulk_items(json!(max)).unwrap().len(), 100);
    }

    #[test]
    fn bulk_elements_reject_unknown_keys_at_their_position() {
        // `description_file` は持たない。綴りの誤りも黙って捨てない
        let err = bulk_items(json!([
            {"title": "a"},
            {"title": "b", "description_file": "x.md"}
        ]))
        .unwrap_err();
        assert!(err.message.starts_with("tasks[1]: "), "{}", err.message);
        assert_eq!(err.exit_code, 2);
    }

    /// 追加した項目を「何も指定していない」状態にした更新本文。
    /// 既存の 4 項目だけを見るテストは、これを通して組み立てる。
    fn update_body(
        title: Option<&str>,
        description: Option<&str>,
        priority: Option<TaskPriority>,
    ) -> UpdateTaskRequest {
        let resolved = ResolvedFields::empty();
        let clears = TaskClearArgs::none();
        update_request(UpdateFields {
            title: title.map(Into::into),
            description: description.map(Into::into),
            status_id: None,
            priority,
            resolved: &resolved,
            clears: &clears,
            label_ids: None,
            is_archived: None,
        })
    }

    #[test]
    fn reads_priorities_in_the_form_the_api_documents() {
        assert_eq!(
            parse_priority("critical_fire").unwrap(),
            TaskPriority::CriticalFire
        );
        assert_eq!(parse_priority("Medium").unwrap(), TaskPriority::Medium);
    }

    #[test]
    fn rejects_an_unknown_priority_before_sending_it() {
        let err = parse_priority("urgent").unwrap_err();
        assert!(
            err.message.starts_with("unknown priority: urgent"),
            "{}",
            err.message
        );
        assert!(err.message.contains("critical_fire"), "{}", err.message);
        assert_eq!(err.exit_code, 2);
    }

    #[test]
    fn an_update_sends_the_description_when_it_is_given() {
        let body = update_body(None, Some("## 見出し\n\n本文"), None);
        let json = serde_json::to_value(&body).unwrap();

        assert_eq!(json["description"], "## 見出し\n\n本文");
        // 本文を渡しただけで解除が立ってはいけない
        assert_eq!(json["clear_description"], false);
        assert!(json["title"].is_null());
    }

    #[test]
    fn an_empty_description_is_refused_with_exit_code_2() {
        // BOM・ゼロ幅の文字は `trim` の対象外なので、別に空とみなす
        for empty in [
            "",
            " \n\t",
            "\u{feff}",
            "\u{feff}\r\n",
            "\u{200b}",
            " \u{feff}\u{200b}\u{200c}\u{200d}\u{2060}\n",
        ] {
            let err =
                check_description_not_empty(Some(empty), "Use --clear-description.").unwrap_err();
            assert_eq!(err.exit_code, 2);
            assert!(
                err.message.contains("--clear-description"),
                "{}",
                err.message
            );
        }
        assert!(check_description_not_empty(None, "").is_ok());
        assert!(check_description_not_empty(Some("x"), "").is_ok());
        // 対照: 中身があれば、BOM やゼロ幅の文字が付いていても通す
        assert!(check_description_not_empty(Some("\u{feff}x"), "").is_ok());
        assert!(check_description_not_empty(Some("\u{200b}本文"), "").is_ok());
    }

    /// 未指定のラベルで空配列を送ると、API 側は「全解除」と解釈する。
    #[test]
    fn an_update_touches_only_the_fields_that_were_given() {
        let body = update_body(Some("New"), None, None);
        let json = serde_json::to_value(&body).unwrap();

        assert_eq!(json["title"], "New");
        assert!(json["status_id"].is_null());
        assert!(json["label_ids"].is_null(), "{}", json["label_ids"]);
        assert!(json["custom_field_values"].is_null());
        assert!(json["is_archived"].is_null());
        // 解除は明示的な指定でしか起きない
        for key in [
            "clear_description",
            "clear_sprint_id",
            "clear_soft_deadline",
        ] {
            assert_eq!(json[key], false, "{key}");
        }
    }

    #[test]
    fn sends_a_priority_in_the_shape_the_request_body_expects() {
        // 一覧の絞り込み（クエリ）は snake_case、本文は enum の綴り。取り違えると 400 になる
        let body = update_body(None, None, Some(TaskPriority::CriticalFire));
        assert_eq!(
            serde_json::to_value(&body).unwrap()["priority"],
            "CriticalFire"
        );
        assert_eq!(TaskPriority::CriticalFire.to_value(), "critical_fire");
    }

    #[test]
    fn rejects_a_page_size_the_server_would_silently_round_down() {
        // 201 を頼むとサーバーは黙って 200 にする。気付けないままページを送ると行が飛ぶ
        assert_eq!(check_limit(1, MAX_LIST_LIMIT).unwrap(), 1);
        assert_eq!(check_limit(200, MAX_LIST_LIMIT).unwrap(), 200);
        for bad in [0, 201] {
            let err = check_limit(bad, MAX_LIST_LIMIT).unwrap_err();
            assert!(err.message.contains("between 1 and 200"), "{}", err.message);
            assert_eq!(err.exit_code, 2, "{bad}");
        }
        // 検索は別の上限を持つ
        assert_eq!(check_limit(100, MAX_SEARCH_LIMIT).unwrap(), 100);
        assert!(check_limit(101, MAX_SEARCH_LIMIT).is_err());
    }

    #[test]
    fn counts_pages_from_one() {
        assert_eq!(offset_for(1, 50).unwrap(), 0);
        assert_eq!(offset_for(2, 50).unwrap(), 50);
        assert_eq!(offset_for(3, 20).unwrap(), 40);
        assert_eq!(offset_for(0, 50).unwrap_err().exit_code, 2);
    }

    #[test]
    fn rejects_pages_whose_offset_exceeds_i64() {
        let max = i64::MAX as u64;
        // 上限ちょうどは通す
        assert_eq!(offset_for(max + 1, 1).unwrap(), max);
        for (page, limit) in [
            (max + 2, 1), // 上限の次
            (max + 2, 2), // 積が 2^64 になり、検査しないと 0 へ巻き戻る
            (u64::MAX, 200),
        ] {
            let err = offset_for(page, limit).unwrap_err();
            assert_eq!(err.exit_code, 2, "{page} x {limit}");
            assert!(
                err.message.contains("--page is too large"),
                "{}",
                err.message
            );
        }
    }

    /// 総数が 0 でもカーソルが残っていれば続きがある。文言そのものは
    /// `points_at_the_next_page_only_while_rows_remain` が押さえる。
    #[test]
    fn task_listing_uses_the_cursor_even_when_the_total_disagrees() {
        let tasks = TaskListResponse {
            matches: Default::default(),
            tasks: vec![],
            total: 0,
            next_cursor: Some("next".into()),
        };
        assert_eq!(
            listing_summary(&tasks, 1),
            "0 件表示 / 全 0 件（--page 2 で続き）"
        );
    }

    #[test]
    fn points_at_the_next_page_only_while_rows_remain() {
        // 既定の 50 件で切れていることに気付けないと、古いタスクを見落とす
        assert_eq!(
            page_summary(50, 181, 1, true),
            "50 件表示 / 全 181 件（--page 2 で続き）"
        );
        assert_eq!(page_summary(31, 181, 4, false), "31 件表示 / 全 181 件");
        assert_eq!(page_summary(0, 181, 9, false), "0 件表示 / 全 181 件");
        assert_eq!(page_summary(0, 0, 1, false), "0 件表示 / 全 0 件");
    }

    #[test]
    fn reads_the_sort_names_the_api_accepts_and_lists_them_when_wrong() {
        for sort in ["created_at_desc", "priority_asc", "deadline_asc"] {
            assert_eq!(parse_sort(sort).unwrap(), sort);
        }
        assert_eq!(parse_sort("DEADLINE_ASC").unwrap(), "deadline_asc");

        let err = parse_sort("due").unwrap_err();
        assert!(
            err.message.starts_with("unknown sort: due"),
            "{}",
            err.message
        );
        assert!(err.message.contains("created_at_desc"), "{}", err.message);
        assert_eq!(err.exit_code, 2);
    }

    /// 日付だけの指定は Web の日付ピッカーと同じ瞬間になること。
    ///
    /// frontend の `localDateInputToIso` は `2026-09-30` を `2026-09-30T00:00:00.000Z` に
    /// するので、CLI もその日の始まりで揃える。日の終わり（23:59:59）にすると、JST で
    /// 開いた Web に 10/1 08:59 と出て、指定した日付と 1 日ずれる。
    /// **コードだけを直すと、この期待値と理由が食い違って気付ける。**
    #[test]
    fn reads_a_bare_date_at_the_start_of_that_day() {
        let parsed = parse_deadline("--soft-deadline", "2026-09-30").unwrap();
        assert_eq!(parsed.to_rfc3339(), "2026-09-30T00:00:00+00:00");

        let exact = parse_deadline("--hard-deadline", "2026-09-30T12:00:00Z").unwrap();
        assert_eq!(exact.to_rfc3339(), "2026-09-30T12:00:00+00:00");

        // 別の時間帯で渡されても UTC に揃える
        let offset = parse_deadline("--hard-deadline", "2026-09-30T12:00:00+09:00").unwrap();
        assert_eq!(offset.to_rfc3339(), "2026-09-30T03:00:00+00:00");
    }

    #[test]
    fn rejects_a_deadline_that_is_not_a_date() {
        for bad in ["2026-13-01", "30/09/2026", "tomorrow", ""] {
            let err = parse_deadline("--soft-deadline", bad).unwrap_err();
            assert!(
                err.message.contains("--soft-deadline"),
                "{bad}: {}",
                err.message
            );
            assert_eq!(err.exit_code, 2, "{bad}");
        }
    }

    #[test]
    fn refuses_a_soft_deadline_that_is_not_earlier_than_the_hard_one() {
        let soft = parse_deadline("--soft-deadline", "2026-10-02").unwrap();
        let hard = parse_deadline("--hard-deadline", "2026-10-01").unwrap();

        assert!(check_deadline_order(Some(soft), Some(hard)).is_err());
        assert!(check_deadline_order(Some(hard), Some(soft)).is_ok());
        // API は同時刻も 400 にする。手前で同じ関係を弾く
        let err = check_deadline_order(Some(soft), Some(soft)).unwrap_err();
        assert!(err.message.contains("earlier than"), "{}", err.message);
        assert_eq!(err.exit_code, 2);
        assert!(check_deadline_order(Some(soft), None).is_ok());
        assert!(check_deadline_order(None, None).is_ok());
    }

    #[test]
    fn an_update_carries_the_resolved_fields_unchanged() {
        let resolved = ResolvedFields {
            soft_deadline: Some(parse_deadline("--soft-deadline", "2026-09-30").unwrap()),
            hard_deadline: Some(parse_deadline("--hard-deadline", "2026-10-31").unwrap()),
            estimated_minutes: Some(90),
            progress_pct: Some(40),
            parent_task_id: Some(uuid(7)),
            milestone_id: Some(uuid(8)),
            sprint_id: Some(uuid(9)),
            ..ResolvedFields::default()
        };
        let clears = TaskClearArgs::none();
        let body = update_request(UpdateFields {
            title: None,
            description: None,
            status_id: None,
            priority: None,
            resolved: &resolved,
            clears: &clears,
            label_ids: Some(vec![uuid(1)]),
            is_archived: Some(true),
        });

        assert_eq!(body.soft_deadline, resolved.soft_deadline);
        assert_eq!(body.hard_deadline, resolved.hard_deadline);
        assert_eq!(body.estimated_minutes, Some(90));
        assert_eq!(body.progress_pct, Some(40));
        assert_eq!(body.parent_task_id, Some(uuid(7)));
        assert_eq!(body.milestone_id, Some(uuid(8)));
        assert_eq!(body.sprint_id, Some(uuid(9)));
        assert_eq!(body.label_ids, Some(vec![uuid(1)]));
        assert_eq!(body.is_archived, Some(true));
    }

    #[test]
    fn raises_the_clear_flags_only_for_the_ones_that_were_asked_for() {
        let resolved = ResolvedFields::empty();
        let clears = TaskClearArgs {
            clear_sprint: true,
            ..TaskClearArgs::none()
        };
        let body = update_request(UpdateFields {
            title: None,
            description: None,
            status_id: None,
            priority: None,
            resolved: &resolved,
            clears: &clears,
            label_ids: None,
            is_archived: None,
        });
        let json = serde_json::to_value(&body).unwrap();

        assert_eq!(json["clear_sprint_id"], true);
        for key in [
            "clear_description",
            "clear_parent_task_id",
            "clear_milestone_id",
            "clear_soft_deadline",
            "clear_hard_deadline",
            "clear_estimated_minutes",
        ] {
            assert_eq!(json[key], false, "{key}");
        }
    }

    /// 抜粋は画面用の HTML。端末にタグや実体参照が出ると読めない。
    #[test]
    fn shows_a_search_snippet_as_plain_text() {
        assert_eq!(
            plain_snippet("…直す<em>ページ</em>ング&amp;検索…"),
            "…直すページング&検索…"
        );
        assert_eq!(
            plain_snippet("&lt;em&gt;タグ&lt;/em&gt; と &quot;引用&quot; と &#39;単引用&#39;"),
            "<em>タグ</em> と \"引用\" と '単引用'"
        );
        // 元テキストの `&lt;` は二重に escape されて届く。戻すのは 1 段だけ
        assert_eq!(plain_snippet("&amp;lt;"), "&lt;");
        // 実体参照でない `&` はそのまま残す
        assert_eq!(plain_snippet("A & B &notanentity;"), "A & B &notanentity;");
        assert_eq!(plain_snippet(""), "");
    }

    fn uuid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn comment_output_has_names_instead_of_mention_markers() {
        use payload::mentions::{MentionStatus, MentionedUser};
        let alice = Uuid::new_v4();
        let ghost = Uuid::new_v4();
        let comment = TaskCommentResponse {
            id: Uuid::new_v4(),
            task_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            body: format!("<@{alice}> と <@{ghost}> へ"),
            mentions: [(
                alice,
                MentionedUser {
                    status: MentionStatus::Member.into(),
                    name: Some("alice".into()),
                    avatar_url: None,
                },
            )]
            .into(),
            parent_comment_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            deleted_at: None,
            members_only: false,
        };

        let shown = comment_for_display(comment);

        assert_eq!(shown.body, "@alice と @（不明な利用者） へ");
        let out = crate::output::render(&shown, crate::output::OutputOptions::new(true));
        assert!(!out.contains("<@"), "{out}");
    }

    fn task_detail_with(
        description: &str,
        mentions: serde_json::Value,
    ) -> payload::tasks::TaskDetailResponse {
        serde_json::from_value(json!({
            "id": "22222222-2222-4222-8222-222222222222",
            "project_id": "11111111-1111-4111-8111-111111111111",
            "seq_id": 7,
            "title": "Golden task",
            "description": description,
            "status_id": "33333333-3333-4333-8333-333333333333",
            "priority": "Medium",
            "progress_pct": 0,
            "parent_task_id": null,
            "milestone_id": null,
            "sprint_id": null,
            "soft_deadline": null,
            "hard_deadline": null,
            "planned_start_on": null,
            "estimated_minutes": null,
            "is_archived": false,
            "created_by": null,
            "assignees": [],
            "labels": [],
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "completed_at": null,
            "deleted_at": null,
            "custom_field_values": [],
            "mentions": mentions,
        }))
        .unwrap()
    }

    fn project_for(key: &str) -> ProjectResponse {
        serde_json::from_value(json!({
            "id": "11111111-1111-4111-8111-111111111111",
            "name": "App",
            "description": "",
            "tenant_id": "99999999-9999-4999-8999-999999999999",
            "icon_emoji": null,
            "icon_url": null,
            "key": key,
            "is_personal": false,
            "personal_owner_id": null,
            "inherit_tenant_members": true,
        }))
        .unwrap()
    }

    #[test]
    fn a_created_task_starts_with_the_key_and_url_and_keeps_every_other_field() {
        let project = project_for("APP");
        let detail = task_detail_with("説明", json!({}));
        let plain = serde_json::to_value(&detail).unwrap();

        let created = CreatedTask::new(&project, None, detail);
        let value = serde_json::to_value(&created).unwrap();
        let object = value.as_object().unwrap();

        assert_eq!(object["key"], "APP-7");
        assert!(object["url"].is_null());
        // 今までの項目は 1 つも欠けず、値も同じ
        for (name, field) in plain.as_object().unwrap() {
            assert_eq!(&object[name], field, "{name}");
        }
        assert_eq!(object.len(), plain.as_object().unwrap().len() + 2);
        // 並びは key・url が先
        let text = serde_json::to_string(&created).unwrap();
        assert!(text.starts_with(r#"{"key":"APP-7","url":null,"#), "{text}");
        assert_eq!(created.line(), "APP-7");
    }

    #[test]
    fn bulk_created_lines_have_the_key_url_and_title_with_an_empty_url_column_when_unknown() {
        let project = project_for("APP");
        let with_url = CreatedTask {
            url: Some("https://h/acme/projects/APP/tasks/APP-7".into()),
            ..CreatedTask::new(&project, None, task_detail_with("", json!({})))
        };
        let without_url = CreatedTask::new(&project, None, task_detail_with("", json!({})));
        assert_eq!(
            with_url.line(),
            "APP-7\thttps://h/acme/projects/APP/tasks/APP-7"
        );

        let lines = bulk_created_lines(&CreatedTasks {
            tasks: vec![with_url, without_url],
        });

        assert_eq!(
            lines,
            vec![
                "APP-7\thttps://h/acme/projects/APP/tasks/APP-7\tGolden task",
                "APP-7\t\tGolden task",
            ]
        );
    }

    #[test]
    fn bulk_created_titles_are_single_line() {
        let mut task = task_detail_with("", json!({}));
        task.task.title = "first\tsecond\nthird\rfourth".into();
        let lines = bulk_created_lines(&CreatedTasks {
            tasks: vec![CreatedTask::new(&project_for("APP"), None, task)],
        });
        assert_eq!(lines, ["APP-7\t\tfirst second third fourth"]);
    }

    #[test]
    fn task_list_fields_match_the_response_type() {
        // CLI が足す項目
        const COMPUTED: [&str; 3] = ["key", "url", "status"];
        let detail = task_detail_with("", json!({}));
        let serialized = serde_json::to_value(&detail.task).unwrap();
        let mut expected: Vec<String> = COMPUTED.iter().map(|name| name.to_string()).collect();
        expected.extend(serialized.as_object().unwrap().keys().cloned());
        expected.sort();
        let mut actual: Vec<String> = TASK_LIST_FIELDS
            .iter()
            .map(|name| name.to_string())
            .collect();
        actual.sort();
        assert_eq!(
            actual, expected,
            "TaskResponse の項目が増減したら TASK_LIST_FIELDS を直す"
        );
    }

    #[test]
    fn an_unknown_list_field_is_refused_with_the_available_ones() {
        let err = check_list_fields(&["key".into(), "titel".into()]).unwrap_err();
        assert_eq!(err.exit_code, 2);
        assert!(
            err.message.contains("Unknown JSON field: titel"),
            "{}",
            err.message
        );
        assert!(err.message.contains("Available fields:"), "{}", err.message);
        assert!(err.message.contains("key"), "{}", err.message);
        assert!(check_list_fields(&["key".into(), "title".into(), "status".into()]).is_ok());
    }

    fn listed(tasks: Vec<serde_json::Value>) -> TaskListResponse {
        serde_json::from_value(json!({ "tasks": tasks, "total": 1, "next_cursor": null })).unwrap()
    }

    fn task_json(title: &str) -> serde_json::Value {
        let mut task = serde_json::to_value(task_detail_with("本文", json!({})).task).unwrap();
        task["title"] = json!(title);
        task
    }

    #[test]
    fn picked_fields_come_out_in_the_requested_order_and_only_those() {
        let project = project_for("APP");
        let list = listed(vec![task_json("題")]);
        let fields: Vec<String> = ["title", "key", "status", "url", "title"]
            .iter()
            .map(|name| name.to_string())
            .collect();

        let out = picked_listing(&project, &list, &fields, &[], None);
        let text = serde_json::to_string(&out).unwrap();

        // 状態が一覧に無ければ null。URL が引けなければ null。重複は 1 回だけ
        assert_eq!(
            text,
            r#"{"tasks":[{"title":"題","key":"APP-7","status":null,"url":null}],"total":1,"next_cursor":null}"#
        );
    }

    #[test]
    fn the_listing_with_keys_is_the_plain_listing_plus_a_key() {
        let project = project_for("APP");
        let list = listed(vec![task_json("題")]);

        let mut with_keys = serde_json::to_value(listing_with_keys(&project, &list)).unwrap();
        for task in with_keys["tasks"].as_array_mut().unwrap() {
            assert_eq!(task["key"], "APP-7");
            task.as_object_mut().unwrap().remove("key");
        }

        assert_eq!(with_keys, serde_json::to_value(&list).unwrap());
    }

    #[test]
    fn a_table_row_has_no_description_and_stays_on_one_line() {
        let project = project_for("APP");
        let mut task = task_json("1 行目\n2 行目\tタブ");
        task["labels"] = json!([{
            "id": "dddddddd-dddd-4ddd-8ddd-dddddddddddd", "name": "a\nb", "description": "",
            "color": "#112233", "icon_url": null, "project_id": null,
        }]);
        let list = listed(vec![task]);

        let row = task_row(&project, &list.tasks[0], &[]);

        assert!(!row.contains("本文"), "{row}");
        assert_eq!(row.lines().count(), 1, "{row:?}");
        assert_eq!(row.split('\t').count(), 5, "{row:?}");
        assert!(row.starts_with("APP-7\t"), "{row}");
        assert!(row.contains("\t1 行目 2 行目 タブ\ta b\t"), "{row:?}");
    }

    #[test]
    fn task_show_prints_attachments() {
        // `attachments` が無い応答（古いサーバー）も読める
        let without = task_detail_with("説明", json!({}));
        assert!(without.attachments.is_empty());

        let file_id = Uuid::new_v4();
        let mut value = serde_json::to_value(&without).unwrap();
        value["attachments"] = json!([{
            "id": Uuid::new_v4(),
            "drive_file_id": file_id,
            "name": "spec.pdf",
            "mime_type": "application/pdf",
            "size": 1024,
            "url": format!("/v1/drive/files/{file_id}/content"),
            "created_at": "2026-01-02T00:00:00Z",
            "source": "manual",
        }]);
        let detail: payload::tasks::TaskDetailResponse = serde_json::from_value(value).unwrap();
        let shown = task_for_show(detail, false);

        for json_mode in [false, true] {
            let out = crate::output::render(&shown, OutputOptions::new(json_mode));
            assert!(out.contains("spec.pdf"), "{out}");
            assert!(out.contains("/v1/drive/files/"), "{out}");
        }
    }

    #[test]
    fn task_output_has_names_instead_of_description_mention_markers() {
        let alice = Uuid::new_v4();
        let former = Uuid::new_v4();
        let stranger = Uuid::new_v4();
        let detail = task_detail_with(
            &format!("<@{alice}> と <@{former}> と <@{stranger}> へ"),
            json!({
                alice.to_string(): { "status": "member", "name": "alice", "avatar_url": null },
                // 外れた者でも名前が引ければ名で出る。引けぬ者は定型の句
                former.to_string(): { "status": "outside", "name": "former", "avatar_url": null },
                stranger.to_string(): { "status": "outside", "name": null, "avatar_url": null },
            }),
        );

        let shown = task_for_display(detail);

        assert_eq!(
            shown.task.description.as_deref(),
            Some("@alice と @former と @（このプロジェクトの外の利用者） へ")
        );
        // 出力に印が残らぬこと（`mentions` の表は id → 名前の対応として残るが、本文には id が出ない）
        let out = crate::output::render(&shown, crate::output::OutputOptions::new(true));
        assert!(!out.contains("<@"), "{out}");
    }

    #[test]
    fn task_show_raw_keeps_markers_and_default_shows_names() {
        let alice = Uuid::new_v4();
        let body = format!("<@{alice}> へ確認");
        let table = json!({
            alice.to_string(): { "status": "member", "name": "alice", "avatar_url": null },
        });

        let raw = task_for_show(task_detail_with(&body, table.clone()), true);
        assert_eq!(raw.task.description.as_deref(), Some(body.as_str()));
        let out = crate::output::render(&raw, crate::output::OutputOptions::new(true));
        assert!(out.contains(&format!("<@{alice}>")), "{out}");

        let shown = task_for_show(task_detail_with(&body, table), false);
        assert_eq!(shown.task.description.as_deref(), Some("@alice へ確認"));
    }

    #[test]
    fn task_list_output_never_shows_a_description_marker_or_id() {
        let alice = Uuid::new_v4();
        let one = task_detail_with(&format!("<@{alice}> 確認"), json!({}));
        let list = TaskListResponse {
            matches: Default::default(),
            tasks: vec![one.task],
            total: 1,
            next_cursor: None,
        };

        let shown = tasks_for_display(list);

        // 一覧は表を持たぬので、名は出さず定型の句に落とす（id は出ない）
        assert_eq!(
            shown.tasks[0].description.as_deref(),
            Some("@（不明な利用者） 確認")
        );
    }

    #[test]
    fn relation_lines_carry_the_relation_id_and_never_a_description_marker() {
        let task = |seq_id: i32, title: &str| {
            let mut task = task_json(title);
            task["seq_id"] = json!(seq_id);
            task["description"] = json!(format!("<@{}> 確認", uuid(5)));
            task
        };
        let entry = |seq_id: i32, title: &str, id: u128| {
            let mut task = task(seq_id, title);
            task["relation_id"] = json!(uuid(id));
            task
        };
        let relations = relations_for_display(
            serde_json::from_value(json!({
                "parent": task(1, "親"),
                "subtasks": [task(2, "子")],
                "blocks": [entry(3, "後\tタブ", 30)],
                "blocked_by": [entry(4, "先", 40)],
            }))
            .unwrap(),
        );

        let out = serde_json::to_string(&relations).unwrap();
        assert!(!out.contains("<@"), "{out}");
        assert_eq!(
            relation_lines(&project_for("APP"), &relations),
            [
                "parent\tAPP-1\t-\t親".to_string(),
                "subtask\tAPP-2\t-\t子".to_string(),
                format!("blocks\tAPP-3\t{}\t後 タブ", uuid(30)),
                format!("blocked_by\tAPP-4\t{}\t先", uuid(40)),
            ]
        );

        let empty = json!({ "parent": null, "subtasks": [], "blocks": [], "blocked_by": [] });
        assert_eq!(
            relation_lines(&project_for("APP"), &serde_json::from_value(empty).unwrap()),
            ["No relations"]
        );
    }

    fn linked_pull_request(id: u128, repo: &str, number: i32) -> serde_json::Value {
        let (owner, name) = repo.rsplit_once('/').unwrap();
        json!({
            "id": uuid(id),
            "project_id": uuid(100),
            "host": "github",
            "host_url": "https://github.com",
            "repo_owner": owner,
            "repo_name": name,
            "number": number,
            "title": "t",
            "author_handle": "",
            "state": "open",
            "html_url": format!("https://github.com/{repo}/pull/{number}"),
            "merged_at": null,
            "merge_effects_processed_at": null,
            "commits_complete": false,
            "sources": ["manual"],
            "closes": false,
            "role": "mention",
            "head_branch": null,
            "unresolved": null,
        })
    }

    fn forge_with(
        repository: Option<&str>,
        pull_requests: Vec<serde_json::Value>,
    ) -> TaskForgeResponse {
        let repository = repository.map(|repo| {
            let (owner, name) = repo.rsplit_once('/').unwrap();
            json!({
                "host": "github",
                "host_url": "https://github.com",
                "repo_owner": owner,
                "repo_name": name,
                "html_url": format!("https://github.com/{repo}"),
            })
        });
        serde_json::from_value(json!({
            "pull_requests": pull_requests,
            "commits": [],
            "branches": [],
            "repository": repository,
        }))
        .unwrap()
    }

    #[test]
    fn unlink_picks_the_linked_pull_request_with_that_number() {
        let forge = forge_with(
            Some("acme/app"),
            vec![
                linked_pull_request(1, "acme/app", 87),
                linked_pull_request(2, "acme/app", 88),
            ],
        );
        assert_eq!(
            pick_linked_pull_request(&forge, 88, "APP-7").unwrap().id,
            uuid(2)
        );

        let err = pick_linked_pull_request(&forge, 99, "APP-7").unwrap_err();
        assert_eq!(err.exit_code, 5);
        assert!(
            err.message.contains("#99 is not linked to APP-7"),
            "{}",
            err.message
        );
    }

    /// 同じ番号が別リポジトリにもあれば、リンクと同じく現在の連携先を選ぶ。
    /// 選べなければ黙って片方を外さず、候補を並べて断る。
    #[test]
    fn unlink_prefers_the_current_repository_and_refuses_to_guess_otherwise() {
        let both = || {
            vec![
                linked_pull_request(1, "acme/old", 12),
                linked_pull_request(2, "acme/app", 12),
            ]
        };
        let current = forge_with(Some("acme/app"), both());
        assert_eq!(
            pick_linked_pull_request(&current, 12, "APP-7").unwrap().id,
            uuid(2)
        );

        for repository in [None, Some("acme/other")] {
            let err =
                pick_linked_pull_request(&forge_with(repository, both()), 12, "APP-7").unwrap_err();
            assert_eq!(err.exit_code, 2, "{repository:?}");
            assert!(
                err.message.contains("acme/old#12, acme/app#12"),
                "{}",
                err.message
            );
        }
    }

    #[test]
    fn shows_a_linked_pull_request_on_one_line() {
        let mut pull_request: TaskForgePullRequest =
            serde_json::from_value(linked_pull_request(1, "acme/app", 87)).unwrap();
        pull_request.closes = true;
        pull_request.sources = vec![
            entity::forge_pull_request_links::LinkSource::Body.into(),
            entity::forge_pull_request_links::LinkSource::Manual.into(),
        ];
        assert_eq!(
            format_pull_request(&pull_request),
            "acme/app#87\topen\tcloses\tbody,manual\tt"
        );
    }

    const ALICE: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

    fn comment_user(name: &str) -> serde_json::Value {
        json!({ "id": ALICE, "name": name, "account_kind": "human", "avatar_url": null })
    }

    fn comment_node(
        name: &str,
        body: Option<&str>,
        at: &str,
        replies: serde_json::Value,
    ) -> serde_json::Value {
        json!({
            "id": Uuid::new_v4(),
            "user": comment_user(name),
            "body": body,
            "replies": replies,
            "created_at": at,
            "updated_at": at,
            "is_deleted": body.is_none(),
        })
    }

    fn comment_list(
        comments: Vec<serde_json::Value>,
        mentions: serde_json::Value,
    ) -> CommentListResponse {
        serde_json::from_value(json!({ "comments": comments, "mentions": mentions })).unwrap()
    }

    #[test]
    fn comments_are_listed_oldest_first_with_replies_indented() {
        // API は親が新しい順で来る
        let list = comment_list(
            vec![
                comment_node("bob", Some("新しい"), "2026-01-03T00:00:00Z", json!([])),
                comment_node(
                    "alice",
                    Some("1 行目\n2 行目"),
                    "2026-01-02T03:04:05Z",
                    json!([{
                        "id": Uuid::new_v4(),
                        "user": comment_user("carol"),
                        "body": "返信",
                        "created_at": "2026-01-02T04:00:00Z",
                        "updated_at": "2026-01-02T04:00:00Z",
                        "is_deleted": false,
                    }]),
                ),
            ],
            json!({}),
        );

        assert_eq!(
            comment_lines(&list),
            vec![
                "alice\t2026-01-02T03:04:05Z",
                "  1 行目",
                "  2 行目",
                "    carol\t2026-01-02T04:00:00Z",
                "      返信",
                "",
                "bob\t2026-01-03T00:00:00Z",
                "  新しい",
            ]
        );
    }

    /// 作成者名の改行・タブは 1 行に畳み、本文の CRLF の `\r` は落とす。
    #[test]
    fn comment_lines_keep_one_line_per_author_and_drop_carriage_returns() {
        let list = comment_list(
            vec![comment_node(
                "al\nice\tx",
                Some("1 行目\r\n2 行目\r"),
                "2026-01-02T00:00:00Z",
                json!([]),
            )],
            json!({}),
        );

        assert_eq!(
            comment_lines(&list),
            vec!["al ice x\t2026-01-02T00:00:00Z", "  1 行目", "  2 行目",]
        );
    }

    #[test]
    fn a_deleted_comment_shows_a_placeholder_and_an_empty_list_says_so() {
        let list = comment_list(
            vec![comment_node(
                "alice",
                None,
                "2026-01-02T00:00:00Z",
                json!([]),
            )],
            json!({}),
        );
        assert_eq!(
            comment_lines(&list),
            vec!["alice\t2026-01-02T00:00:00Z", "  (deleted)"]
        );
        assert_eq!(
            comment_lines(&comment_list(vec![], json!({}))),
            vec!["No comments"]
        );
    }

    #[test]
    fn comment_list_output_has_names_instead_of_mention_markers() {
        let ghost = Uuid::new_v4();
        let list = comment_list(
            vec![comment_node(
                "bob",
                Some(&format!("<@{ALICE}> へ")),
                "2026-01-02T00:00:00Z",
                json!([{
                    "id": Uuid::new_v4(),
                    "user": comment_user("carol"),
                    "body": format!("<@{ghost}> も"),
                    "created_at": "2026-01-02T01:00:00Z",
                    "updated_at": "2026-01-02T01:00:00Z",
                    "is_deleted": false,
                }]),
            )],
            json!({ ALICE: { "status": "member", "name": "alice", "avatar_url": null } }),
        );

        let shown = comments_for_display(list);

        assert_eq!(shown.comments[0].body.as_deref(), Some("@alice へ"));
        assert_eq!(
            shown.comments[0].replies[0].body.as_deref(),
            Some("@（不明な利用者） も")
        );
        let out = crate::output::render(&shown, crate::output::OutputOptions::new(true));
        assert!(!out.contains("<@"), "{out}");
    }
}
