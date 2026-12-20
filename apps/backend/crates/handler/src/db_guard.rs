//! handler から DB を直接操作できないことを保つ検査。
//!
//! handler は `sea-orm` などに依存せず、`AppState` の接続は service / job が包んだ型で持つ。
//! ここでは、依存が戻っていないことと、下のクレートが生の接続を handler へ渡していないことを見る。
//! 包んだ型そのものの検査は、型の定義に付けた doc テストにある（`service::DbHandle`・`job::JobPool`）。

use std::path::Path;

/// DB へ繋ぐ・SQL を組むクレート。名前がこれか、これに `-` が続くものを handler の依存に置かない
const DB_CRATES: [&str; 6] = [
    "sea-orm",
    "sea-query",
    "sea-schema",
    "sqlx",
    "apalis-postgres",
    "migration",
];

/// 生の接続・トランザクション・プール・ストレージと、その操作のトレイト。`Conn` は `C::Conn`
const RAW_HANDLES: [&str; 12] = [
    "DatabaseConnection",
    "DatabaseTransaction",
    "DatabaseExecutor",
    "ConnectionTrait",
    "TransactionTrait",
    "Conn",
    "Pool",
    "PgPool",
    "PgConnection",
    "PostgresStorage",
    "WorkerBackend",
    "JobState",
];

/// handler が持てる、包んだ接続。
const WRAPPED_HANDLES: [&str; 4] = ["DbConn", "DbHandle", "JobPool", "JobStorage"];

/// handler が組めるクエリ・条件。
const QUERY_PARTS: [&str; 5] = [
    "Select",
    "SelectStatement",
    "SimpleExpr",
    "Expr",
    "Condition",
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

fn rust_sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// 宣言の先頭から本体の手前までを、引数（型引数と where 節を含む）と戻り値に分ける。
/// `DbConn<..>` の中は接続の種類の指定なので落とす。
fn split_signature(item: &str) -> (String, String) {
    let (mut depth, mut arrow, mut end) = (0, None, item.len());
    let mut previous = ' ';
    for (at, c) in item.char_indices() {
        match c {
            '{' | ';' if depth == 0 => {
                end = at;
                break;
            }
            // 引数の中の `->`（クロージャの戻り値）は、閉じ括弧にも戻り値の始まりにも数えない
            '>' if previous == '-' => arrow = arrow.or((depth == 0).then_some(at + 1)),
            '(' | '[' | '<' => depth += 1,
            ')' | ']' | '>' => depth -= 1,
            _ => {}
        }
        previous = c;
    }
    let (params, returned) = item[..end].split_at(arrow.unwrap_or(end));
    let returned = returned.split_whitespace().collect::<Vec<_>>().join(" ");
    let (returned, bounds) = returned.split_once(" where ").unwrap_or((&returned, ""));

    let params = strip_generics(&format!("{params} {bounds}"), "DbConn");
    (params, returned.to_string())
}

/// `name<..>` の `<..>` を落とす。
fn strip_generics(text: &str, name: &str) -> String {
    let mut text = text.to_string();
    let open = format!("{name}<");
    while let Some(start) = text.find(&open) {
        let (mut depth, mut previous) = (0, ' ');
        let close = text[start..].find(|c| {
            match c {
                '<' => depth += 1,
                '>' if previous != '-' => depth -= 1,
                _ => {}
            }
            previous = c;
            c == '>' && depth == 0
        });
        let close = start + close.expect("generics are closed");
        text.replace_range(start + name.len()..=close, "");
    }
    text
}

/// `text` に `names` のどれかが、識別子として出てくるか。
fn mentions(text: &str, names: &[&str]) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| names.contains(&word))
}

/// `src` のうち、handler へ生の接続を渡す公開の口。
fn leaks(src: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        let rest = &src[offset..];
        offset += line.len();
        let Some(item) = line.trim_start().strip_prefix("pub ") else {
            continue;
        };
        if item.starts_with("use ") {
            let stmt = &rest[..rest.find(';').unwrap_or(rest.len())];
            let reexported = DB_CRATES
                .iter()
                .map(|name| name.replace('-', "_"))
                .any(|name| stmt.contains(&name));
            if reexported || stmt.contains("DbConn") || stmt.contains("db_handle::*") {
                found.push(stmt.trim().to_string());
            }
            continue;
        }
        let item = ["const ", "async ", "unsafe "]
            .iter()
            .fold(item, |item, word| item.strip_prefix(word).unwrap_or(item));
        if !item.starts_with("fn ") {
            continue;
        }
        let function = &rest[rest.find("fn ").expect("starts_with fn") + "fn ".len()..];
        let (params, returned) = split_signature(function);
        let wrapped = mentions(&params, &WRAPPED_HANDLES);
        // 生の型を必ず引数に取り、包んだ型を取らない関数は、handler からは呼べない
        let needs_raw = mentions(&strip_generics(&params, "Option"), &RAW_HANDLES);
        let hands_out = mentions(&returned, &RAW_HANDLES) && (wrapped || !needs_raw);
        // 包んだ接続と一緒に生の型が出るのは、クロージャへ接続を渡す形
        let runs_caller_code =
            wrapped && (mentions(&params, &RAW_HANDLES) || mentions(&params, &QUERY_PARTS));
        if hands_out || runs_caller_code {
            let name = function.split(['(', '<']).next().unwrap_or(function);
            found.push(format!("pub fn {name}"));
        }
    }
    found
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

