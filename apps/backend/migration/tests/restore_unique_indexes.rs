//! m20261210130000_restore_unique_indexes。個人プロジェクトの持ち主とログイン名の部分 UNIQUE。
mod support;

use migration::Migrator;
use migration::squash::{APALIS, INITIAL};
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{after, position, rows, scratch_db, versions};

const INDEXDEFS: [&str; 2] = [
    "CREATE UNIQUE INDEX idx_oauth_connections_provider_login ON public.oauth_connections \
     USING btree (provider, instance_url, provider_login) NULLS NOT DISTINCT \
     WHERE (provider_login IS NOT NULL)",
    "CREATE UNIQUE INDEX idx_projects_personal_owner ON public.projects \
     USING btree (tenant_id, personal_owner_id) WHERE (personal_owner_id IS NOT NULL)",
];
const HOLDERS: &str =
    "SELECT provider_user_id::text FROM oauth_connections WHERE provider_login = 'dup' ORDER BY 1";

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

async fn indexdefs(db: &DatabaseConnection) -> Vec<String> {
    rows(
        db,
        "SELECT indexdef::text FROM pg_indexes WHERE indexname IN
           ('idx_oauth_connections_provider_login', 'idx_projects_personal_owner') ORDER BY indexname",
    )
    .await
}

/// 対象の手前まで流した DB（既存の DB の形）に、利用者 9 人とテナント 2 つを入れる
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(
        &db,
        Some(position("m20261210130000_restore_unique_indexes")),
    )
    .await
    .expect("up to before");
    assert_eq!(versions(&db).await, [APALIS, INITIAL]);
    seed(&db).await;
    db
}

async fn seed(db: &DatabaseConnection) {
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email)
           SELECT ('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid,
                  'u' || n, 'u' || n || '@example.com'
             FROM generate_series(1, 9) n;
         INSERT INTO tenants (id, display_id, name, owner_id)
           VALUES ('{t1}', 't1', 't1', '{owner}'), ('{t2}', 't2', 't2', '{owner}')",
        t1 = id(101),
        t2 = id(102),
        owner = id(1),
    ))
    .await
    .expect("seed");
}

fn quoted(value: Option<&str>) -> String {
    value.map_or("NULL".into(), |v| format!("'{v}'"))
}

/// 接続 `n` を利用者 `n` に張る。`provider_user_id` は `p{n}`
async fn connect(
    db: &DatabaseConnection,
    n: u32,
    provider: &str,
    instance_url: Option<&str>,
    login: Option<&str>,
    updated_at: &str,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO oauth_connections
           (id, user_id, provider, provider_user_id, instance_url, provider_login, updated_at)
         VALUES ('{}', '{}', '{provider}', 'p{n}', {}, {}, '{updated_at}')",
        id(200 + n),
        id(n),
        quoted(instance_url),
        quoted(login),
    ))
    .await
    .map(|_| ())
}

async fn project(
    db: &DatabaseConnection,
    n: u32,
    tenant: u32,
    personal_owner: Option<u32>,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO projects (id, name, tenant_id, key, is_personal, personal_owner_id)
         VALUES ('{}', 'p{n}', '{}', 'K{n}', {}, {})",
        id(300 + n),
        id(tenant),
        personal_owner.is_some(),
        quoted(personal_owner.map(id).as_deref()),
    ))
    .await
    .map(|_| ())
}

/// 全部流した DB（`is_personal` の列が無い）用の [`project`]
async fn project_now(
    db: &DatabaseConnection,
    n: u32,
    tenant: u32,
    personal_owner: Option<u32>,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO projects (id, name, tenant_id, key, personal_owner_id)
         VALUES ('{}', 'p{n}', '{}', 'K{n}', {})",
        id(300 + n),
        id(tenant),
        quoted(personal_owner.map(id).as_deref()),
    ))
    .await
    .map(|_| ())
}

/// 同じ `(github, NULL, 'dup')` の 3 行。新しい時刻の 2 行のうち id の大きい方は `p3`、古い行は id が最大の `p9`
async fn duplicated_logins(db: &DatabaseConnection) {
    for (n, updated_at) in [(2, "2026-02-01"), (3, "2026-02-01"), (9, "2026-01-01")] {
        connect(db, n, "github", None, Some("dup"), updated_at)
            .await
            .expect("duplicated login");
    }
}

#[tokio::test]
async fn fresh_database_gets_both_indexes_and_down_drops_them() {
    let db = scratch_db("restore_fresh").await;
    Migrator::up(&db, None).await.expect("up");
    assert_eq!(indexdefs(&db).await, INDEXDEFS);

    // 後ろの増分（forge_repositories・reviews の FK・オーナーの所属行・ステータスの区分・種別の CHECK・is_personal の削除）と合わせて 7 本戻す
    Migrator::down(&db, Some(after("m20261210130000_restore_unique_indexes")))
        .await
        .expect("down");
    assert!(indexdefs(&db).await.is_empty());
    assert_eq!(versions(&db).await, [APALIS, INITIAL]);

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(indexdefs(&db).await, INDEXDEFS);
}

