use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;

pub fn tenant_forgejo_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::<AppState>::new()
        .routes(routes!(crate::handlers::forgejo::start_forgejo_authorize))
        .routes(routes!(
            crate::handlers::forgejo::get_forgejo_integration,
            crate::handlers::forgejo::delete_forgejo_integration
        ))
        .routes(routes!(crate::handlers::forgejo::list_forgejo_repositories))
        .routes(routes!(
            crate::handlers::forgejo::connect_forgejo_repository
        ))
        .routes(routes!(crate::handlers::forgejo::import_forgejo_issues))
}

pub fn public_forgejo_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::<AppState>::new()
        .routes(routes!(crate::handlers::forgejo::forgejo_callback))
        .routes(routes!(crate::handlers::forgejo::forgejo_webhook))
        .routes(routes!(
            crate::handlers::forgejo_snippets::get_forgejo_snippet
        ))
}
