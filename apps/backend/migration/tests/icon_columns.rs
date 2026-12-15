//! m20261210200000_icon_columns。アイコンの列の型と NULL を揃え、保存キーと URL の対応を CHECK で縛る。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to, versions};

const TARGET: &str = "m20261210200000_icon_columns";
const CHECKS: &str = "SELECT conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint
     WHERE conname LIKE '%storage_key_url_check' ORDER BY 1";
const COLUMNS: &str = "SELECT table_name || '.' || column_name || ' ' || data_type || ' '
         || is_nullable || ' ' || coalesce(column_default, '-')
     FROM information_schema.columns
     WHERE column_name = 'icon_url' AND table_name IN ('tenants', 'projects') ORDER BY 1";
const TENANTS: &str = "SELECT id::text || ' ' || coalesce(icon_url, '-') || ' '
         || coalesce(icon_storage_key, '-') FROM tenants ORDER BY id";
const PROJECTS: &str = "SELECT id::text || ' ' || coalesce(icon_url, '-') || ' '
         || coalesce(icon_storage_key, '-') FROM projects ORDER BY id";
const USERS: &str = "SELECT id::text || ' ' || coalesce(avatar_url, '-') || ' '
         || coalesce(avatar_storage_key, '-') FROM users ORDER BY id";

const RETIRED: &str =
    "SELECT table_name || ' ' || row_id || ' ' || storage_key || ' ' || coalesce(url, '-')
                         FROM retired_storage_keys ORDER BY table_name, row_id";

/// `existing_db` の合わない行から外れるキー
fn retired() -> Vec<String> {
    vec![
        format!("projects {} k2 https://cdn.example/a.png", id(302)),
        format!("projects {} k3 -", id(303)),
        format!("tenants {} k3 https://cdn.example/a.png", id(103)),
        format!("tenants {} k4 -", id(104)),
        format!("users {} k2 https://avatars.example/u2", id(2)),
        format!("users {} k3 -", id(3)),
        format!("users {} k4 https://x.example/v1/avatars/other", id(4)),
    ]
}

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

fn lit(v: Option<&str>) -> String {
    v.map_or("NULL".into(), |v| format!("'{v}'"))
}

async fn user(
    db: &DatabaseConnection,
    n: u32,
    url: Option<&str>,
    key: Option<&str>,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email, avatar_url, avatar_storage_key)
         VALUES ('{}', 'u{n}', 'u{n}@example.com', {}, {})",
        id(n),
        lit(url),
        lit(key),
    ))
    .await
    .map(|_| ())
}

/// `url` が None なら列を書かない（手前の DB では既定の `''` になる）
async fn tenant(
    db: &DatabaseConnection,
    n: u32,
    url: Option<&str>,
    key: Option<&str>,
) -> Result<(), DbErr> {
    let (col, val) = url.map_or((String::new(), String::new()), |u| {
        (", icon_url".into(), format!(", '{u}'"))
    });
    db.execute_unprepared(&format!(
        "INSERT INTO tenants (id, display_id, name, icon_storage_key{col})
         VALUES ('{}', 't{n}', 't{n}', {}{val})",
        id(100 + n),
        lit(key),
    ))
    .await
    .map(|_| ())
}

async fn project(
    db: &DatabaseConnection,
    n: u32,
    url: Option<&str>,
    key: Option<&str>,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO projects (id, name, tenant_id, key, icon_url, icon_storage_key)
         VALUES ('{}', 'p{n}', '{}', 'K{n}', {}, {})",
        id(300 + n),
        id(101),
        lit(url),
        lit(key),
    ))
    .await
    .map(|_| ())
}

/// 対象の手前（705）まで流した DB に、合う行・合わない行・画像なしの行を入れる
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    let before = position(TARGET);
    Migrator::up(&db, Some(before)).await.expect("up to before");
    assert!(!versions(&db).await.contains(&TARGET.to_string()));

    tenant(&db, 1, None, None).await.expect("t1 no icon");
    tenant(
        &db,
        2,
        Some("https://x.example/v1/tenant-icons/k2"),
        Some("k2"),
    )
    .await
    .expect("t2 ok");
    tenant(&db, 3, Some("https://cdn.example/a.png"), Some("k3"))
        .await
        .expect("t3 ext");
    tenant(&db, 4, None, Some("k4"))
        .await
        .expect("t4 empty url");
    tenant(&db, 5, Some("https://cdn.example/b.png"), None)
        .await
        .expect("t5 ext no key");

    project(
        &db,
        1,
        Some("https://x.example/v1/project-icons/k1"),
        Some("k1"),
    )
    .await
    .expect("p1 ok");
    project(&db, 2, Some("https://cdn.example/a.png"), Some("k2"))
        .await
        .expect("p2 ext");
    project(&db, 3, None, Some("k3")).await.expect("p3 null");
    project(&db, 4, None, None).await.expect("p4 none");

    user(&db, 1, Some("https://x.example/v1/avatars/k1"), Some("k1"))
        .await
        .expect("u1 ok");
    user(&db, 2, Some("https://avatars.example/u2"), Some("k2"))
        .await
        .expect("u2 ext");
    user(&db, 3, None, Some("k3")).await.expect("u3 null");
    user(
        &db,
        4,
        Some("https://x.example/v1/avatars/other"),
        Some("k4"),
    )
    .await
    .expect("u4 other key");
    db
}

