//! GitLab 連携（docs/dev/features/tasks/gitlab-integration.md）。
//!
//! 連携の OAuth・リポジトリの確認・Webhook の署名の検めを置く。REST の client と署名の
//! 計算は `forge-gitlab`（別リポジトリ）が持ち、ここは許可の一覧・資格情報の使い分け・
//! 利用側の判断を持つ。

pub mod client;
pub mod commits;
pub mod connection;
pub mod install_state;
pub mod projects;
pub mod quick_actions;
pub mod review_summary;
pub mod snippets;
pub mod sync;
pub mod webhook;
pub mod webhook_events;
