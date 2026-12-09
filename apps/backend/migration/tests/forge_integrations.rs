//! m20261207005000_forge_integrations（TASK-667）。`github_integrations` を
//! `forge_integrations` に改名し、既存の行を GitHub の行として残す。CHECK でホストごとの
//! 列の組を縛り、down は GitHub 以外の行があれば断る。途中で失敗すれば何も変わらない。
use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};

const TARGET: &str = "m20261207005000_forge_integrations";

const GITHUB_A: &str = "00000000-0000-0000-0000-00000000000a";
const GITHUB_B: &str = "00000000-0000-0000-0000-00000000000b";
const PROJECT_A: &str = "00000000-0000-0000-0000-0000000000a1";
const PROJECT_B: &str = "00000000-0000-0000-0000-0000000000b1";
const PROJECT_C: &str = "00000000-0000-0000-0000-0000000000c1";
const PROJECT_D: &str = "00000000-0000-0000-0000-0000000000d1";
const USER: &str = "00000000-0000-0000-0000-0000000000e1";

/// この migration より前の数（`up(Some(n))` で 1 つ前の版まで当てる）
fn before_target() -> u32 {
    Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == TARGET)
        .expect("forge_integrations の migration が Migrator に載っている") as u32
}

/// この migration を戻すのに要る down の数（後に足された migration も一緒に戻す）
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

async fn table_exists(db: &DatabaseConnection, table: &str) -> bool {
    scalar_i64(
        db,
        &format!("SELECT count(*) AS n FROM pg_tables WHERE tablename = '{table}'"),
    )
    .await
        == 1
}

async fn constraint_names(db: &DatabaseConnection, table: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_string(
        db.get_database_backend(),
        format!(
            "SELECT conname FROM pg_constraint WHERE conrelid = '{table}'::regclass ORDER BY conname"
        ),
    ))
    .await
    .expect("constraints")
    .into_iter()
    .map(|row| row.try_get::<String>("", "conname").unwrap())
    .collect()
}

/// 1 つ前の版の形で、GitHub の連携 2 件とそれを指す Issue リンク・レビューを入れる。
/// 親の行（プロジェクト・利用者・タスク）を作らずに済むよう、この接続だけ FK を止める
async fn seed_old_rows(db: &DatabaseConnection) {
    exec(
        db,
        &format!(
            "SET session_replication_role = replica;
             INSERT INTO github_integrations (id, project_id, installation_id, repo_owner, repo_name,
                                              access_token_enc, token_expires_at, created_by)
             VALUES ('{GITHUB_A}', '{PROJECT_A}', 11, 'org', 'app', 'enc-a', '2026-12-01T00:00:00Z', '{USER}'),
                    ('{GITHUB_B}', '{PROJECT_B}', 22, 'org', 'web', 'enc-b', '2026-12-02T00:00:00Z', '{USER}');
             INSERT INTO github_issue_links (id, project_id, integration_id, task_id, github_number,
                                             synced_hash, github_updated_at)
             VALUES (gen_random_uuid(), '{PROJECT_A}', '{GITHUB_A}', gen_random_uuid(), 1, 'h', now());
             INSERT INTO reviews (id, project_id, pr_number, round, head_sha, reviewer_id,
                                  repo_owner, repo_name, integration_id)
             VALUES (gen_random_uuid(), '{PROJECT_A}', 10, 1, 'sha', '{USER}', 'org', 'app', '{GITHUB_A}');
             SET session_replication_role = origin;"
        ),
    )
    .await
    .expect("seed old rows");
}

/// 行の中身（id 順）。改名の前後で比べる
async fn github_rows(db: &DatabaseConnection, table: &str) -> Vec<String> {
    db.query_all_raw(Statement::from_string(
        db.get_database_backend(),
        format!(
            "SELECT concat_ws('|', id, project_id, installation_id, repo_owner, repo_name,
                              access_token_enc, token_expires_at) AS r
               FROM {table} ORDER BY id"
        ),
    ))
    .await
    .expect("rows")
    .into_iter()
    .map(|row| row.try_get::<String>("", "r").unwrap())
    .collect()
}

