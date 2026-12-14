//! ビジネスロジック/横断サービス層（旧 src/utils、#151 Phase 4）。

// 旧 crate::error / crate::settings パス互換のための再公開。
pub use common::{error, settings};

pub mod access;
pub mod already_registered_email_delivery;
pub mod auth;
pub mod avatar;
pub mod bootstrap_admin;
pub mod custom_fields;
pub mod deadline_filter;
pub mod desktop_auth;
pub mod drive;
pub mod drive_collab;
pub mod drive_revisions;
pub mod drive_sections;
pub mod drive_task_links;
pub mod email;
pub mod email_verification;
pub mod favicon;
pub mod forge;
pub mod forgejo;
pub mod github;
pub mod gitlab;
pub mod http;
pub mod icon_image;
pub mod login_session;
pub mod mentions;
pub mod notification_email;
pub mod notifications;
pub mod oauth;
pub mod oauth_server;
pub mod passkey_challenges;
pub mod passkeys;
pub mod password_attempts;
pub mod password_reset;
pub mod password_reset_delivery;
pub mod password_reset_email_delivery;
pub mod password_reset_log;
pub mod project_events;
pub mod project_icon;
pub mod project_responses;
pub mod random;
pub mod reactions;
pub mod reauth;
pub mod reviews;
pub mod smtp;
pub mod statuses;
pub mod storage;
pub mod task_activities;
pub mod task_assignees;
pub mod task_attachments;
pub mod task_comments;
pub mod task_completion;
pub mod task_description_revisions;
pub mod task_list;
pub mod task_notifications;
pub mod task_relations;
pub mod task_responses;
pub mod task_types;
pub mod task_update;
pub mod tasks;
pub mod tenant_icon;
pub mod tenant_invitations;
pub mod timezone;
pub mod totp;
pub mod verification_email_delivery;
pub mod webauthn;
pub mod webhooks;

pub use common::db;
pub use common::system_settings;
pub use common::validation;

pub mod bots;

pub mod task_query;
