// 統合テストは単一バイナリに集約する（リンク回数と tests/common の重複コンパイルを減らす）。
// 新しいテストファイルはこのディレクトリに置き、ここに mod 宣言を追加する。
#[path = "../common/mod.rs"]
mod common;

mod admin_audit_logs_integration;
mod admin_auth_methods_integration;
mod admin_tenants_integration;
mod admin_users_integration;
mod apalis_board_shutdown_integration;
mod apalis_job_retention_integration;
mod apalis_supervise_integration;
mod auth_2fa_integration;
mod auth_deps_compat_integration;
mod avatar_upload_integration;
mod cross_tenant_reviews_integration;
mod custom_fields_integration;
mod dashboard_integration;
mod db_error_integration;
mod deadline_soon_integration;
mod desktop_auth_integration;
mod discord_oauth_integration;
mod domain_event_effects_integration;
mod drive_collab_integration;
mod drive_document_search_integration;
mod drive_file_content_integration;
mod drive_folder_boundary_integration;
mod drive_public_share_integration;
mod drive_revisions_integration;
mod drive_task_links_integration;
mod drive_upload_acl_integration;
mod drive_upload_body_limit_integration;
mod drive_usage_integration;
mod enum_columns_integration;
mod favicons_integration;
mod forge_branches_commit_sync_integration;
mod forge_commit_links_integration;
mod forge_integrations_integration;
mod forge_manual_pull_request_links_integration;
mod forge_merge_effects_integration;
mod forge_pull_request_links_integration;
mod forge_pull_request_roles_integration;
mod forge_rename_support;
mod forge_repositories_integration;
mod forge_reviews_integration;
mod forgejo_http_integration;
mod forgejo_issue_sync_integration;
mod forgejo_oauth_integration;
mod forgejo_reviews_integration;
mod forgejo_snippets_integration;
mod forgejo_webhook_integration;
mod github_http_integration;
mod github_integration;
mod github_issue_sync_integration;
mod github_snippets_integration;
mod gitlab_http_integration;
mod gitlab_identity_integration;
mod gitlab_ingest_integration;
mod gitlab_issue_sync_integration;
mod gitlab_left_webhook_integration;
mod gitlab_review_summary_integration;
mod gitlab_snippets_integration;
mod gitlab_webhook_integration;
mod input_rejection_integration;
mod job_max_attempts_integration;
mod job_panic_integration;
mod job_retry_limit_integration;
mod label_icon_emoji_integration;
mod mcp_documents_integration;
mod mcp_integration;
mod mcp_more_tools_integration;
mod mcp_oauth_integration;
mod mcp_relations_integration;
mod mcp_reviews_integration;
mod milestones_integration;
mod my_tasks_integration;
mod notification_email_integration;
mod oauth_instances_integration;
mod oauth_integration;
mod openapi_drift;
mod panic_hook_integration;
mod passkey_reauth_integration;
mod password_attempts_integration;
mod password_reset_integration;
mod pat_revoke_all_integration;
mod pat_scope_integration;
mod pat_tenant_membership_integration;
mod personal_project_flag_integration;
mod personal_token_identity_integration;
mod personal_token_last_used_integration;
mod personal_token_projects_integration;
mod personal_tokens_create_auth_integration;
mod personal_tokens_list_integration;
mod personal_tokens_multi_tenant_integration;
mod profile_update_integration;
mod project_access_extractor_integration;
mod project_events_integration;
mod project_guest_access_integration;
mod project_icons_integration;
mod project_member_inheritance_integration;
mod project_members_integration;
mod projects_integration;
mod public_access_integration;
mod public_pagination_integration;
mod public_rate_limit_integration;
mod public_visibility_integration;
mod reactions_integration;
mod register_integration;
mod review_notifications_integration;
mod review_summary_integration;
mod reviews_integration;
mod reviews_pull_request_fk_integration;
mod schedule_integration;
mod schema_integration;
mod sentry_job_failure_integration;
mod session_extractors_integration;
mod sprints_integration;
mod statuses_integration;
mod task_activities_integration;
mod task_assignable_users_integration;
mod task_atomic_update_integration;
mod task_bulk_create_integration;
mod task_by_display_ids_integration;
mod task_comment_mentions_integration;
mod task_comments_integration;
mod task_completion_integration;
mod task_created_via_integration;
mod task_description_limit_integration;
mod task_description_mentions_integration;
mod task_description_revisions_integration;
mod task_extensions_integration;
mod task_labels_integration;
mod task_list_integration;
mod task_notifications_integration;
mod task_search_mentions_integration;
mod task_search_trgm_integration;
mod task_similar_integration;
mod task_subtask_schedule_integration;
mod task_types_integration;
mod task_update_concurrency_integration;
mod tenant_admin_cleanup_integration;
mod tenant_admin_role_integration;
mod tenant_audit_integration;
mod tenant_audit_logs_integration;
mod tenant_bots_integration;
mod tenant_invitations_integration;
mod tenant_member_role_integration;
mod tenant_members_integration;
mod tenant_owner_role_integration;
mod tenant_reauth_integration;
mod tenant_require_2fa_integration;
mod tenant_token_unbind_concurrency_integration;
mod tenants_integration;
mod test_database_isolation_integration;
mod test_env_guard_integration;
mod time_tracking_integration;
mod unique_name_conflicts_integration;
mod upsert_races_integration;
mod user_profile_integration;
mod webauthn_integration;
mod webhooks_integration;

#[test]
fn every_integration_file_is_declared() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/integration");
    let declared = include_str!("main.rs");
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(dir).expect("read integration tests") {
        let path = entry.expect("read integration test entry").path();
        if !path.is_file() || path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().expect("UTF-8 test name");
        if name != "main"
            && !declared
                .lines()
                .any(|line| line.trim() == format!("mod {name};"))
        {
            missing.push(name.to_owned());
        }
    }
    missing.sort();
    assert!(missing.is_empty(), "main.rs に mod 宣言が無い: {missing:?}");
}

mod task_query_integration;

mod tenant_admin_closed_projects_integration;

mod forge_review_status_integration;

mod auth_state_transitions_integration;

mod client_ip_integration;

mod user_guard_integration;
