//! m20261210160000_tenant_owner_member。オーナーを `tenant_members` の `Owner` の行へ移す。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to};

const OWNER_INDEX: &str = "CREATE UNIQUE INDEX idx_tenant_members_owner ON public.tenant_members \
     USING btree (tenant_id) WHERE ((role)::text = 'Owner'::text)";
/// 所属行の全部（id・テナント・利用者・ロール・所属）
const MEMBERS: &str = "SELECT concat_ws('|', id, right(tenant_id::text, 3),
                              right(user_id::text, 1), role, department, \"position\", team)
                         FROM tenant_members ORDER BY tenant_id, user_id, id";
/// `up` の前の「テナントごとのオーナーと、画面に出る所属」。所属行があれば行、無ければ tenants の列
const OWNERS_BEFORE: &str =
    "SELECT concat_ws('|', right(t.id::text, 3), right(t.owner_id::text, 1),
               CASE WHEN m.id IS NULL THEN t.owner_department ELSE m.department END,
               CASE WHEN m.id IS NULL THEN t.owner_position ELSE m.\"position\" END,
               CASE WHEN m.id IS NULL THEN t.owner_team ELSE m.team END)
          FROM tenants t
          LEFT JOIN tenant_members m ON m.tenant_id = t.id AND m.user_id = t.owner_id
         ORDER BY 1";
/// `up` の後の同じもの
const OWNERS_AFTER: &str =
    "SELECT concat_ws('|', right(tenant_id::text, 3), right(user_id::text, 1),
               department, \"position\", team)
          FROM tenant_members WHERE role = 'Owner' ORDER BY 1";
/// `down` の後の tenants の列だけ（所属行を見ない）
const OWNERS_DOWN: &str = "SELECT concat_ws('|', right(id::text, 3), right(owner_id::text, 1),
               owner_department, owner_position, owner_team)
          FROM tenants ORDER BY 1";

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

async fn columns(db: &DatabaseConnection, table: &str) -> Vec<String> {
    rows(
        db,
        &format!(
            "SELECT column_name::text FROM information_schema.columns
              WHERE table_name = '{table}' ORDER BY ordinal_position"
        ),
    )
    .await
}

async fn owner_index(db: &DatabaseConnection) -> Vec<String> {
    rows(
        db,
        "SELECT indexdef::text FROM pg_indexes WHERE indexname = 'idx_tenant_members_owner'",
    )
    .await
}

async fn member(
    db: &DatabaseConnection,
    n: u32,
    tenant: u32,
    user: u32,
    role: &str,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO tenant_members (id, tenant_id, user_id, role)
         VALUES ('{}', '{}', '{}', '{role}')",
        id(n),
        id(tenant),
        id(user),
    ))
    .await
    .map(|_| ())
}

async fn invitation(db: &DatabaseConnection, n: u32, role: &str) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO tenant_invitations (id, tenant_id, email, role, invited_by, expires_at)
         VALUES ('{}', '{}', 'i{n}@example.com', '{role}', '{}', now())",
        id(n),
        id(101),
        id(1),
    ))
    .await
    .map(|_| ())
}

/// 対象の手前まで流した DB（既存の DB の形）。
///
/// - t101: オーナー u1 に所属行が無い。所属は tenants の列（開発・部長・基盤）
/// - t102: オーナー u2 が `Admin` の所属行を持つ（行は営業、tenants の列は開発）。u3 は Member、u4 は Viewer
/// - t103: オーナーは t101 と同じ u1。所属はどこにも無い。u2 は Member
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position("m20261210160000_tenant_owner_member")))
        .await
        .expect("up to before");
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email)
           SELECT ('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid,
                  'u' || n, 'u' || n || '@example.com'
             FROM generate_series(1, 5) n;
         INSERT INTO tenants (id, display_id, name, owner_id,
                              owner_department, owner_position, owner_team) VALUES
           ('{t1}', 't1', 't1', '{u1}', '開発', '部長', '基盤'),
           ('{t2}', 't2', 't2', '{u2}', '開発', NULL, NULL),
           ('{t3}', 't3', 't3', '{u1}', NULL, NULL, NULL);
         INSERT INTO tenant_members (id, tenant_id, user_id, role, department, \"position\", team) VALUES
           ('{m1}', '{t2}', '{u2}', 'Admin', '営業', NULL, '東日本'),
           ('{m2}', '{t2}', '{u3}', 'Member', '経理', NULL, NULL),
           ('{m3}', '{t2}', '{u4}', 'Viewer', NULL, NULL, NULL),
           ('{m4}', '{t3}', '{u2}', 'Member', NULL, NULL, NULL)",
        t1 = id(101),
        t2 = id(102),
        t3 = id(103),
        u1 = id(1),
        u2 = id(2),
        u3 = id(3),
        u4 = id(4),
        m1 = id(201),
        m2 = id(202),
        m3 = id(203),
        m4 = id(204),
    ))
    .await
    .expect("seed");
    db
}

