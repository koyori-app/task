use axum::extract::DefaultBodyLimit;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;

pub fn tenant_gitlab_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::<AppState>::new()
        .routes(routes!(crate::handlers::gitlab::start_gitlab_authorize))
        .routes(routes!(
            crate::handlers::gitlab::get_gitlab_integration,
            crate::handlers::gitlab::delete_gitlab_integration
        ))
        .routes(routes!(crate::handlers::gitlab::list_gitlab_projects))
        .routes(routes!(crate::handlers::gitlab::connect_gitlab_project))
        .routes(routes!(crate::handlers::gitlab::import_gitlab_issues))
        .routes(routes!(
            crate::handlers::gitlab::start_gitlab_left_webhook_removal
        ))
}

pub fn public_gitlab_routes() -> OpenApiRouter<AppState> {
    // 受け口の本文の上限を、既定に頼らず明に書く（GitHub・Forgejo の受け口の既定 2 MB に揃える）
    let webhook = OpenApiRouter::<AppState>::new()
        .routes(routes!(crate::handlers::gitlab::gitlab_webhook))
        .layer(DefaultBodyLimit::max(
            service::gitlab::webhook::MAX_BODY_BYTES,
        ));
    OpenApiRouter::<AppState>::new()
        .routes(routes!(crate::handlers::gitlab::gitlab_callback))
        .routes(routes!(
            crate::handlers::gitlab_snippets::get_gitlab_snippet
        ))
        .merge(webhook)
}
