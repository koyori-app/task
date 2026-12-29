//! Git ホスティング↔タスク連携のホスト中立な処理（docs/dev/features/tasks/github-tasks/index.md）。
//!
//! ホスト固有の語彙（GitHub の installation 等）はここへ持ち込まない。
//! 受信口がペイロードを正規化してから渡す。

pub mod branches;
pub mod commits;
pub mod events;
pub mod identity;
pub mod integration;
pub mod issue_source;
pub mod merge_effects;
pub mod pull_request_commits;
pub mod pull_requests;
pub mod repository;
pub mod select_token;
pub mod task_forge;
pub mod task_refs;
pub mod webhook_headers;

pub mod review_effects;
