//! `JoinError` の原因を、panic の文言を含まない固定の文にする。

use tokio::task::JoinError;

/// `JoinError` は `Display` でも `Debug` でも panic の文言を含むので、書式化せずにこれを使う
pub fn join_error_cause(e: &JoinError) -> &'static str {
    if e.is_panic() {
        "task panicked"
    } else {
        "task cancelled"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "secret@example.com";

    #[tokio::test]
    async fn panic_cause_does_not_carry_the_message() {
        let e = tokio::spawn(async { panic!("{SECRET} exploded") })
            .await
            .unwrap_err();
        // 対照: 書式化すれば文言が出る
        assert!(e.to_string().contains(SECRET));
        assert_eq!(join_error_cause(&e), "task panicked");
    }

    #[tokio::test]
    async fn aborted_task_is_cancelled() {
        let handle = tokio::spawn(std::future::pending::<()>());
        handle.abort();
        assert_eq!(
            join_error_cause(&handle.await.unwrap_err()),
            "task cancelled"
        );
    }
}