#[tokio::test]
async fn duplicated_logins_move_to_the_newest_connection() {
    let db = existing_db("restore_logins").await;
    duplicated_logins(&db).await;
    // 別のインスタンスの同名と、名前の無い行には触れない
    for (n, url) in [(4, "https://a.example"), (5, "https://b.example")] {
        connect(&db, n, "forgejo", Some(url), Some("dup"), "2026-01-01")
            .await
            .expect("other instance");
    }
    for n in [6, 7] {
        connect(&db, n, "github", None, None, "2026-01-01")
            .await
            .expect("no login");
    }
    let all = "SELECT provider_user_id::text FROM oauth_connections ORDER BY 1";
    let before = rows(&db, all).await;

    Migrator::up(&db, None).await.expect("up");

    assert_eq!(rows(&db, HOLDERS).await, ["p3", "p4", "p5"]);
    assert_eq!(rows(&db, all).await, before);
    assert_eq!(indexdefs(&db).await, INDEXDEFS);
}

#[tokio::test]
async fn duplicated_personal_projects_stop_the_migration_unchanged() {
    let db = existing_db("restore_personal").await;
    project(&db, 1, 101, Some(1)).await.expect("personal");
    project(&db, 2, 101, Some(1)).await.expect("duplicate");
    // 対照: 別テナントの個人プロジェクトと、持ち主の無い通常のプロジェクトは重複ではない
    project(&db, 3, 102, Some(1)).await.expect("other tenant");
    project(&db, 4, 101, None).await.expect("plain");
    project(&db, 5, 101, None).await.expect("plain");
    duplicated_logins(&db).await;

    let err = Migrator::up(&db, None).await.expect_err("duplicate owner");
    let message = err.to_string();
    assert!(message.contains("tenant_id / personal_owner_id"), "{err}");
    assert!(message.contains(&format!("{}/{}", id(101), id(1))), "{err}");
    assert!(!message.contains(&id(102)), "{err}");
    assert_eq!(versions(&db).await, [APALIS, INITIAL]);
    assert!(indexdefs(&db).await.is_empty());
    assert_eq!(rows(&db, HOLDERS).await, ["p2", "p3", "p9"]);
    let projects = "SELECT count(*)::text FROM projects";
    assert_eq!(rows(&db, projects).await, ["5"]);

    db.execute_unprepared(&format!("DELETE FROM projects WHERE id = '{}'", id(302)))
        .await
        .expect("delete duplicate");
    Migrator::up(&db, None).await.expect("up after fix");
    assert_eq!(indexdefs(&db).await, INDEXDEFS);
    assert_eq!(rows(&db, projects).await, ["4"]);
    assert_eq!(rows(&db, HOLDERS).await, ["p3"]);
}

#[tokio::test]
async fn indexes_refuse_duplicates_only() {
    let db = scratch_db("restore_refuse").await;
    Migrator::up(&db, None).await.expect("up");
    // 全部流した後の tenants に owner_id は無い。この検査はオーナーを使わない
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email)
           SELECT ('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid,
                  'u' || n, 'u' || n || '@example.com'
             FROM generate_series(1, 9) n;
         INSERT INTO tenants (id, display_id, name)
           VALUES ('{}', 't1', 't1'), ('{}', 't2', 't2')",
        id(101),
        id(102),
    ))
    .await
    .expect("seed");
    let refused = |result: Result<(), DbErr>, index: &str| {
        let err = result.expect_err(index);
        assert!(err.to_string().contains(index), "{err}");
    };
    let login_index = "idx_oauth_connections_provider_login";
    let at = "2026-01-01";

    // instance_url が NULL どうしも重複として拒む
    connect(&db, 1, "github", None, Some("x"), at)
        .await
        .expect("first");
    refused(
        connect(&db, 2, "github", None, Some("x"), at).await,
        login_index,
    );
    connect(&db, 3, "forgejo", Some("https://a.example"), Some("x"), at)
        .await
        .expect("other provider");
    refused(
        connect(&db, 4, "forgejo", Some("https://a.example"), Some("x"), at).await,
        login_index,
    );
    // 対照: 別のインスタンスの同名と、名前の無い行は入る
    connect(&db, 5, "forgejo", Some("https://b.example"), Some("x"), at)
        .await
        .expect("other instance");
    connect(&db, 6, "github", None, None, at)
        .await
        .expect("no login");
    connect(&db, 7, "github", None, None, at)
        .await
        .expect("no login");

    project_now(&db, 1, 101, Some(1)).await.expect("personal");
    refused(
        project_now(&db, 2, 101, Some(1)).await,
        "idx_projects_personal_owner",
    );
    project_now(&db, 3, 102, Some(1))
        .await
        .expect("other tenant");
    project_now(&db, 4, 101, Some(2))
        .await
        .expect("other owner");
}
