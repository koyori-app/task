//! Forgejo 連携の task 側の方針（docs/dev/features/tasks/9.github-app.md の Forgejo の節）。
//!
//! HTTP の組み立てと API の型は `forge_forgejo` にある。ここに置くのは、許可の一覧・
//! ページの上限・恒久エラーの判定・task の型への正規化・Redis と DB の扱いだけ。

pub mod client;
pub mod commits;
pub mod connection;
pub mod install_state;
pub mod pr_comments;
pub mod repositories;
pub mod snippets;
pub mod sync;
pub mod webhook_events;