#[test]
fn lower_crates_do_not_hand_raw_connections_to_handler() {
    let mut files = Vec::new();
    for dep in handler_dependencies() {
        // path のある依存がワークスペースのクレート。handler が名前で届くのは直接の依存だけ
        if let Some(path) = dep["path"].as_str() {
            rust_sources(&Path::new(path).join("src"), &mut files);
        }
    }
    // 走査が壊れて何も読まないと、以降の検査は素通りしてしまう
    assert!(files.len() > 200, "読めたソースが少ない: {}", files.len());

    let mut found = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).expect("read source");
        for leak in leaks(&src) {
            found.push(format!("{}: {leak}", file.display()));
        }
    }
    assert!(
        found.is_empty(),
        "handler から届くクレートが、生の接続を返すか DB のクレートを再公開している:\n{}\n\
         接続を使う処理は service / job の中に書き、handler には結果だけを返す",
        found.join("\n")
    );
}

#[test]
fn leaks_finds_each_kind() {
    let leaking = [
        "pub use sea_orm;",
        "pub use crate::db_handle::{\n    DbConn, DbHandle,\n};",
        "pub use db_handle::*;",
        "    pub fn raw(&self) -> &DatabaseConnection {",
        "    pub fn raw(&self) -> &impl ConnectionTrait {",
        "pub fn raw<C: DbConn>(db: &C) -> &C::Conn {",
        "pub async fn setup_pool(url: &str) -> Result<PgPool, Error> {",
        "    pub fn pool(&self) -> &sqlx::Pool<Postgres> {",
        "pub async fn get_or_connect(pool: Option<PgPool>, url: &str) -> Result<PgPool, Error> {",
        "pub async fn connect(url: &str, options: PgPoolOptions) -> Result<PgPool, Error> {",
        "pub fn key(id: [u8; 16]) -> PgPool {",
        "pub async fn lock(\n    db: &impl DbConn<Conn = DatabaseConnection>,\n) -> Result<DatabaseTransaction, DbErr> {",
        "pub fn worker_backend(storage: &VerificationEmailStorage) -> WorkerBackend<Job> {",
        "pub fn build_storage(pool: &crate::JobPool) -> PostgresStorage<Job> {",
        "pub async fn one<C: DbConn>(db: &C, query: Select<Entity>) -> Result<Model, DbErr> {",
        "pub async fn one<C>(db: &C, query: Select<Entity>) -> Result<Model, DbErr>\nwhere\n    C: DbConn,\n{",
        "pub async fn with<C: DbConn>(db: &C, run: impl FnOnce(&DatabaseConnection)) {",
        "pub async fn with<C, F>(db: &C, run: F)\nwhere\n    C: DbConn<Conn: TransactionTrait>,\n    F: FnOnce(&DatabaseTransaction) -> Fut,\n{",
    ];
    for src in leaking {
        assert_eq!(leaks(src).len(), 1, "見逃した: {src}");
    }
    let allowed = [
        "pub use db_handle::DbHandle;",
        "pub(crate) fn inner(db: &DbHandle) -> &DatabaseConnection {",
        "pub fn worker_backend(storage: &PostgresStorage<Job>) -> WorkerBackend<Job> {",
        "pub async fn lock(db: &DatabaseConnection) -> Result<DatabaseTransaction, DbErr> {",
        "pub async fn one<C: ConnectionTrait>(db: &C, query: Select<Entity>) -> Result<Model, DbErr> {",
        "pub async fn find<C>(db: &C) -> Result<bool, DbErr>\nwhere\n    C: DbConn<Conn = DatabaseConnection>,\n{",
        "pub async fn load(db: &impl DbConn, conn: &mut impl redis::aio::ConnectionLike) -> bool {",
        "pub async fn apply<C: DbConn<Conn: TransactionTrait>, F: FnOnce() -> Fut>(db: &C, f: F) -> Result<(), DbErr> {",
    ];
    for src in allowed {
        assert!(leaks(src).is_empty(), "誤検知: {src}");
    }
}
