//! 出来事と、その副作用の振り分け（docs/dev/design/domain-events.md）。
//!
//! 記録・通知・配信行の登録・書き戻しの要求を書く関数は、この中だけで呼べる
//! （`activity` / `webhook` は非公開、`notify` の関数は `pub(super)`）。外からは `dispatch` に出来事を渡す。

mod activity;
pub mod notify;
pub mod pull_request;
pub mod task;
mod webhook;
