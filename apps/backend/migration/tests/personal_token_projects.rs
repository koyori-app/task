//! m20261210220000_personal_token_projects。PAT のプロジェクトの制限を結合表へ移す。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to};

const TARGET: &str = "m20261210220000_personal_token_projects";
/// トークンごとの「制限の有無|結合表の行（project の末尾 3 桁、昇順）」
const BINDINGS: &str = "SELECT right(t.id::text, 3) || '|' || t.project_restricted::text || '|'
         || coalesce((SELECT string_agg(right(b.project_id::text, 3), ',' ORDER BY b.project_id)
                        FROM personal_token_projects b WHERE b.token_id = t.id), '')
     FROM personal_tokens t ORDER BY 1";
/// 結合表の列・索引・制約の定義
const SHAPE: &str = "SELECT column_name || '|' || data_type || '|' || is_nullable || '|'
         || coalesce(column_default, '-')
     FROM information_schema.columns
     WHERE table_name = 'personal_token_projects'
        OR (table_name = 'personal_tokens' AND column_name IN ('project_restricted', 'allowed_project_ids'))
  UNION ALL
  SELECT indexdef FROM pg_indexes WHERE tablename = 'personal_token_projects'
  UNION ALL
  SELECT conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint
   WHERE conrelid = 'personal_token_projects'::regclass
  ORDER BY 1";

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

/// 対象の手前まで流した DB。テナント t101 にプロジェクト p201・p202・p203 がある（p209 は無い）。
/// `tokens` は `(トークンの番号, allowed_project_ids の SQL 式)`
async fn existing_db(label: &str, tokens: &[(u32, String)]) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position(TARGET)))
        .await
        .expect("up to before");
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email) VALUES ('{u1}', 'u1', 'u1@example.com');
         INSERT INTO tenants (id, display_id, name) VALUES ('{t1}', 't1', 't1');
         INSERT INTO projects (id, name, tenant_id, key) VALUES
           ('{p1}', 'p1', '{t1}', 'PA'), ('{p2}', 'p2', '{t1}', 'PB'), ('{p3}', 'p3', '{t1}', 'PC')",
        u1 = id(1),
        t1 = id(101),
        p1 = id(201),
        p2 = id(202),
        p3 = id(203),
    ))
    .await
    .expect("seed");
    for (n, allowed) in tokens {
        db.execute_unprepared(&format!(
            "INSERT INTO personal_tokens
               (id, name, token_last_four, token_hash, user_id, allowed_project_ids)
             VALUES ('{}', 't{n}', 'abcd', 'h{n}', '{}', {allowed})",
            id(*n),
            id(1),
        ))
        .await
        .expect("seed token");
    }
    db
}

fn array(ids: &[u32]) -> String {
    let items: Vec<String> = ids.iter().map(|n| format!("\"{}\"", id(*n))).collect();
    format!("'[{}]'::jsonb", items.join(","))
}

/// NULL・JSON の null・[]・重複のある 2 つ・消えたものだけ・実在と消えたものの混在
fn usual_tokens() -> Vec<(u32, String)> {
    vec![
        (301, "NULL".into()),
        (302, "'null'::jsonb".into()),
        (303, "'[]'::jsonb".into()),
        (304, array(&[202, 201, 202])),
        (305, array(&[209])),
        (306, array(&[209, 203])),
    ]
}

const MIGRATED: [&str; 6] = [
    "301|false|",
    "302|false|",
    "303|true|",
    "304|true|201,202",
    "305|true|",
    "306|true|203",
];

