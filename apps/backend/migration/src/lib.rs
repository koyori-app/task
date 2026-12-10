pub use sea_orm_migration::prelude::*;

mod m20260520000000_initial_schema;
mod m20260818000000_tenant_members;
mod m20260818010000_github_issue_links;
mod m20260826000000_review_findings;
mod m20260904000000_drive_project_id_backfill;
mod m20260905000000_tenant_icon_emoji;
mod m20260907000000_default_done_status;
mod m20260911000000_forge_commit_links;
mod m20260911010000_oauth_provider_login;
mod m20260922000000_notifications_project_id;
mod m20260922010000_notifications_email_outbox;
mod m20260922020000_webhooks;
mod m20260924000000_notifications_cursor_index;
mod m20260924010000_device_tokens;
mod m20261002000000_tenant_invitations;
mod m20261004000000_pat_scopes_api;
mod m20261016000000_task_planned_start_on;
mod m20261016005000_drive_files_content_hash;
mod m20261016010000_task_attachments_source;
mod m20261016020000_user_avatar_storage_key;
mod m20261017000000_forge_pull_requests;
mod m20261017010000_github_issue_links_state;
mod m20261017020000_forge_branch_links;
mod m20261020000000_tasks_title_trgm;
mod m20261021000000_tenant_members_org_profile;
mod m20261104000000_tenants_owner_org_profile;
mod m20261105000000_reactions;
mod m20261105010000_projects_key_unique_per_tenant;
mod m20261106000000_tenant_bots;
mod m20261111000000_project_member_inheritance;
mod m20261112000000_task_require_all_assignees_done;
mod m20261114000000_personal_token_tenants;
mod m20261115000000_review_carry_over;
mod m20261116000000_task_types;
mod m20261117000000_apalis_migration_history_schema;
mod m20261119000000_oauth_grants;
mod m20261121000000_drive_file_sections;
mod m20261122000000_review_finding_edits;
mod m20261124000000_forge_pull_request_roles;
mod m20261124000000_label_icon_emoji;
mod m20261129000000_tenant_invitations_email_index;
mod m20261129010000_tenant_icon_storage_key;
mod m20261201000000_project_icon_storage_key;
mod m20261201000000_review_status;
mod m20261201010000_in_progress_status;
mod m20261204000000_drive_file_collab;
mod m20261205000000_query_indexes;
mod m20261206000000_task_description_revisions;
mod m20261206000000_user_developer_mode;
mod m20261207000000_commit_sha_256;
mod m20261207005000_forge_integrations;
mod m20261207010000_reviews_host;
mod m20261209000000_forge_integrations_gitlab;
mod m20261210000000_schema_without_sync;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260520000000_initial_schema::Migration),
            Box::new(m20260818000000_tenant_members::Migration),
            Box::new(m20260818010000_github_issue_links::Migration),
            Box::new(m20260826000000_review_findings::Migration),
            Box::new(m20260904000000_drive_project_id_backfill::Migration),
            Box::new(m20260905000000_tenant_icon_emoji::Migration),
            Box::new(m20260907000000_default_done_status::Migration),
            Box::new(m20260911000000_forge_commit_links::Migration),
            Box::new(m20260911010000_oauth_provider_login::Migration),
            Box::new(m20260922000000_notifications_project_id::Migration),
            Box::new(m20260922010000_notifications_email_outbox::Migration),
            Box::new(m20260922020000_webhooks::Migration),
            Box::new(m20260924000000_notifications_cursor_index::Migration),
            Box::new(m20260924010000_device_tokens::Migration),
            Box::new(m20261002000000_tenant_invitations::Migration),
            Box::new(m20261004000000_pat_scopes_api::Migration),
            Box::new(m20261016000000_task_planned_start_on::Migration),
            Box::new(m20261016005000_drive_files_content_hash::Migration),
            Box::new(m20261016010000_task_attachments_source::Migration),
            Box::new(m20261016020000_user_avatar_storage_key::Migration),
            Box::new(m20261017000000_forge_pull_requests::Migration),
            Box::new(m20261017010000_github_issue_links_state::Migration),
            Box::new(m20261017020000_forge_branch_links::Migration),
            Box::new(m20261020000000_tasks_title_trgm::Migration),
            Box::new(m20261021000000_tenant_members_org_profile::Migration),
            Box::new(m20261104000000_tenants_owner_org_profile::Migration),
            Box::new(m20261105000000_reactions::Migration),
            Box::new(m20261105010000_projects_key_unique_per_tenant::Migration),
            Box::new(m20261106000000_tenant_bots::Migration),
            Box::new(m20261111000000_project_member_inheritance::Migration),
            Box::new(m20261112000000_task_require_all_assignees_done::Migration),
            Box::new(m20261114000000_personal_token_tenants::Migration),
            Box::new(m20261115000000_review_carry_over::Migration),
            Box::new(m20261116000000_task_types::Migration),
            Box::new(m20261117000000_apalis_migration_history_schema::Migration),
            Box::new(m20261119000000_oauth_grants::Migration),
            Box::new(m20261121000000_drive_file_sections::Migration),
            Box::new(m20261122000000_review_finding_edits::Migration),
            Box::new(m20261124000000_forge_pull_request_roles::Migration),
            Box::new(m20261124000000_label_icon_emoji::Migration),
            Box::new(m20261129000000_tenant_invitations_email_index::Migration),
            Box::new(m20261129010000_tenant_icon_storage_key::Migration),
            Box::new(m20261201000000_review_status::Migration),
            Box::new(m20261201010000_in_progress_status::Migration),
            Box::new(m20261201000000_project_icon_storage_key::Migration),
            Box::new(m20261204000000_drive_file_collab::Migration),
            Box::new(m20261205000000_query_indexes::Migration),
            Box::new(m20261206000000_user_developer_mode::Migration),
            Box::new(m20261206000000_task_description_revisions::Migration),
            Box::new(m20261207000000_commit_sha_256::Migration),
            Box::new(m20261207005000_forge_integrations::Migration),
            Box::new(m20261207010000_reviews_host::Migration),
            Box::new(m20261209000000_forge_integrations_gitlab::Migration),
            Box::new(m20261210000000_schema_without_sync::Migration),
        ]
    }
}
