//! handler から DB を直接操作できないことを保つ検査。
//!
//! handler は `sea-orm` などに依存せず、`AppState` の接続は service / job が包んだ型で持つ。
//! ここでは、依存が戻っていないことを見る。
//! 包んだ型そのものの検査は、型の定義に付けた doc テストにある（`service::DbHandle`・`job::JobPool`・`job::JobStorage`）。
//! 下のクレートが生の接続を handler へ返さないことは、機械では見ていない（AGENTS.md の規則）。

/// DB へ繋ぐ・SQL を組むクレート。名前がこれか、これに `-` が続くものを handler の依存に置かない
const DB_CRATES: [&str; 6] = [
    "sea-orm",
    "sea-query",
    "sea-schema",
    "sqlx",
    "apalis-postgres",
    "migration",
];

fn handler_dependencies() -> Vec<serde_json::Value> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = std::process::Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run cargo metadata");
    assert!(out.status.success(), "cargo metadata failed");
    let meta: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse metadata");
    let handler = meta["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"] == "handler")
        .expect("handler package");
    handler["dependencies"]
        .as_array()
        .expect("dependencies")
        .clone()
}

#[test]
fn handler_does_not_depend_on_db_crates() {
    let found: Vec<String> = handler_dependencies()
        .iter()
        .filter_map(|dep| dep["name"].as_str())
        .filter(|name| {
            DB_CRATES.iter().any(|db| {
                name.strip_prefix(db)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
            })
        })
        .map(str::to_string)
        .collect();
    assert!(
        found.is_empty(),
        "handler の Cargo.toml に DB のクレートがある: {found:?}。\
         handler から DB を直接操作しない。クエリは service に書き、handler は `&state.db` を渡す"
    );
}
