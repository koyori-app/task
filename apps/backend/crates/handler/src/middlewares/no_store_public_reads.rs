//! 公開読み取りの対象応答に `Cache-Control: no-store` を付ける。
//!
//! 公開範囲は解除するとすぐ変わるので、304 やクライアント・プロキシのキャッシュで旧い内容を
//! 復元させない。登録済みのパステンプレート（`MatchedPath`）で対象を判定し、生 URL の
//! 部分一致では判定しない。抽出エラーの応答にも掛ける。ハンドラーが `Cache-Control` を
//! 決めた応答（Drive の本体の配信）は、その値を残す。

use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderValue, Method, header},
    middleware::Next,
    response::Response,
};

/// 公開の読み取りが成立しうる GET のパステンプレート。
pub const PUBLIC_READ_PATHS: &[&str] = &[
    "/v1/tenants/{tenant_id}/projects/{id}",
    "/v1/tenants/{tenant_id}/projects/{project_id}/statuses",
    "/v1/tenants/{tenant_id}/projects/{project_id}/labels",
    "/v1/tenants/{tenant_id}/projects/{project_id}/custom-fields",
    "/v1/tenants/{tenant_id}/projects/{project_id}/milestones",
    "/v1/tenants/{tenant_id}/projects/{project_id}/milestones/{id}",
    "/v1/tenants/{tenant_id}/projects/{project_id}/sprints",
    "/v1/tenants/{tenant_id}/projects/{project_id}/sprints/{id}",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/relations",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/assignees",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/activities",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/attachments",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge",
    "/v1/tenants/{tenant_id}/projects/{project_id}/tasks/search",
    "/v1/tenants/{tenant_id}/projects/{project_id}/task-views",
    "/v1/tenants/{tenant_id}/projects/{project_id}/reviews",
    "/v1/tenants/{tenant_id}/projects/{project_id}/reviews/summary",
    "/v1/tenants/{tenant_id}/projects/{project_id}/reviews/pull-requests",
    "/v1/tenants/{tenant_id}/projects/{project_id}/reviews/{id}",
    "/v1/tenants/{tenant_id}/projects/{project_id}/review-findings",
    "/v1/drive/files/{id}/content",
    "/v1/public/{display_id}/projects/{key}",
    "/v1/public/{display_id}/tasks/{task_ref}",
];

pub async fn no_store_public_reads(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let matched = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let mut response = next.run(request).await;
    if matches!(method, Method::GET | Method::HEAD)
        && matched
            .as_deref()
            .is_some_and(|path| PUBLIC_READ_PATHS.contains(&path))
    {
        response
            .headers_mut()
            .entry(header::CACHE_CONTROL)
            .or_insert(HeaderValue::from_static("no-store"));
    }
    response
}
