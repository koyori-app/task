pub mod _generated;
pub mod audit_logs;
pub mod device_tokens;
pub mod drive_file_collab;
pub mod drive_file_collab_requests;
pub mod drive_file_collab_updates;
pub mod drive_file_revisions;
pub mod drive_file_sections;
pub mod drive_files;
pub mod drive_folder_shares;
pub mod drive_folders;
pub mod forge_branch_links;
pub mod forge_commit_links;
pub mod forge_commits;
pub mod forge_integrations;
pub mod forge_pull_request_commits;
pub mod forge_pull_request_links;
pub mod forge_pull_request_roles;
pub mod forge_pull_requests;
pub mod forge_repositories;
pub mod forge_webhook_deliveries;
pub mod github_issue_links;
pub mod labels;
pub mod milestones;
pub mod notification_settings;
pub mod notifications;
pub mod oauth_connections;
pub mod oauth_tokens;
pub mod passkeys;
pub mod personal_token_projects;
pub mod personal_token_tenants;
pub mod personal_tokens;
pub mod project_custom_fields;
pub mod project_members;
pub mod project_statuses;
pub mod project_task_counters;
pub mod project_task_types;
pub mod project_task_views;
pub mod projects;
pub mod reactions;
pub mod recovery_codes;
pub mod review_finding_edits;
pub mod review_finding_transitions;
pub mod review_findings;
pub mod reviews;
pub mod scopes;
pub mod sprints;
pub mod system_settings;
pub mod task_activities;
pub mod task_assignees;
pub mod task_attachments;
pub mod task_comments;
pub mod task_custom_field_values;
pub mod task_description_revisions;
pub mod task_labels;
pub mod task_relations;
pub mod task_timers;
pub mod task_watchers;
pub mod tasks;
pub mod tenant_invitations;
pub mod tenant_members;
pub mod tenants;
pub mod time_logs;
pub mod totp_credentials;
pub mod users;
pub mod webhook_deliveries;
pub mod webhooks;

/// 種別の列の値を固定する。マイグレーションの CHECK と API の綴りが食い違わないようにする
#[cfg(test)]
mod enum_value_tests {
    use sea_orm::{ActiveEnum, Iterable};
    use serde::{Serialize, de::DeserializeOwned};

    fn values<T: ActiveEnum<Value = String> + Iterable>() -> Vec<String> {
        T::iter().map(|v| v.to_value()).collect()
    }

    /// serde の綴りが DB の値と同じで、読み戻せること
    fn assert_serde_matches<T>()
    where
        T: ActiveEnum<Value = String>
            + Iterable
            + Serialize
            + DeserializeOwned
            + PartialEq
            + std::fmt::Debug,
    {
        for v in T::iter() {
            let json = serde_json::to_value(&v).unwrap();
            assert_eq!(json, serde_json::Value::String(v.to_value()));
            assert_eq!(serde_json::from_value::<T>(json).unwrap(), v);
        }
    }

    #[test]
    fn db_values_match_the_check_constraints() {
        use super::*;
        assert_eq!(values::<users::AccountKind>(), ["human", "bot"]);
        assert_eq!(values::<webhooks::WebhookFormat>(), ["json", "discord"]);
        assert_eq!(
            values::<forge_pull_requests::PullRequestState>(),
            ["open", "closed", "merged", "unknown"]
        );
        assert_eq!(
            values::<forge_pull_request_links::LinkSource>(),
            ["title", "body", "branch", "manual"]
        );
        assert_eq!(
            values::<forge_pull_request_roles::PullRequestRole>(),
            ["implementation", "mention"]
        );
        assert_eq!(
            values::<task_attachments::AttachmentSource>(),
            ["manual", "body"]
        );
        assert_eq!(values::<oauth_tokens::TokenKind>(), ["access", "refresh"]);
        assert_eq!(
            values::<project_task_views::ViewType>(),
            ["board", "list", "table"]
        );
        assert_eq!(
            values::<github_issue_links::IssueState>(),
            ["open", "closed", "unknown"]
        );
        assert_eq!(values::<reactions::TargetType>(), ["task", "comment"]);
        assert_eq!(values::<audit_logs::ActorType>(), ["user", "system"]);
    }

    #[test]
    fn api_spelling_matches_db_values() {
        use super::*;
        assert_serde_matches::<users::AccountKind>();
        assert_serde_matches::<webhooks::WebhookFormat>();
        assert_serde_matches::<forge_pull_requests::PullRequestState>();
        assert_serde_matches::<forge_pull_request_links::LinkSource>();
        assert_serde_matches::<forge_pull_request_roles::PullRequestRole>();
        assert_serde_matches::<task_attachments::AttachmentSource>();
        assert_serde_matches::<project_task_views::ViewType>();
        assert_serde_matches::<github_issue_links::IssueState>();
        assert_serde_matches::<audit_logs::ActorType>();
    }

    #[test]
    fn pull_request_state_from_host() {
        use super::forge_pull_requests::PullRequestState;
        assert_eq!(PullRequestState::from_host("open"), PullRequestState::Open);
        assert_eq!(
            PullRequestState::from_host("closed"),
            PullRequestState::Closed
        );
        assert_eq!(
            PullRequestState::from_host("locked"),
            PullRequestState::Unknown
        );
        assert_eq!(
            PullRequestState::from_host("merged"),
            PullRequestState::Unknown
        );
    }

    #[test]
    fn pull_request_role_parse_round_trips() {
        use super::forge_pull_request_roles::PullRequestRole;
        for role in PullRequestRole::iter() {
            assert_eq!(role.as_str(), role.to_value());
            assert_eq!(PullRequestRole::parse(role.as_str()), Some(role));
        }
        assert_eq!(PullRequestRole::parse("owner"), None);
    }
}
