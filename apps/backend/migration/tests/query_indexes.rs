//! m20261205000000_query_indexes（TASK-643）。up で 8 本が列順と述語どおりに入り、
//! down でその 8 本だけが消え、再度の up で戻る。
use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Database, DatabaseConnection, Statement};

const EXPECTED: [(&str, &str); 8] = [
    ("idx_task_assignees_user", "(user_id, task_id)"),
    ("idx_project_members_user", "(user_id, project_id)"),
    (
        "idx_tasks_project_created",
        "(project_id, created_at DESC, id DESC) WHERE ((deleted_at IS NULL) AND (is_archived = false))",
    ),
    (
        "idx_tasks_project_updated",
        "(project_id, updated_at DESC, id DESC) WHERE ((deleted_at IS NULL) AND (is_archived = false))",
    ),
    ("idx_drive_folders_parent", "(parent_id)"),
    ("idx_drive_files_folder", "(folder_id)"),
    (
        "idx_drive_folder_shares_folder_user",
        "(folder_id, shared_with_user_id)",
    ),
    ("idx_tenants_owner", "(owner_id)"),
];

async fn indexdefs(db: &DatabaseConnection) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, _) in EXPECTED {
        let row = db
            .query_one_raw(Statement::from_sql_and_values(
                db.get_database_backend(),
                "SELECT indexdef FROM pg_indexes WHERE indexname = $1",
                [name.into()],
            ))
            .await
            .expect("pg_indexes");
        if let Some(row) = row {
            out.push((
                name.to_string(),
                row.try_get::<String>("", "indexdef").unwrap(),
            ));
        }
    }
    out
}

/// この migration より後に足された migration の数。先にそれらを戻してから
/// この 1 段だけを down し、後の migration のインデックスが数に混ざらないようにする
fn later_migrations() -> u32 {
    let migrations = Migrator::migrations();
    let at = migrations
        .iter()
        .position(|migration| migration.name() == "m20261205000000_query_indexes")
        .expect("m20261205000000_query_indexes が登録されている");
    (migrations.len() - at - 1) as u32
}

#[tokio::test]
async fn up_down_up_manages_exactly_the_eight_indexes() {
    let base = std::env::var("TEST_DATABASE_URL")
        .expect("TEST_DATABASE_URL を置いて撃つ（使い捨ての DB をその server に作る）");
    let admin = Database::connect(&base).await.expect("connect admin");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("mig_query_indexes_{nanos}");
    admin
        .execute_unprepared(&format!("CREATE DATABASE {name}"))
        .await
        .expect("create db");
    let server = base.split('?').next().unwrap();
    let url = format!("{}/{name}", server.rsplit_once('/').unwrap().0);
    let db = Database::connect(&url).await.expect("connect");

    Migrator::up(&db, None).await.expect("up");
    let defs = indexdefs(&db).await;
    assert_eq!(defs.len(), EXPECTED.len(), "{defs:#?}");
    for ((name, def), (expected_name, tail)) in defs.iter().zip(EXPECTED) {
        assert_eq!(name, expected_name);
        assert!(!def.contains("UNIQUE"), "非 UNIQUE: {def}");
        assert!(def.contains("USING btree"), "B-tree: {def}");
        assert!(def.ends_with(tail), "列順と述語: {def}");
    }
    let later = later_migrations();
    if later > 0 {
        Migrator::down(&db, Some(later))
            .await
            .expect("down later migrations");
    }
    assert_eq!(indexdefs(&db).await.len(), EXPECTED.len());
    let total_before: i64 = count_indexes(&db).await;

    Migrator::down(&db, Some(1)).await.expect("down");
    assert!(indexdefs(&db).await.is_empty(), "down で 8 本とも消える");
    assert_eq!(
        count_indexes(&db).await,
        total_before - 8,
        "down は他のインデックスを消さない"
    );

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(indexdefs(&db).await.len(), EXPECTED.len());

    db.close().await.expect("close");
    admin
        .execute_unprepared(&format!("DROP DATABASE {name}"))
        .await
        .expect("drop db");
}

async fn count_indexes(db: &DatabaseConnection) -> i64 {
    db.query_one_raw(Statement::from_string(
        db.get_database_backend(),
        "SELECT count(*) AS n FROM pg_indexes WHERE schemaname = 'public'",
    ))
    .await
    .expect("count")
    .expect("row")
    .try_get("", "n")
    .expect("n")
}
