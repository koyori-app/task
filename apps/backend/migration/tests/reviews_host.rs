//! m20261207010000_reviews_host（TASK-667）。`reviews` に `host` / `host_url` を足し、
//! 既存の連携済みラウンドを GitHub で埋め、一意制約をホスト込みに張り替える。down は
//! GitHub 以外のラウンドが残っていれば断る。
use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};

const TARGET: &str = "m20261207010000_reviews_host";

const PROJECT: &str = "00000000-0000-0000-0000-0000000000a1";
const USER: &str = "00000000-0000-0000-0000-0000000000e1";

fn before_target() -> u32 {
    Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == TARGET)
        .expect("reviews_host の migration が Migrator に載っている") as u32
}

fn steps_back_to_target() -> u32 {
    Migrator::migrations().len() as u32 - before_target()
}

async fn fresh_db(prefix: &str) -> (DatabaseConnection, DatabaseConnection, String) {
    let base = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL を置いて撃つ（使い捨ての DB をその server に作る）");
    let admin = Database::connect(&base).await.expect("connect admin");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("{prefix}_{nanos}");
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create db");
    let server = base.split('?').next().unwrap();
    let url = format!("{}/{name}", server.rsplit_once('/').unwrap().0);
    let db = Database::connect(&url).await.expect("connect");
    (admin, db, name)
}

async fn drop_db(admin: DatabaseConnection, db: DatabaseConnection, name: String) {
    db.close().await.expect("close");
    admin
        .execute_unprepared(&format!("DROP DATABASE {name}"))
        .await
        .expect("drop db");
}

async fn exec(db: &DatabaseConnection, sql: &str) -> Result<(), DbErr> {
    db.execute_unprepared(sql).await.map(|_| ())
}

async fn scalar_i64(db: &DatabaseConnection, sql: &str) -> i64 {
    db.query_one_raw(Statement::from_string(db.get_database_backend(), sql))
        .await
        .expect("query")
        .expect("row")
        .try_get("", "n")
        .expect("n")
}

async fn constraint_names(db: &DatabaseConnection) -> Vec<String> {
    db.query_all_raw(Statement::from_string(
        db.get_database_backend(),
        "SELECT conname FROM pg_constraint
          WHERE conrelid = 'reviews'::regclass AND contype = 'u' ORDER BY conname",
    ))
    .await
    .expect("constraints")
    .into_iter()
    .map(|row| row.try_get::<String>("", "conname").unwrap())
    .collect()
}

/// `idx_reviews_project_repo_pr` の列（定義の文）
async fn index_definition(db: &DatabaseConnection) -> String {
    db.query_one_raw(Statement::from_string(
        db.get_database_backend(),
        "SELECT indexdef AS d FROM pg_indexes WHERE indexname = 'idx_reviews_project_repo_pr'",
    ))
    .await
    .expect("index")
    .expect("index row")
    .try_get("", "d")
    .unwrap()
}

/// 親の行を作らずに済むよう、この接続だけ FK を止めてラウンドを入れる
fn insert_round(round: i32, owner: &str, name: &str, host_cols: &str, host_vals: &str) -> String {
    format!(
        "SET session_replication_role = replica;
         INSERT INTO reviews (id, project_id, pr_number, round, head_sha, reviewer_id,
                              repo_owner, repo_name{host_cols})
         VALUES (gen_random_uuid(), '{PROJECT}', 10, {round}, 'sha', '{USER}',
                 '{owner}', '{name}'{host_vals});
         SET session_replication_role = origin;"
    )
}