/// `up` の後の形。`before` は `up` の前の [`OWNERS_BEFORE`]
async fn assert_migrated(db: &DatabaseConnection, before: &[String]) {
    assert_eq!(rows(db, OWNERS_AFTER).await, before);
    assert_eq!(
        before,
        ["101|1|開発|部長|基盤", "102|2|営業|東日本", "103|1"]
    );
    // オーナーが持っていた所属行は id も所属もそのままで、ロールだけが変わる。ほかの行は変わらない
    // 足したのは、所属行の無かったオーナー 2 人（id は gen_random_uuid）の行だけ
    let members: Vec<String> = rows(db, MEMBERS)
        .await
        .into_iter()
        .map(|row| {
            let (_, rest) = row.split_once('|').expect("id");
            if rest.starts_with("101|1|") || rest.starts_with("103|1|") {
                format!("<generated>|{rest}")
            } else {
                row
            }
        })
        .collect();
    assert_eq!(
        members,
        [
            "<generated>|101|1|Owner|開発|部長|基盤".to_string(),
            format!("{}|102|2|Owner|営業|東日本", id(201)),
            format!("{}|102|3|Member|経理", id(202)),
            format!("{}|102|4|Viewer", id(203)),
            "<generated>|103|1|Owner".to_string(),
            format!("{}|103|2|Member", id(204)),
        ]
    );
    let columns = columns(db, "tenants").await;
    assert!(
        !columns.iter().any(|c| c.starts_with("owner_")),
        "{columns:?}"
    );
    assert_eq!(owner_index(db).await, [OWNER_INDEX]);
    assert_eq!(rows(db, "SELECT count(*)::text FROM tenants").await, ["3"]);
}

#[tokio::test]
async fn owners_become_owner_rows_and_keep_their_profile() {
    let db = existing_db("owner_up").await;
    let before = rows(&db, OWNERS_BEFORE).await;

    Migrator::up(&db, None).await.expect("up");

    assert_migrated(&db, &before).await;

    // gen_random_uuid の末尾が既存行の末尾（201/202）と同じでも既存行と取り違えない
    db.execute_unprepared(&format!(
        "UPDATE tenant_members SET id = '11111111-1111-4111-8111-111111111202'
          WHERE tenant_id = '{}' AND user_id = '{}';
         UPDATE tenant_members SET id = '22222222-2222-4222-8222-222222222201'
          WHERE tenant_id = '{}' AND user_id = '{}'",
        id(101),
        id(1),
        id(103),
        id(1),
    ))
    .await
    .expect("set generated ids");
    assert_migrated(&db, &before).await;
}

#[tokio::test]
async fn a_bot_owner_stops_the_migration_unchanged() {
    let db = existing_db("owner_bot").await;
    // BOT は t101 に属し、t104 の持ち主になっている（作れる経路は無い。DB で直に作る）
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email, account_kind, bot_tenant_id)
           VALUES ('{bot}', 'bot', '{bot}@bots.task.invalid', 'bot', '{t1}');
         INSERT INTO tenants (id, display_id, name, owner_id) VALUES ('{t4}', 't4', 't4', '{bot}')",
        bot = id(9),
        t1 = id(101),
        t4 = id(104),
    ))
    .await
    .expect("seed bot owner");
    let members = rows(&db, MEMBERS).await;
    let owners = rows(&db, OWNERS_DOWN).await;

    let err = Migrator::up(&db, None).await.expect_err("bot owner");

    let message = err.to_string();
    assert!(message.contains(&id(104)), "{err}");
    assert!(!message.contains(&id(101)), "{err}");
    assert_eq!(rows(&db, MEMBERS).await, members);
    assert_eq!(rows(&db, OWNERS_DOWN).await, owners);
    assert!(owner_index(&db).await.is_empty());

    // 対照: 持ち主を人へ付け替えれば通る
    db.execute_unprepared(&format!(
        "UPDATE tenants SET owner_id = '{}' WHERE id = '{}'",
        id(5),
        id(104),
    ))
    .await
    .expect("fix owner");
    Migrator::up(&db, None).await.expect("up after fix");
    assert_eq!(rows(&db, OWNERS_AFTER).await.len(), 4);
}

