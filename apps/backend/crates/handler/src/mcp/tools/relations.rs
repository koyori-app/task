//! タスクの依存関係の一覧・追加・削除。

use axum::http::request::Parts;
use payload::tasks::AddRelationRequest;
use rmcp::{
    ErrorData,
    handler::server::{common::Extension, wrapper::Parameters},
    model::CallToolResult,
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::super::inner::{InnerApi, ToolFailure};
use super::super::resolve;
use super::{TaskArgs, TaskMcp, TaskPath, blank_as_none, finish, parse_uuid, to_body};

#[derive(Deserialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum RelationType {
    Blocks,
    BlockedBy,
}

impl RelationType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Blocks => "blocks",
            Self::BlockedBy => "blocked_by",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct AddTaskRelationArgs {
    /// Task ref (KEY-N or UUID)
    task: String,
    /// The other task (KEY-N or UUID). Must be in the same project
    target: String,
    /// blocks: task blocks target. blocked_by: target blocks task
    #[serde(rename = "type")]
    relation_type: RelationType,
    /// Project key or UUID. Required when `task` is a UUID; ignored when `task` is KEY-N
    #[serde(default, deserialize_with = "blank_as_none")]
    project: Option<String>,
    /// Tenant name or UUID. Only needed when the token is bound to more than one tenant
    #[serde(default, deserialize_with = "blank_as_none")]
    tenant: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct RemoveTaskRelationArgs {
    /// Task ref (KEY-N or UUID)
    task: String,
    /// relation_id (UUID) of an entry in blocks or blocked_by of list_task_relations
    relation_id: String,
    /// Project key or UUID. Required when `task` is a UUID; ignored when `task` is KEY-N
    #[serde(default, deserialize_with = "blank_as_none")]
    project: Option<String>,
    /// Tenant name or UUID. Only needed when the token is bound to more than one tenant
    #[serde(default, deserialize_with = "blank_as_none")]
    tenant: Option<String>,
}

/// 相手のタスクの UUID。UUID はそのまま使い、何も呼ばない。`KEY-N` は `task` と同じ規則で引き、
/// 別のプロジェクトの相手は断る（API は同じプロジェクトの相手しか受けない）
async fn target_task_id(
    api: &InnerApi,
    path: &TaskPath,
    target: &str,
) -> Result<Uuid, ToolFailure> {
    if let resolve::TaskRef::Uuid(uuid) = resolve::parse_task_ref(target)? {
        return Ok(uuid);
    }
    let (project_id, task_id) = resolve::task_location(api, &path.tenant_id, target, None).await?;
    // 利用者が渡した UUID は綴りが揺れる（大文字など）ので、文字列では比べない
    if parse_uuid("project", &project_id)? != parse_uuid("project", &path.project_id)? {
        return Err(ToolFailure::new(format!(
            "target must be in the same project as task: {target}"
        )));
    }
    let other = TaskPath {
        tenant_id: path.tenant_id.clone(),
        project_id,
        task_id,
    };
    let found = api.get(&other.segments(&[]), &[]).await?;
    parse_uuid("target", found["id"].as_str().unwrap_or_default())
}

impl TaskMcp {
    async fn run_add_task_relation(
        &self,
        parts: &Parts,
        args: AddTaskRelationArgs,
    ) -> Result<Value, ToolFailure> {
        // 参照の形の誤りは、何も呼ぶ前に返す
        resolve::parse_task_ref(&args.target)?;
        let api = self.inner(parts)?;
        let path = TaskPath::resolve(
            &api,
            args.tenant.as_deref(),
            &args.task,
            args.project.as_deref(),
        )
        .await?;
        let body = to_body(&AddRelationRequest {
            relation_type: args.relation_type.as_str().to_string(),
            target_task_id: target_task_id(&api, &path, &args.target).await?,
        })?;
        api.post(&path.segments(&["relations"]), &body).await
    }

    async fn run_remove_task_relation(
        &self,
        parts: &Parts,
        args: RemoveTaskRelationArgs,
    ) -> Result<Value, ToolFailure> {
        let relation_id = parse_uuid("relation_id", &args.relation_id)?.to_string();
        let api = self.inner(parts)?;
        let path = TaskPath::resolve(
            &api,
            args.tenant.as_deref(),
            &args.task,
            args.project.as_deref(),
        )
        .await?;
        api.delete(&path.segments(&["relations", &relation_id]))
            .await
    }
}

#[tool_router(router = relations_router, vis = "pub(super)")]
impl TaskMcp {
    #[tool(
        description = "List the relations of a task: parent, subtasks, blocks (tasks it blocks) and blocked_by (tasks that block it). Entries of blocks and blocked_by carry the relation_id that remove_task_relation takes. Needs the read:task scope.",
        annotations(read_only_hint = true)
    )]
    async fn list_task_relations(
        &self,
        Parameters(args): Parameters<TaskArgs>,
        Extension(parts): Extension<Parts>,
    ) -> Result<CallToolResult, ErrorData> {
        finish(self.run_task_get(&parts, args, &["relations"]).await)
    }

    #[tool(
        description = "Add a blocking relation between two tasks of the same project. type blocks: task blocks target; blocked_by: target blocks task. A duplicate or a cycle is refused with 409. Needs the write:task scope; a target given as KEY-N also needs read:project."
    )]
    async fn add_task_relation(
        &self,
        Parameters(args): Parameters<AddTaskRelationArgs>,
        Extension(parts): Extension<Parts>,
    ) -> Result<CallToolResult, ErrorData> {
        finish(self.run_add_task_relation(&parts, args).await)
    }

    #[tool(
        description = "Remove a blocking relation of a task by the relation_id from list_task_relations. The tasks themselves, and parent and subtask links, are kept. Needs the write:task scope."
    )]
    async fn remove_task_relation(
        &self,
        Parameters(args): Parameters<RemoveTaskRelationArgs>,
        Extension(parts): Extension<Parts>,
    ) -> Result<CallToolResult, ErrorData> {
        finish(self.run_remove_task_relation(&parts, args).await)
    }
}