#[tokio::test]
async fn existing_database_keeps_urls_and_clears_mismatched_keys() {
    let db = existing_db("icon_columns_existing").await;
    Migrator::up(&db, None).await.expect("up");

    assert_eq!(
        rows(&db, TENANTS).await,
        [
            format!("{} - -", id(101)),
            format!("{} https://x.example/v1/tenant-icons/k2 k2", id(102)),
            format!("{} https://cdn.example/a.png -", id(103)),
            format!("{} - -", id(104)),
            format!("{} https://cdn.example/b.png -", id(105)),
        ]
    );
    assert_eq!(
        rows(&db, PROJECTS).await,
        [
            format!("{} https://x.example/v1/project-icons/k1 k1", id(301)),
            format!("{} https://cdn.example/a.png -", id(302)),
            format!("{} - -", id(303)),
            format!("{} - -", id(304)),
        ]
    );
    assert_eq!(
        rows(&db, USERS).await,
        [
            format!("{} https://x.example/v1/avatars/k1 k1", id(1)),
            format!("{} https://avatars.example/u2 -", id(2)),
            format!("{} - -", id(3)),
            format!("{} https://x.example/v1/avatars/other -", id(4)),
        ]
    );
    assert_eq!(
        rows(&db, COLUMNS).await,
        [
            "projects.icon_url text YES -",
            "tenants.icon_url text YES -"
        ]
    );
    // 外したキーは表・行・URL と一緒に残る（ストレージの実体を後から回収できる）
    assert_eq!(rows(&db, RETIRED).await, retired());
}

#[tokio::test]
async fn fresh_and_existing_databases_reach_the_same_schema() {
    let fresh = scratch_db("icon_columns_fresh").await;
    Migrator::up(&fresh, None).await.expect("up fresh");
    let existing = existing_db("icon_columns_same").await;
    Migrator::up(&existing, None).await.expect("up existing");

    let checks = rows(&fresh, CHECKS).await;
    assert_eq!(checks.len(), 3, "{checks:?}");
    assert_eq!(rows(&existing, CHECKS).await, checks);
    assert_eq!(rows(&existing, COLUMNS).await, rows(&fresh, COLUMNS).await);
    assert_eq!(rows(&fresh, RETIRED).await, Vec::<String>::new());
}

#[tokio::test]
async fn checks_refuse_keys_without_their_delivery_url() {
    let db = scratch_db("icon_columns_checks").await;
    Migrator::up(&db, None).await.expect("up");
    tenant(&db, 1, None, None).await.expect("base tenant");

    let bad = [
        (None, "url null"),
        (Some("https://x.example/v1/{kind}/other"), "other key"),
        (Some("https://x.example/v1/{kind}/kx"), "key with suffix"),
        (Some("https://cdn.example/a.png"), "external url"),
    ];
    for (n, (kind, constraint)) in [
        ("tenant-icons", "tenants_icon_storage_key_url_check"),
        ("project-icons", "projects_icon_storage_key_url_check"),
        ("avatars", "users_avatar_storage_key_url_check"),
    ]
    .into_iter()
    .enumerate()
    {
        let n = n as u32 * 10 + 10;
        for (i, (url, why)) in bad.iter().enumerate() {
            let url = url.map(|u| u.replace("{kind}", kind));
            let i = n + i as u32;
            let result = match kind {
                "tenant-icons" => tenant(&db, i, url.as_deref(), Some("k")).await,
                "project-icons" => project(&db, i, url.as_deref(), Some("k")).await,
                _ => user(&db, i, url.as_deref(), Some("k")).await,
            };
            let err = result.expect_err(why);
            assert!(err.to_string().contains(constraint), "{why}: {err}");
        }
        // 対照: 配信 URL とキー、キーなしの外の URL、何も無い行は入る
        let ok = format!("https://x.example/v1/{kind}/k");
        let (a, b, c) = (n + 5, n + 6, n + 7);
        match kind {
            "tenant-icons" => {
                tenant(&db, a, Some(&ok), Some("k"))
                    .await
                    .expect("delivery url");
                tenant(&db, b, Some("https://cdn.example/a.png"), None)
                    .await
                    .expect("external");
                db.execute_unprepared(&format!(
                    "INSERT INTO tenants (id, display_id, name, icon_url) VALUES ('{}', 't{c}', 't{c}', NULL)",
                    id(100 + c)
                ))
                .await
                .expect("null url");
            }
            "project-icons" => {
                project(&db, a, Some(&ok), Some("k"))
                    .await
                    .expect("delivery url");
                project(&db, b, Some("https://cdn.example/a.png"), None)
                    .await
                    .expect("external");
                project(&db, c, None, None).await.expect("none");
            }
            _ => {
                user(&db, a, Some(&ok), Some("k"))
                    .await
                    .expect("delivery url");
                user(&db, b, Some("https://cdn.example/a.png"), None)
                    .await
                    .expect("external");
                user(&db, c, None, None).await.expect("none");
            }
        }
    }
}

