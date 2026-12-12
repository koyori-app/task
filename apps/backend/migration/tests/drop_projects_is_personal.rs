//! m20261210190000_drop_projects_is_personal。個人プロジェクトの印を `personal_owner_id` だけにする。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, versions};

const NEW_INDEX: &str = "CREATE UNIQUE INDEX idx_projects_personal_owner ON public.projects \
     USING btree (tenant_id, personal_owner_id) WHERE (personal_owner_id IS NOT NULL)";
const OLD_INDEX: &str = "CREATE UNIQUE INDEX idx_projects_personal_owner ON public.projects \
     USING btree (tenant_id, personal_owner_id) WHERE (is_personal = true)";
const PROJECTS: &str = "SELECT id::text || ' ' || coalesce(personal_owner_id::text, '-')
     FROM projects ORDER BY id";
const TARGET: &str = "m20261210190000_drop_projects_is_personal";

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

async fn index_def(db: &DatabaseConnection) -> Vec<String> {
    rows(
        db,
        "SELECT indexdef::text FROM pg_indexes WHERE indexname = 'idx_projects_personal_owner'",
    )
    .await
}

async fn has_is_personal(db: &DatabaseConnection) -> bool {
    rows(
        db,
        "SELECT count(*)::text FROM information_schema.columns
          WHERE table_name = 'projects' AND column_name = 'is_personal'",
    )
    .await
        == ["1"]
}

/// 対象の手前（704）まで流した DB に、利用者 3 人とテナント 2 つを入れる
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    let before = position(TARGET);
    Migrator::up(&db, Some(before)).await.expect("up to before");
    assert!(!versions(&db).await.contains(&TARGET.to_string()));
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email)
           SELECT ('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid,
                  'u' || n, 'u' || n || '@example.com'
             FROM generate_series(1, 3) n;
         INSERT INTO tenants (id, display_id, name)
           VALUES ('{}', 't1', 't1'), ('{}', 't2', 't2')",
        id(101),
        id(102),
    ))
    .await
    .expect("seed");
    db
}

/// 列のある DB（704 まで）へ入れる
async fn project_then(
    db: &DatabaseConnection,
    n: u32,
    tenant: u32,
    is_personal: bool,
    owner: Option<u32>,
) {
    db.execute_unprepared(&format!(
        "INSERT INTO projects (id, name, tenant_id, key, is_personal, personal_owner_id)
         VALUES ('{}', 'p{n}', '{}', 'K{n}', {is_personal}, {})",
        id(300 + n),
        id(tenant),
        owner.map_or("NULL".into(), |o| format!("'{}'", id(o))),
    ))
    .await
    .expect("insert project");
}

/// 列を消した DB へ入れる
async fn project_now(
    db: &DatabaseConnection,
    n: u32,
    tenant: u32,
    owner: Option<u32>,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO projects (id, name, tenant_id, key, personal_owner_id)
         VALUES ('{}', 'p{n}', '{}', 'K{n}', {})",
        id(300 + n),
        id(tenant),
        owner.map_or("NULL".into(), |o| format!("'{}'", id(o))),
    ))
    .await
    .map(|_| ())
}

#[tokio::test]
async fn fresh_database_drops_the_column() {
    let db = scratch_db("drop_personal_fresh").await;
    Migrator::up(&db, None).await.expect("up");
    assert!(!has_is_personal(&db).await);
    assert_eq!(index_def(&db).await, [NEW_INDEX]);
}

#[tokio::test]
async fn existing_database_keeps_rows_and_reaches_the_same_schema() {
    let db = existing_db("drop_personal_existing").await;
    project_then(&db, 1, 101, true, Some(1)).await;
    project_then(&db, 2, 102, true, Some(1)).await;
    project_then(&db, 3, 101, false, None).await;
    project_then(&db, 4, 102, false, None).await;
    let before = rows(&db, PROJECTS).await;

    Migrator::up(&db, None).await.expect("up");

    assert_eq!(rows(&db, PROJECTS).await, before);
    assert!(!has_is_personal(&db).await);
    assert_eq!(index_def(&db).await, [NEW_INDEX]);
}