#[tokio::test]
async fn backfills_github_and_separates_hosts() {
    let (admin, db, name) = fresh_db("mig_reviews_host").await;
    Migrator::up(&db, Some(before_target()))
        .await
        .expect("up to previous");
    // 旧い形: 連携済みの org/app#10 R1・R2 と、連携前のラウンド
    for sql in [
        insert_round(1, "org", "app", "", ""),
        insert_round(2, "org", "app", "", ""),
        insert_round(1, "", "", "", ""),
    ] {
        exec(&db, &sql).await.expect("seed old round");
    }

    Migrator::up(&db, None).await.expect("up");

    // 連携済みは GitHub、連携前は空で埋まる
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM reviews
              WHERE repo_owner = 'org' AND host = 'github' AND host_url = 'https://github.com'"
        )
        .await,
        2
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM reviews WHERE repo_owner = '' AND host = '' AND host_url = ''"
        )
        .await,
        1
    );
    assert_eq!(
        constraint_names(&db).await,
        vec!["reviews_project_repo_pr_round_host_key"]
    );
    assert!(
        index_definition(&db)
            .await
            .contains("(project_id, host, host_url, repo_owner, repo_name, pr_number)"),
        "インデックスもホスト込みに作り直す"
    );

    // 埋めた後は DEFAULT を外す（ホストを書き忘れた INSERT を通さない）
    assert!(
        exec(&db, &insert_round(3, "org", "app", "", ""))
            .await
            .is_err(),
        "host を省いた INSERT は断る"
    );
    exec(&db, "SET session_replication_role = origin")
        .await
        .unwrap();

    // 同じ PR の R1 を Forgejo で足せる。同じホストの重複は断る
    let forgejo = ", host, host_url";
    let forgejo_vals = ", 'forgejo', 'https://code.example.org'";
    exec(&db, &insert_round(1, "org", "app", forgejo, forgejo_vals))
        .await
        .expect("forgejo R1 of the same PR");
    assert!(
        exec(&db, &insert_round(1, "org", "app", forgejo, forgejo_vals))
            .await
            .is_err(),
        "同じホストの同じラウンドは断る"
    );
    exec(&db, "SET session_replication_role = origin")
        .await
        .unwrap();
    assert!(
        exec(
            &db,
            &insert_round(2, "org", "app", forgejo, ", 'github', 'https://github.com'")
        )
        .await
        .is_err(),
        "GitHub の R2 の重複も断る"
    );
    exec(&db, "SET session_replication_role = origin")
        .await
        .unwrap();

    // ホストだけが違うラウンドが残る間は戻さない
    let err = Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect_err("ホストだけが違うラウンドがある間は down を断る");
    assert!(err.to_string().contains("Forgejo"), "手順を言う: {err}");
    assert_eq!(
        constraint_names(&db).await,
        vec!["reviews_project_repo_pr_round_host_key"],
        "断ったら何も変えない"
    );

    // Forgejo にしかないラウンドでも戻さない（戻すと GitHub のラウンドとして読まれる）
    exec(&db, "DELETE FROM reviews WHERE host = 'forgejo'")
        .await
        .unwrap();
    exec(&db, &insert_round(3, "org", "app", forgejo, forgejo_vals))
        .await
        .expect("forgejo-only R3");
    exec(&db, "SET session_replication_role = origin")
        .await
        .unwrap();
    let err = Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect_err("Forgejo だけのラウンドがある間も down を断る");
    assert!(err.to_string().contains("Forgejo"), "手順を言う: {err}");

    // Forgejo のラウンドを消せば戻せる。列が消え、旧い一意制約とインデックスが戻る
    exec(&db, "DELETE FROM reviews WHERE host = 'forgejo'")
        .await
        .unwrap();
    Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect("down");
    assert_eq!(
        constraint_names(&db).await,
        vec!["reviews_project_id_repo_owner_repo_name_pr_number_round_key"]
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM information_schema.columns
              WHERE table_name = 'reviews' AND column_name IN ('host', 'host_url')"
        )
        .await,
        0
    );
    assert!(
        index_definition(&db)
            .await
            .contains("(project_id, repo_owner, repo_name, pr_number)")
    );
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) AS n FROM reviews").await,
        3
    );

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(
        constraint_names(&db).await,
        vec!["reviews_project_repo_pr_round_host_key"]
    );

    drop_db(admin, db, name).await;
}
