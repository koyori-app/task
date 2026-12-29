pub use sea_orm_migration::prelude::*;

mod m20261117000000_apalis_migration_history_schema;
mod m20261210120000_initial_schema;
mod m20261210130000_restore_unique_indexes;
mod m20261210140000_forge_repositories;
mod m20261210150000_reviews_pull_request_fk;
mod m20261210160000_tenant_owner_member;
mod m20261210170000_status_category;
mod m20261210180000_enum_value_checks;
mod m20261210190000_drop_projects_is_personal;
mod m20261210200000_icon_columns;
mod m20261210210000_drive_quota_bytes;
mod m20261210220000_personal_token_projects;
mod m20261213000000_notification_discord_mention;
mod m20261222000000_totp_last_used_step;
mod m20261224000000_webhook_sending_until;
mod m20261225000000_legacy_enum_value_checks;
mod m20261225040000_public_project_access;
mod m20261225045000_user_review_automation;
mod m20261225050000_auto_progress_on_done;
mod m20261227010000_tenant_invitations_expires_at_index;
mod m20261227020000_time_logs_minutes_max;
mod m20261227030000_drive_file_collab_requests;
mod m20261229010000_issue_link_push_state;
mod m20261228000000_task_created_via;
pub mod squash;

pub use squash::adopt_squashed_history;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261117000000_apalis_migration_history_schema::Migration),
            Box::new(m20261210120000_initial_schema::Migration),
            Box::new(m20261210130000_restore_unique_indexes::Migration),
            Box::new(m20261210140000_forge_repositories::Migration),
            Box::new(m20261210150000_reviews_pull_request_fk::Migration),
            Box::new(m20261210160000_tenant_owner_member::Migration),
            Box::new(m20261210170000_status_category::Migration),
            Box::new(m20261210180000_enum_value_checks::Migration),
            Box::new(m20261210190000_drop_projects_is_personal::Migration),
            Box::new(m20261210200000_icon_columns::Migration),
            Box::new(m20261210210000_drive_quota_bytes::Migration),
            Box::new(m20261210220000_personal_token_projects::Migration),
            Box::new(m20261213000000_notification_discord_mention::Migration),
            Box::new(m20261222000000_totp_last_used_step::Migration),
            Box::new(m20261224000000_webhook_sending_until::Migration),
            Box::new(m20261225000000_legacy_enum_value_checks::Migration),
            Box::new(m20261225040000_public_project_access::Migration),
            Box::new(m20261225045000_user_review_automation::Migration),
            Box::new(m20261225050000_auto_progress_on_done::Migration),
            Box::new(m20261227010000_tenant_invitations_expires_at_index::Migration),
            Box::new(m20261227020000_time_logs_minutes_max::Migration),
            Box::new(m20261227030000_drive_file_collab_requests::Migration),
            Box::new(m20261229010000_issue_link_push_state::Migration),
            Box::new(m20261228000000_task_created_via::Migration),
        ]
    }
}
