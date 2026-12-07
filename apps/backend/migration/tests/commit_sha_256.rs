//! m20261207000000_commit_sha_256（TASK-129）。up で forge の SHA の二列が 64 桁に広がり、
//! 64 桁の SHA がそのまま入る。down は 40 桁を超える行が残っていれば切り詰めずに断り、
//! 無くなれば 40 桁に戻す。reviews の SHA の列には手を入れない。
use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};

/// (表, 列) と、その列の長さの上限（無ければ `None`）
async fn widths(db: &DatabaseConnection) -> Vec<(String, Option<i32>)> {
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT table_name || '.' || column_name AS col, character_maximum_length AS len
               FROM information_schema.columns
              WHERE (table_name, column_name) IN (('forge_commits', 'sha'),
                                                  ('forge_pull_requests', 'head_sha'),
                                                  ('reviews', 'head_sha'),
                                                  ('reviews', 'pr_head_sha'))
              ORDER BY 1",
        ))
        .await
        .expect("columns");
    rows.into_iter()
        .map(|row| {
            (
                row.try_get::<String>("", "col").unwrap(),
                row.try_get::<Option<i32>>("", "len").unwrap(),
            )
        })
        .collect()
}

fn expect_widths(forge: i32) -> Vec<(String, Option<i32>)> {
    vec![
        ("forge_commits.sha".into(), Some(forge)),
        ("forge_pull_requests.head_sha".into(), Some(forge)),
        ("reviews.head_sha".into(), None),
        ("reviews.pr_head_sha".into(), None),
    ]
}

async fn shas(db: &DatabaseConnection) -> Vec<String> {
    db.query_all_raw(Statement::from_string(
        db.get_database_backend(),
        // 列の型を up/down で変えるので、結果の型を text に固めて同じ文を使い回せるようにする
        "SELECT sha::text AS sha FROM forge_commits ORDER BY sha",
    ))
    .await
    .expect("select")
    .into_iter()
    .map(|row| row.try_get::<String>("", "sha").unwrap())
    .collect()
}

/// この migration を戻すのに要る down の数（後に足された migration も一緒に戻す）。
/// 末に migration が足されても、down(1) が別の migration を戻さないようにする
fn steps_back_to_target() -> u32 {
    let migrations = Migrator::migrations();
    let at = migrations
        .iter()
        .position(|migration| migration.name() == "m20261207000000_commit_sha_256")
        .expect("m20261207000000_commit_sha_256 が登録されている");
    (migrations.len() - at) as u32
}

#[tokio::test]
async fn up_widens_the_forge_sha_columns_and_down_refuses_to_truncate() {
    let base = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL を置いて撃つ（使い捨ての DB をその server に作る）");
    let admin = Database::connect(&base).await.expect("connect admin");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("mig_commit_sha_256_{nanos}");
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create db");
    let server = base.split('?').next().unwrap();
    let url = format!("{}/{name}", server.rsplit_once('/').unwrap().0);
    let db = Database::connect(&url).await.expect("connect");

    Migrator::up(&db, None).await.expect("up");
    assert_eq!(widths(&db).await, expect_widths(64));

    // 64 桁の SHA が切られずに入る。親の行を作らずに済むよう、この接続だけ FK を止める
    let sha256 = "ab".repeat(32);
    let sha1 = "cd".repeat(20);
    for sha in [&sha256, &sha1] {
        db.execute_unprepared(&format!(
            "SET session_replication_role = replica;
             INSERT INTO forge_commits (id, project_id, host, host_url, repo_owner, repo_name,
                                        sha, message, author_name, committed_at, html_url)
             VALUES (gen_random_uuid(), gen_random_uuid(), 'forgejo', 'https://f.example',
                     'o', 'r', '{sha}', 'm', 'a', now(), 'https://f.example/o/r/commit/{sha}');
             SET session_replication_role = origin;"
        ))
        .await
        .expect("insert");
    }
    let mut expected = vec![sha256.clone(), sha1.clone()];
    expected.sort();
    assert_eq!(shas(&db).await, expected);

    // 64 桁が残る間は戻さない（切り詰めると別の commit を指す）
    let err = Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect_err("64 桁の行が残る間は down を断る");
    assert!(
        err.to_string().contains("forge_commits.sha"),
        "どの列か言う: {err}"
    );
    assert_eq!(widths(&db).await, expect_widths(64), "断ったら何も変えない");
    assert_eq!(shas(&db).await, expected, "行も変えない");

    // 40 桁だけになれば戻せる
    db.execute_unprepared("DELETE FROM forge_commits WHERE char_length(sha) > 40")
        .await
        .expect("delete");
    Migrator::down(&db, Some(steps_back_to_target()))
        .await
        .expect("down");
    assert_eq!(widths(&db).await, expect_widths(40));
    assert_eq!(shas(&db).await, vec![sha1.clone()], "40 桁の行は残る");

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(widths(&db).await, expect_widths(64));

    db.close().await.expect("close");
    admin
        .execute_unprepared(&format!("DROP DATABASE {name}"))
        .await
        .expect("drop db");
}