#[tokio::test]
async fn existing_restrictions_move_to_the_join_table() {
    let db = existing_db("ptp_up", &usual_tokens()).await;

    Migrator::up(&db, None).await.expect("up");

    assert_eq!(rows(&db, BINDINGS).await, MIGRATED);
    assert!(
        rows(
            &db,
            "SELECT column_name::text FROM information_schema.columns
              WHERE table_name = 'personal_tokens' AND column_name = 'allowed_project_ids'",
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn values_that_are_not_uuid_arrays_stop_the_migration_unchanged() {
    for (label, broken) in [
        ("ptp_object", "'{\"a\": 1}'::jsonb"),
        ("ptp_string", "'\"x\"'::jsonb"),
        ("ptp_element", "'[\"not-a-uuid\"]'::jsonb"),
        ("ptp_number", "'[1]'::jsonb"),
    ] {
        let mut tokens = usual_tokens();
        tokens.push((399, broken.to_string()));
        let db = existing_db(label, &tokens).await;
        let before = rows(
            &db,
            "SELECT coalesce(allowed_project_ids::text, '-') FROM personal_tokens ORDER BY id",
        )
        .await;

        let err = Migrator::up(&db, None).await.expect_err(label);

        let message = err.to_string();
        assert!(message.contains(&id(399)), "{label}: {err}");
        assert!(!message.contains(&id(304)), "{label}: {err}");
        assert_eq!(
            rows(
                &db,
                "SELECT coalesce(allowed_project_ids::text, '-') FROM personal_tokens ORDER BY id"
            )
            .await,
            before,
            "{label}"
        );
        assert!(
            rows(
                &db,
                "SELECT tablename::text FROM pg_tables WHERE tablename = 'personal_token_projects'"
            )
            .await
            .is_empty(),
            "{label}"
        );
    }
}

#[tokio::test]
async fn constraints_cascade_and_keep_the_restriction() {
    let db = existing_db("ptp_constraints", &usual_tokens()).await;
    Migrator::up(&db, None).await.expect("up");
    let insert = |token: u32, project: u32| {
        format!(
            "INSERT INTO personal_token_projects (token_id, project_id) VALUES ('{}', '{}')",
            id(token),
            id(project)
        )
    };
    let refused = |result: Result<_, DbErr>, constraint: &str| {
        let err = result.expect_err(constraint);
        assert!(err.to_string().contains(constraint), "{err}");
    };

    refused(
        db.execute_unprepared(&insert(399, 201)).await,
        "personal_token_projects_token_id_fkey",
    );
    refused(
        db.execute_unprepared(&insert(303, 209)).await,
        "personal_token_projects_project_id_fkey",
    );
    refused(
        db.execute_unprepared(&insert(304, 201)).await,
        "personal_token_projects_pkey",
    );
    db.execute_unprepared(&insert(303, 201))
        .await
        .expect("insert");

    // プロジェクトを消すと行は消えるが、制限は残る
    db.execute_unprepared(&format!("DELETE FROM projects WHERE id = '{}'", id(201)))
        .await
        .expect("delete project");
    assert_eq!(
        rows(&db, BINDINGS).await,
        [
            "301|false|",
            "302|false|",
            "303|true|",
            "304|true|202",
            "305|true|",
            "306|true|203",
        ]
    );
    // トークンを消すと行も消える
    db.execute_unprepared(&format!(
        "DELETE FROM personal_tokens WHERE id = '{}'",
        id(304)
    ))
    .await
    .expect("delete token");
    assert_eq!(
        rows(
            &db,
            "SELECT count(*)::text FROM personal_token_projects WHERE project_id = '00000000-0000-0000-0000-000000000202'",
        )
        .await,
        ["0"]
    );
}

#[tokio::test]
async fn down_restores_sorted_arrays_and_up_migrates_again() {
    let db = existing_db("ptp_round_trip", &usual_tokens()).await;
    Migrator::up(&db, None).await.expect("up");

    Migrator::down(&db, Some(steps_down_to(TARGET)))
        .await
        .expect("down");

    assert_eq!(
        rows(
            &db,
            "SELECT right(id::text, 3) || '|' || coalesce(allowed_project_ids::text, '-')
               FROM personal_tokens ORDER BY 1",
        )
        .await,
        [
            "301|-".to_string(),
            "302|-".into(),
            "303|[]".into(),
            format!("304|[\"{}\", \"{}\"]", id(201), id(202)),
            "305|[]".into(),
            format!("306|[\"{}\"]", id(203)),
        ]
    );
    assert!(
        rows(
            &db,
            "SELECT tablename::text FROM pg_tables WHERE tablename = 'personal_token_projects'"
        )
        .await
        .is_empty()
    );

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(rows(&db, BINDINGS).await, MIGRATED);
}

#[tokio::test]
async fn fresh_database_gets_the_same_shape() {
    let fresh = scratch_db("ptp_fresh").await;
    Migrator::up(&fresh, None).await.expect("up");
    let existing = existing_db("ptp_fresh_existing", &usual_tokens()).await;
    Migrator::up(&existing, None).await.expect("up existing");

    let shape = rows(&fresh, SHAPE).await;
    assert_eq!(
        shape,
        [
            "CREATE INDEX idx_personal_token_projects_project ON public.personal_token_projects USING btree (project_id)",
            "CREATE UNIQUE INDEX personal_token_projects_pkey ON public.personal_token_projects USING btree (token_id, project_id)",
            "personal_token_projects_pkey PRIMARY KEY (token_id, project_id)",
            "personal_token_projects_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE",
            "personal_token_projects_token_id_fkey FOREIGN KEY (token_id) REFERENCES personal_tokens(id) ON DELETE CASCADE",
            "project_id|uuid|NO|-",
            "project_restricted|boolean|NO|false",
            "token_id|uuid|NO|-",
        ]
    );
    assert_eq!(shape, rows(&existing, SHAPE).await);
}
