//! 本番の panic フックが、実行時に組み立てられた文言を標準エラーへ出さないことを、
//! 実際の標準エラーで確かめる（TASK-945）。
//!
//! フックはプロセスに 1 つなので、この試験のバイナリーを子として起こし、子の中でだけ置く。

use std::process::Command;

use backend::observability::{PANIC_MESSAGE_WITHHELD, run_with_panic_hook};

const SECRET: &str = "secret@example.com";
/// 子として起こされたときだけ入る。値が `hook` なら本番の起動の入口（`run_with_panic_hook`）の中で panic させる
const CHILD_ENV: &str = "PANIC_HOOK_CHILD";

/// 子の本体。親の実行（環境変数が無い）では何もしない
#[test]
fn child_panics() {
    let Ok(mode) = std::env::var(CHILD_ENV) else {
        return;
    };
    let panics = || {
        let _ = std::panic::catch_unwind(|| panic!("{SECRET} exploded"));
        let _ = std::panic::catch_unwind(|| panic!("static text"));
    };
    if mode == "hook" {
        run_with_panic_hook(async { panics() }).expect("runtime");
    } else {
        panics();
    }
}

fn child_stderr(mode: &str) -> String {
    child_stderr_with(mode, None)
}

/// `backtrace` は子の `RUST_BACKTRACE`。`RUST_LIB_BACKTRACE` は常に 0 にして、
/// フックがそちらに従わないことを見る
fn child_stderr_with(mode: &str, backtrace: Option<&str>) -> String {
    let output = Command::new(std::env::current_exe().expect("current exe"))
        .args([
            "--exact",
            "panic_hook_integration::child_panics",
            "--nocapture",
        ])
        .env(CHILD_ENV, mode)
        .env_remove("RUST_BACKTRACE")
        .envs(backtrace.map(|v| ("RUST_BACKTRACE", v)))
        .env("RUST_LIB_BACKTRACE", "0")
        .output()
        .expect("spawn child");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    stderr
}

#[test]
fn hook_withholds_runtime_messages_from_stderr() {
    let stderr = child_stderr("hook");
    assert!(!stderr.contains(SECRET), "{stderr}");
    for kept in [
        PANIC_MESSAGE_WITHHELD,
        "static text",
        "panicked at",
        "panic_hook_integration.rs",
    ] {
        assert!(stderr.contains(kept), "{kept} が無い: {stderr}");
    }
}

/// 対照: フックを置かなければ文言が出る（伏せているのはフックである）
#[test]
fn without_the_hook_the_message_reaches_stderr() {
    let stderr = child_stderr("default");
    assert!(stderr.contains(SECRET), "{stderr}");
}

/// バックトレースは std の既定のフックと同じく `RUST_BACKTRACE` に従う。
/// `report_panic` の枠は、バックトレースにだけ現れる
#[test]
fn hook_prints_backtrace_only_when_rust_backtrace_is_set() {
    assert!(child_stderr_with("hook", Some("1")).contains("report_panic"));
    for off in [None, Some("0")] {
        let stderr = child_stderr_with("hook", off);
        assert!(!stderr.contains("report_panic"), "{stderr}");
    }
}