/// Forgejo の正しい行（`host_url` / `repo_id` / 列を差し替えて使う）
fn forgejo_insert(project: &str, extra_cols: &str, extra_vals: &str) -> String {
    format!(
        "SET session_replication_role = replica;
         INSERT INTO forge_integrations (id, project_id, host, host_url, repo_owner, repo_name,
                                         repo_id, webhook_id, webhook_secret_enc, created_by{extra_cols})
         VALUES (gen_random_uuid(), '{project}', 'forgejo', 'https://code.example.org', 'org', 'app',
                 5, 6, 'secret', '{USER}'{extra_vals});
         SET session_replication_role = origin;"
    )
}

#[tokio::test]
async fn renames_the_table_and_keeps_github_rows() {
    let (admin, db, name) = fresh_db("mig_forge_integrations").await;
    Migrator::up(&db, Some(before_target()))
        .await
        .expect("up to previous");
    seed_old_rows(&db).await;
    let before = github_rows(&db, "github_integrations").await;

    Migrator::up(&db, None).await.expect("up");

    // 行の id・トークンは変わらず、GitHub の行として埋まる
    assert!(!table_exists(&db, "github_integrations").await);
    assert_eq!(github_rows(&db, "forge_integrations").await, before);
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM forge_integrations
              WHERE host = 'github' AND host_url = 'https://github.com'"
        )
        .await,
        2
    );
    assert_eq!(
        constraint_names(&db, "forge_integrations").await,
        vec![
            "forge_integrations_created_by_fkey",
            "forge_integrations_host_shape_check",
            "forge_integrations_pkey",
            "forge_integrations_project_id_fkey",
            "forge_integrations_project_id_key",
        ]
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM pg_indexes WHERE tablename = 'forge_integrations'
               AND indexname IN ('idx_forge_integrations_repo_id', 'idx_forge_integrations_repo')"
        )
        .await,
        2
    );

    // CHECK: Forgejo の正しい行は入る。同じ (host_url, repo_id) を別のプロジェクトも持てる
    exec(&db, &forgejo_insert(PROJECT_C, "", ""))
        .await
        .expect("forgejo row");
    exec(&db, &forgejo_insert(PROJECT_D, "", ""))
        .await
        .expect("same forgejo repo in another project");

    // 壊れた組・知らないホスト・ホストを省いた行は入らない
    let rejected = [
        // github の行に webhook_id がある
        format!(
            "SET session_replication_role = replica;
             INSERT INTO forge_integrations (id, project_id, host, host_url, installation_id, repo_owner,
                                             repo_name, access_token_enc, token_expires_at, webhook_id, created_by)
             VALUES (gen_random_uuid(), gen_random_uuid(), 'github', 'https://github.com', 1, 'o', 'n',
                     'e', now(), 1, '{USER}')"
        ),
        // forgejo の行に webhook_secret_enc が無い
        format!(
            "SET session_replication_role = replica;
             INSERT INTO forge_integrations (id, project_id, host, host_url, repo_owner, repo_name,
                                             repo_id, webhook_id, created_by)
             VALUES (gen_random_uuid(), gen_random_uuid(), 'forgejo', 'https://f.example', 'o', 'n', 1, 1, '{USER}')"
        ),
        // forgejo の行に installation_id がある
        forgejo_insert(
            "00000000-0000-0000-0000-0000000000f1",
            ", installation_id",
            ", 1",
        ),
        // 知らないホスト
        format!(
            "SET session_replication_role = replica;
             INSERT INTO forge_integrations (id, project_id, host, host_url, repo_owner, repo_name,
                                             repo_id, webhook_id, webhook_secret_enc, created_by)
             VALUES (gen_random_uuid(), gen_random_uuid(), 'bitbucket', 'https://bitbucket.org', 'o', 'n',
                     1, 1, 's', '{USER}')"
        ),
        // host を省いた（DEFAULT を外したので GitHub の行にならない）
        format!(
            "SET session_replication_role = replica;
             INSERT INTO forge_integrations (id, project_id, installation_id, repo_owner, repo_name,
                                             access_token_enc, token_expires_at, created_by)
             VALUES (gen_random_uuid(), gen_random_uuid(), 1, 'o', 'n', 'e', now(), '{USER}')"
        ),
        // GitHub の行があるプロジェクトに Forgejo の行は足せない（project_id の UNIQUE）
        forgejo_insert(PROJECT_A, "", ""),
    ];
    for sql in rejected {
        assert!(exec(&db, &sql).await.is_err(), "断る: {sql}");
        exec(&db, "SET session_replication_role = origin")
            .await
            .unwrap();
    }
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) AS n FROM forge_integrations").await,
        4
    );

    // FK は改名に追従する: 連携行を消すと Issue リンクが消え、レビューの参照は NULL になる
    exec(
        &db,
        &format!("DELETE FROM forge_integrations WHERE id = '{GITHUB_A}'"),
    )
    .await
    .expect("delete integration");
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) AS n FROM github_issue_links").await,
        0
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM reviews WHERE integration_id IS NULL"
        )
        .await,
        1
    );

    // GitHub 以外の行が残る間は戻さない
    let err = Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect_err("Forgejo の行がある間は down を断る");
    assert!(err.to_string().contains("Forgejo"), "手順を言う: {err}");
    assert!(table_exists(&db, "forge_integrations").await);
    assert_eq!(
        scalar_i64(&db, "SELECT count(*) AS n FROM forge_integrations").await,
        3,
        "断ったら何も変えない"
    );

    // Forgejo の行を消せば戻せる。名前・NOT NULL が元に戻り、GitHub の行は残る
    exec(&db, "DELETE FROM forge_integrations WHERE host = 'forgejo'")
        .await
        .unwrap();
    let github_only = github_rows(&db, "forge_integrations").await;
    Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect("down");
    assert!(!table_exists(&db, "forge_integrations").await);
    assert_eq!(github_rows(&db, "github_integrations").await, github_only);
    assert_eq!(
        constraint_names(&db, "github_integrations").await,
        vec![
            "github_integrations_created_by_fkey",
            "github_integrations_pkey",
            "github_integrations_project_id_fkey",
            "github_integrations_project_id_key",
        ]
    );
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM information_schema.columns
              WHERE table_name = 'github_integrations' AND is_nullable = 'YES'"
        )
        .await,
        0,
        "NOT NULL が戻り、足した列も無い"
    );

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(github_rows(&db, "forge_integrations").await, github_only);

    drop_db(admin, db, name).await;
}

/// 後ろの段（インデックスの作成）で落ちたら、改名も列の追加も巻き戻る
#[tokio::test]
async fn failure_midway_leaves_the_old_table() {
    let (admin, db, name) = fresh_db("mig_forge_integrations_fail").await;
    Migrator::up(&db, Some(before_target()))
        .await
        .expect("up to previous");
    seed_old_rows(&db).await;
    let before = github_rows(&db, "github_integrations").await;
    exec(
        &db,
        "CREATE INDEX idx_forge_integrations_repo ON reviews (pr_number)",
    )
    .await
    .expect("collide index name");

    Migrator::up(&db, None)
        .await
        .expect_err("インデックス名の衝突で落ちる");

    assert!(table_exists(&db, "github_integrations").await);
    assert!(!table_exists(&db, "forge_integrations").await);
    assert_eq!(github_rows(&db, "github_integrations").await, before);
    assert_eq!(
        scalar_i64(
            &db,
            "SELECT count(*) AS n FROM information_schema.columns
              WHERE table_name = 'github_integrations' AND column_name = 'host'"
        )
        .await,
        0,
        "列も足されていない"
    );

    drop_db(admin, db, name).await;
}
