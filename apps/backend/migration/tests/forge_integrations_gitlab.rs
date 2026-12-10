//! m20261209000000_forge_integrations_gitlab（TASK-211）。`forge_integrations` の CHECK に
//! GitLab の形を足す。既存の GitHub・Forgejo の行は残り、down は GitLab の行があれば断る。
use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};

const TARGET: &str = "m20261209000000_forge_integrations_gitlab";

const USER: &str = "00000000-0000-0000-0000-0000000000e1";
const PROJECT_GITHUB: &str = "00000000-0000-0000-0000-0000000000a1";
const PROJECT_FORGEJO: &str = "00000000-0000-0000-0000-0000000000b1";
const PROJECT_GITLAB: &str = "00000000-0000-0000-0000-0000000000c1";

/// この migration より前の数（`up(Some(n))` で 1 つ前の版まで当てる）
fn before_target() -> u32 {
    Migrator::migrations()
        .iter()
        .position(|migration| migration.name() == TARGET)
        .expect("GitLab の migration が Migrator に載っている") as u32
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

async fn count(db: &DatabaseConnection, sql: &str) -> i64 {
    db.query_one_raw(Statement::from_string(db.get_database_backend(), sql))
        .await
        .expect("query")
        .expect("row")
        .try_get("", "n")
        .expect("n")
}

/// 親の行（プロジェクト・利用者）を作らずに済むよう、この接続だけ FK を止めて入れる
fn insert(values: &str) -> String {
    format!(
        "SET session_replication_role = replica;
         INSERT INTO forge_integrations (id, project_id, host, host_url, installation_id, repo_owner,
                                         repo_name, access_token_enc, token_expires_at, repo_id,
                                         webhook_id, webhook_secret_enc, created_by)
         VALUES (gen_random_uuid(), {values}, '{USER}');
         SET session_replication_role = origin;"
    )
}

fn github_row(project: &str) -> String {
    insert(&format!(
        "'{project}', 'github', 'https://github.com', 1, 'org', 'app', 'enc', now(), NULL, NULL, NULL"
    ))
}

fn forgejo_row(project: &str) -> String {
    insert(&format!(
        "'{project}', 'forgejo', 'https://code.example.org', NULL, 'org', 'app', NULL, NULL, 5, 6, 'secret'"
    ))
}

/// 正しい GitLab の行（入れ子の group・サブパスの host_url）。列を差し替えて外れを作る
fn gitlab_row(project: &str, host_url: &str, installation_id: &str, secret: &str) -> String {
    insert(&format!(
        "'{project}', 'gitlab', '{host_url}', {installation_id}, 'group/sub', 'app', NULL, NULL, 7, 8, {secret}"
    ))
}

const GOOD_URL: &str = "https://gitlab.example.org/gl";

#[tokio::test]
async fn gitlab_shape_is_accepted_and_others_are_kept() {
    let (admin, db, name) = fresh_db("mig_forge_gitlab").await;
    Migrator::up(&db, Some(before_target()))
        .await
        .expect("up to previous");

    // 前の版: GitLab の行は断られる。GitHub・Forgejo の行は入れておく
    exec(&db, &github_row(PROJECT_GITHUB))
        .await
        .expect("github");
    exec(&db, &forgejo_row(PROJECT_FORGEJO))
        .await
        .expect("forgejo");
    assert!(
        exec(
            &db,
            &gitlab_row(PROJECT_GITLAB, GOOD_URL, "NULL", "'secret'")
        )
        .await
        .is_err(),
        "前の版は gitlab を断る"
    );
    exec(&db, "SET session_replication_role = origin")
        .await
        .unwrap();

    Migrator::up(&db, None).await.expect("up");

    // 既存の行は残る
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM forge_integrations").await,
        2
    );

    // gitlab.com も self-hosted（サブパス）も同じ形で入る
    exec(
        &db,
        &gitlab_row(PROJECT_GITLAB, GOOD_URL, "NULL", "'secret'"),
    )
    .await
    .expect("self-hosted gitlab row");
    exec(
        &db,
        &gitlab_row(
            "00000000-0000-0000-0000-0000000000c2",
            "https://gitlab.com",
            "NULL",
            "'secret'",
        ),
    )
    .await
    .expect("gitlab.com row");

    // 形の外れは断る
    let rejected = [
        // host_url が空
        gitlab_row(
            "00000000-0000-0000-0000-0000000000d1",
            "",
            "NULL",
            "'secret'",
        ),
        // installation_id がある
        gitlab_row(
            "00000000-0000-0000-0000-0000000000d2",
            GOOD_URL,
            "9",
            "'secret'",
        ),
        // Webhook の秘密が無い
        gitlab_row(
            "00000000-0000-0000-0000-0000000000d3",
            GOOD_URL,
            "NULL",
            "NULL",
        ),
        // access_token_enc がある（GitLab の行はインストールのトークンを持たない）
        insert(
            "'00000000-0000-0000-0000-0000000000d4', 'gitlab', 'https://gitlab.com', NULL, 'g', 'a', \
             'enc', NULL, 7, 8, 'secret'",
        ),
        // repo_id が無い
        insert(
            "'00000000-0000-0000-0000-0000000000d5', 'gitlab', 'https://gitlab.com', NULL, 'g', 'a', \
             NULL, NULL, NULL, 8, 'secret'",
        ),
        // webhook_id が無い
        insert(
            "'00000000-0000-0000-0000-0000000000d6', 'gitlab', 'https://gitlab.com', NULL, 'g', 'a', \
             NULL, NULL, 7, NULL, 'secret'",
        ),
        // 知らないホスト
        insert(
            "'00000000-0000-0000-0000-0000000000d7', 'bitbucket', 'https://bitbucket.org', NULL, 'g', 'a', \
             NULL, NULL, 7, 8, 'secret'",
        ),
        // GitLab の行があるプロジェクトに足せない（project_id の UNIQUE）
        gitlab_row(PROJECT_GITLAB, GOOD_URL, "NULL", "'secret'"),
    ];
    for sql in rejected {
        assert!(exec(&db, &sql).await.is_err(), "断る: {sql}");
        exec(&db, "SET session_replication_role = origin")
            .await
            .unwrap();
    }
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM forge_integrations").await,
        4
    );

    // GitLab の行が残る間は戻さない。何も変えない
    let err = Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect_err("GitLab の行がある間は down を断る");
    assert!(err.to_string().contains("GitLab"), "手順を言う: {err}");
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM forge_integrations").await,
        4
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM pg_constraint
              WHERE conname = 'forge_integrations_host_shape_check'
                AND pg_get_constraintdef(oid) LIKE '%gitlab%'"
        )
        .await,
        1,
        "断ったら制約も GitLab を持ったまま"
    );

    // GitLab の行を消せば戻せる。GitHub・Forgejo の行は残り、制約は GitLab を断る
    exec(&db, "DELETE FROM forge_integrations WHERE host = 'gitlab'")
        .await
        .unwrap();
    Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect("down");
    assert_eq!(
        count(&db, "SELECT count(*) AS n FROM forge_integrations").await,
        2
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) AS n FROM pg_constraint
              WHERE conname = 'forge_integrations_host_shape_check'
                AND pg_get_constraintdef(oid) LIKE '%gitlab%'"
        )
        .await,
        0
    );
    assert!(
        exec(
            &db,
            &gitlab_row(PROJECT_GITLAB, GOOD_URL, "NULL", "'secret'")
        )
        .await
        .is_err(),
        "down の後は gitlab を断る"
    );
    exec(&db, "SET session_replication_role = origin")
        .await
        .unwrap();

    // 戻した後にもう一度 up できる
    Migrator::up(&db, None).await.expect("up again");
    exec(
        &db,
        &gitlab_row(PROJECT_GITLAB, GOOD_URL, "NULL", "'secret'"),
    )
    .await
    .expect("gitlab row after re-up");

    drop_db(admin, db, name).await;
}
