use axum::extract::DefaultBodyLimit;
use tower_http::limit::RequestBodyLimitLayer;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;
use service::drive::DriveConfig;

pub fn tenant_folder_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::<AppState>::new()
        .routes(routes!(crate::handlers::drive_folders::list_folders))
        .routes(routes!(crate::handlers::drive_folders::create_folder))
        .routes(routes!(crate::handlers::drive_folders::update_folder))
        .routes(routes!(crate::handlers::drive_folders::delete_folder))
        .routes(routes!(crate::handlers::drive_folders::list_shares))
        .routes(routes!(crate::handlers::drive_folders::create_share))
        .routes(routes!(crate::handlers::drive_folders::delete_share))
}

pub fn tenant_drive_routes() -> OpenApiRouter<AppState> {
    // multipart の枠（境界・ヘッダー）の分だけファイル上限より広げる（アバターと同じ 64 KiB）。
    // ファイル本体と本文更新の上限 `upload_max_bytes` は各ハンドラーが実測で守る
    let body_limit = DriveConfig::from_env().upload_max_bytes as usize + 64 * 1024;

    OpenApiRouter::<AppState>::new()
        .routes(routes!(
            crate::handlers::drive_files::list_files,
            crate::handlers::drive_files::upload_file,
        ))
        .routes(routes!(crate::handlers::drive_files::get_drive_usage))
        .routes(routes!(crate::handlers::drive_files::update_drive_quota))
        .routes(routes!(crate::handlers::drive_files::get_file))
        .routes(routes!(crate::handlers::drive_files::list_file_tasks))
        .routes(routes!(crate::handlers::drive_files::update_file))
        .routes(routes!(crate::handlers::drive_files::update_file_content))
        .routes(routes!(crate::handlers::drive_files::delete_file))
        .routes(routes!(
            crate::handlers::drive_revisions::list_file_revisions
        ))
        .routes(routes!(crate::handlers::drive_revisions::get_file_revision))
        // Multipart / Json は axum 既定の 2 MB 上限も別に掛かるので、同じ値まで広げる
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(RequestBodyLimitLayer::new(body_limit))
        .merge(collab_routes())
}

/// 共同編集の経路。状態（8 MiB）を base64 にした JSON が載る大きさにする。
/// 各上限（更新・状態・Markdown・awareness）はハンドラーが実測で守る
fn collab_routes() -> OpenApiRouter<AppState> {
    const COLLAB_BODY_LIMIT: usize = 12 << 20;
    OpenApiRouter::<AppState>::new()
        .routes(routes!(
            crate::handlers::drive_collab::get_collab_state,
            crate::handlers::drive_collab::init_collab,
        ))
        .routes(routes!(crate::handlers::drive_collab::post_collab_update))
        .routes(routes!(
            crate::handlers::drive_collab::post_collab_awareness
        ))
        .routes(routes!(crate::handlers::drive_collab::flush_collab))
        .routes(routes!(crate::handlers::drive_collab::stream_collab_events))
        .layer(DefaultBodyLimit::max(COLLAB_BODY_LIMIT))
        .layer(RequestBodyLimitLayer::new(COLLAB_BODY_LIMIT))
}

pub fn public_routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::<AppState>::new()
        .routes(routes!(
            crate::handlers::drive_folders::get_public_share_folder
        ))
        .routes(routes!(
            crate::handlers::drive_folders::list_public_share_files
        ))
        .routes(routes!(crate::handlers::drive_files::get_file_content))
}