#[tokio::test]
async fn constraints_keep_one_owner_and_refuse_owner_invitations() {
    let db = existing_db("owner_constraints").await;
    Migrator::up(&db, None).await.expect("up");
    let refused = |result: Result<(), DbErr>, constraint: &str| {
        let err = result.expect_err(constraint);
        assert!(err.to_string().contains(constraint), "{err}");
    };

    // 同じテナントに 2 人目の Owner は入らない。Owner 以外は入る
    refused(
        member(&db, 301, 101, 5, "Owner").await,
        "idx_tenant_members_owner",
    );
    member(&db, 302, 101, 5, "Admin").await.expect("admin");
    refused(
        db.execute_unprepared(&format!(
            "UPDATE tenant_members SET role = 'Owner' WHERE id = '{}'",
            id(302)
        ))
        .await
        .map(|_| ()),
        "idx_tenant_members_owner",
    );
    refused(
        member(&db, 303, 101, 4, "Root").await,
        "tenant_members_role_check",
    );

    refused(
        invitation(&db, 401, "Owner").await,
        "tenant_invitations_role_check",
    );
    invitation(&db, 402, "Admin").await.expect("admin invite");
    invitation(&db, 403, "Viewer").await.expect("viewer invite");

    // テナントを消すと Owner の行も消える
    db.execute_unprepared(&format!("DELETE FROM tenants WHERE id = '{}'", id(103)))
        .await
        .expect("delete tenant");
    assert_eq!(rows(&db, OWNERS_AFTER).await.len(), 2);
}

#[tokio::test]
async fn down_restores_the_owner_columns_and_up_migrates_again() {
    let db = existing_db("owner_round_trip").await;
    let before = rows(&db, OWNERS_BEFORE).await;
    Migrator::up(&db, None).await.expect("up");

    Migrator::down(
        &db,
        Some(steps_down_to("m20261210160000_tenant_owner_member")),
    )
    .await
    .expect("down");

    // オーナーと所属は tenants の列だけで up の前と同じに読める
    assert_eq!(rows(&db, OWNERS_DOWN).await, before);
    assert_eq!(
        rows(
            &db,
            "SELECT count(*)::text FROM tenant_members WHERE role = 'Owner'"
        )
        .await,
        ["0"]
    );
    assert!(owner_index(&db).await.is_empty());
    assert_eq!(
        rows(
            &db,
            "SELECT indexdef::text FROM pg_indexes WHERE indexname = 'idx_tenants_owner'",
        )
        .await,
        ["CREATE INDEX idx_tenants_owner ON public.tenants USING btree (owner_id)"]
    );
    assert_eq!(
        rows(
            &db,
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
              WHERE conname IN ('tenants_owner_id_fkey', 'tenant_members_role_check',
                                'tenant_invitations_role_check') ORDER BY conname",
        )
        .await,
        [
            "CHECK (((role)::text = ANY ((ARRAY['Admin'::character varying, \
             'Member'::character varying, 'Viewer'::character varying])::text[])))",
            "FOREIGN KEY (owner_id) REFERENCES users(id)",
        ]
    );
    // up の前にオーナーが持っていた所属行（201）は戻らない。ほかの行は残る
    assert_eq!(
        rows(&db, MEMBERS).await,
        [
            format!("{}|102|3|Member|経理", id(202)),
            format!("{}|102|4|Viewer", id(203)),
            format!("{}|103|2|Member", id(204)),
        ]
    );

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(rows(&db, OWNERS_AFTER).await, before);
    assert_eq!(owner_index(&db).await, [OWNER_INDEX]);
}

#[tokio::test]
async fn fresh_database_gets_the_same_shape() {
    let fresh = scratch_db("owner_fresh").await;
    Migrator::up(&fresh, None).await.expect("up");
    let existing = existing_db("owner_fresh_existing").await;
    Migrator::up(&existing, None).await.expect("up existing");

    assert_eq!(owner_index(&fresh).await, [OWNER_INDEX]);
    assert_eq!(
        columns(&fresh, "tenants").await,
        columns(&existing, "tenants").await
    );
    assert_eq!(
        columns(&fresh, "tenant_members").await,
        columns(&existing, "tenant_members").await
    );
    let checks = "SELECT conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint
                   WHERE conname IN ('tenant_members_role_check', 'tenant_invitations_role_check')
                   ORDER BY conname";
    let fresh_checks = rows(&fresh, checks).await;
    assert_eq!(fresh_checks.len(), 2);
    assert_eq!(fresh_checks, rows(&existing, checks).await);
}