#[tokio::test]
async fn down_restores_the_columns_and_up_runs_again() {
    let db = existing_db("icon_columns_down").await;
    Migrator::up(&db, None).await.expect("up");

    // 後ろに足された版ごと、対象まで戻す
    Migrator::down(&db, Some(steps_down_to(TARGET)))
        .await
        .expect("down to before");
    assert_eq!(
        rows(&db, COLUMNS).await,
        [
            "projects.icon_url character varying YES -",
            "tenants.icon_url text NO ''::text",
        ]
    );
    assert_eq!(rows(&db, CHECKS).await, Vec::<String>::new());
    assert_eq!(
        rows(
            &db,
            "SELECT count(*)::text FROM tenants WHERE icon_url = ''"
        )
        .await,
        ["2"]
    );
    // 外したキーは元の行へ戻る
    assert_eq!(
        rows(&db, USERS).await,
        [
            format!("{} https://x.example/v1/avatars/k1 k1", id(1)),
            format!("{} https://avatars.example/u2 k2", id(2)),
            format!("{} - k3", id(3)),
            format!("{} https://x.example/v1/avatars/other k4", id(4)),
        ]
    );
    assert_eq!(
        rows(
            &db,
            "SELECT count(*)::text FROM pg_tables WHERE tablename = 'retired_storage_keys'"
        )
        .await,
        ["0"]
    );

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(rows(&db, RETIRED).await, retired());
    assert_eq!(rows(&db, CHECKS).await.len(), 3);
    assert_eq!(
        rows(
            &db,
            "SELECT count(*)::text FROM tenants WHERE icon_url IS NULL"
        )
        .await,
        ["2"]
    );
}

#[tokio::test]
async fn down_keeps_keys_it_cannot_put_back() {
    let db = existing_db("icon_columns_down_keep").await;
    Migrator::up(&db, None).await.expect("up");
    // 上げた後に、外れたキーの行へ新しい画像が入る・行が消える
    db.execute_unprepared(&format!(
        "UPDATE users SET avatar_url = 'https://x.example/v1/avatars/k9', avatar_storage_key = 'k9'
          WHERE id = '{}';
         DELETE FROM projects WHERE id = '{}'",
        id(2),
        id(303),
    ))
    .await
    .expect("change rows");

    Migrator::down(&db, Some(steps_down_to(TARGET)))
        .await
        .expect("down to before");
    // 戻せたキーは表から消え、戻せないキーは表に残る。新しいキーは上書きしない
    assert_eq!(
        rows(&db, RETIRED).await,
        [
            format!("projects {} k3 -", id(303)),
            format!("users {} k2 https://avatars.example/u2", id(2)),
        ]
    );
    assert_eq!(
        rows(
            &db,
            &format!(
                "SELECT avatar_storage_key FROM users WHERE id = '{}'",
                id(2)
            )
        )
        .await,
        ["k9"]
    );

    // 表が残った DB にも、もう一度上げられる
    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(rows(&db, RETIRED).await, retired());
}

#[tokio::test]
async fn down_puts_back_the_latest_key_of_a_row() {
    let db = existing_db("icon_columns_down_latest").await;
    Migrator::up(&db, None).await.expect("up");
    // 前の down で残った古いキーが、同じ行にもう 1 つある
    db.execute_unprepared(&format!(
        "INSERT INTO retired_storage_keys (table_name, row_id, storage_key, retired_at)
         VALUES ('users', '{}', 'k99', now() - interval '1 day')",
        id(3),
    ))
    .await
    .expect("older key");

    Migrator::down(&db, Some(steps_down_to(TARGET)))
        .await
        .expect("down to before");
    assert_eq!(
        rows(
            &db,
            &format!(
                "SELECT avatar_storage_key FROM users WHERE id = '{}'",
                id(3)
            )
        )
        .await,
        ["k3"]
    );
    assert_eq!(rows(&db, RETIRED).await, [format!("users {} k99 -", id(3))]);
}