#[tokio::test]
async fn mismatched_rows_stop_the_migration_unchanged() {
    let db = existing_db("drop_personal_mismatch").await;
    project_then(&db, 1, 101, true, Some(1)).await;
    project_then(&db, 2, 101, true, None).await; // 持ち主の無い個人プロジェクト
    project_then(&db, 3, 101, false, Some(2)).await; // 持ち主のある共有プロジェクト
    project_then(&db, 4, 101, false, None).await;
    let applied = versions(&db).await;

    let err = Migrator::up(&db, None).await.expect_err("mismatch");
    let message = err.to_string();
    assert!(message.contains(&id(302)), "{message}");
    assert!(message.contains(&id(303)), "{message}");
    assert!(!message.contains(&id(301)), "{message}");
    assert!(!message.contains(&id(304)), "{message}");
    assert_eq!(versions(&db).await, applied);
    assert!(has_is_personal(&db).await);
    assert_eq!(index_def(&db).await, [OLD_INDEX]);

    // 仕様書の案内どおり 2 つの列を揃える。片方の列だけでは直らない向き（持ち主の無い行を共有に、持ち主のある行を個人に）で直す
    db.execute_unprepared(&format!(
        "UPDATE projects SET is_personal = false, personal_owner_id = NULL WHERE id = '{}';
         UPDATE projects SET is_personal = true, personal_owner_id = '{}' WHERE id = '{}'",
        id(302),
        id(2),
        id(303),
    ))
    .await
    .expect("fix");
    Migrator::up(&db, None).await.expect("up after fix");
    assert!(!has_is_personal(&db).await);
}

#[tokio::test]
async fn new_index_refuses_a_second_personal_project_only() {
    let db = scratch_db("drop_personal_index").await;
    Migrator::up(&db, None).await.expect("up");
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email) VALUES
           ('{}', 'u1', 'u1@example.com'), ('{}', 'u2', 'u2@example.com');
         INSERT INTO tenants (id, display_id, name)
           VALUES ('{}', 't1', 't1'), ('{}', 't2', 't2')",
        id(1),
        id(2),
        id(101),
        id(102),
    ))
    .await
    .expect("seed");

    project_now(&db, 1, 101, Some(1)).await.expect("personal");
    let err = project_now(&db, 2, 101, Some(1))
        .await
        .expect_err("second personal");
    assert!(
        err.to_string().contains("idx_projects_personal_owner"),
        "{err}"
    );
    // 対照: 別テナントの同じ持ち主、別の持ち主、持ち主の無い行 2 つは入る
    project_now(&db, 3, 102, Some(1))
        .await
        .expect("other tenant");
    project_now(&db, 4, 101, Some(2))
        .await
        .expect("other owner");
    project_now(&db, 5, 101, None).await.expect("shared");
    project_now(&db, 6, 101, None).await.expect("shared");
}

#[tokio::test]
async fn down_restores_the_column_and_up_runs_again() {
    let db = existing_db("drop_personal_down").await;
    project_then(&db, 1, 101, true, Some(1)).await;
    project_then(&db, 2, 101, false, None).await;
    Migrator::up(&db, None).await.expect("up");

    // 後ろに足された版ごと、対象まで戻す
    let after = Migrator::migrations().len() as u32 - position(TARGET);
    Migrator::down(&db, Some(after))
        .await
        .expect("down to before");
    assert!(has_is_personal(&db).await);
    assert_eq!(index_def(&db).await, [OLD_INDEX]);
    assert_eq!(
        rows(
            &db,
            "SELECT count(*)::text FROM projects
              WHERE is_personal <> (personal_owner_id IS NOT NULL)"
        )
        .await,
        ["0"]
    );
    assert_eq!(
        rows(
            &db,
            "SELECT id::text FROM projects WHERE is_personal ORDER BY 1"
        )
        .await,
        [id(301)]
    );

    Migrator::up(&db, None).await.expect("up again");
    assert!(!has_is_personal(&db).await);
    assert_eq!(index_def(&db).await, [NEW_INDEX]);
}
