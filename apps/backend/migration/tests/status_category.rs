//! m20261210170000_status_category。ステータスの bool 5 列を区分と既定の参照へ移す。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{position, rows, scratch_db, steps_down_to};

/// `up` の前の読み手が選ぶもの: プロジェクトごとの既定、既定の完了、作業中とレビュー待ちの移動先
const POINTERS_BEFORE: &str = "SELECT concat_ws('|', right(p.id::text, 3),
       coalesce((SELECT right(s.id::text, 3) FROM project_statuses s
                  WHERE s.project_id = p.id AND s.is_default
                  ORDER BY s.\"position\", s.id LIMIT 1), '-'),
       coalesce((SELECT right(s.id::text, 3) FROM project_statuses s
                  WHERE s.project_id = p.id AND s.is_done_state
                  ORDER BY s.is_default_done DESC, s.\"position\", s.id LIMIT 1), '-'),
       coalesce((SELECT right(s.id::text, 3) FROM project_statuses s
                  WHERE s.project_id = p.id AND s.is_in_progress_state AND NOT s.is_done_state
                  ORDER BY s.\"position\", s.id LIMIT 1), '-'),
       coalesce((SELECT right(s.id::text, 3) FROM project_statuses s
                  WHERE s.project_id = p.id AND s.is_review_state AND NOT s.is_done_state
                  ORDER BY s.\"position\", s.id LIMIT 1), '-'))
  FROM projects p ORDER BY 1";
/// `up` の後の同じもの
const POINTERS_AFTER: &str = "SELECT concat_ws('|', right(p.id::text, 3),
       coalesce(right(p.default_status_id::text, 3), '-'),
       coalesce(right(p.default_done_status_id::text, 3), '-'),
       coalesce((SELECT right(s.id::text, 3) FROM project_statuses s
                  WHERE s.project_id = p.id AND s.category = 'in_progress'
                  ORDER BY s.\"position\", s.id LIMIT 1), '-'),
       coalesce((SELECT right(s.id::text, 3) FROM project_statuses s
                  WHERE s.project_id = p.id AND s.category = 'review'
                  ORDER BY s.\"position\", s.id LIMIT 1), '-'))
  FROM projects p ORDER BY 1";
const DONE_BEFORE: &str =
    "SELECT right(id::text, 3) || '|' || is_done_state FROM project_statuses ORDER BY 1";
const DONE_AFTER: &str =
    "SELECT right(id::text, 3) || '|' || (category = 'done') FROM project_statuses ORDER BY 1";
const CATEGORIES: &str =
    "SELECT right(id::text, 3) || '|' || category FROM project_statuses ORDER BY 1";
/// 旗の矛盾が無い行（301〜305）の旗
const CLEAN_FLAGS: &str = "SELECT concat_ws('|', right(id::text, 3), is_default, is_done_state,
                                  is_default_done, is_review_state, is_in_progress_state)
                             FROM project_statuses
                            WHERE right(id::text, 3) BETWEEN '301' AND '305' ORDER BY 1";
const COUNTS: &str = "SELECT (SELECT count(*) FROM project_statuses)::text || '|' ||
                             (SELECT count(*) FROM tasks)::text";
const CONSTRAINTS: &str = "SELECT conname || ' ' || pg_get_constraintdef(oid) FROM pg_constraint
     WHERE conrelid IN ('project_statuses'::regclass, 'projects'::regclass) ORDER BY 1";

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

async fn columns(db: &DatabaseConnection, table: &str) -> Vec<String> {
    rows(
        db,
        &format!(
            "SELECT column_name || ' ' || data_type || ' ' || is_nullable || ' ' ||
                    coalesce(column_default, '-')
               FROM information_schema.columns
              WHERE table_name = '{table}' ORDER BY column_name"
        ),
    )
    .await
}

/// 対象の手前まで流した DB（既存の DB の形）。
///
/// - p201: 旗の組み合わせ 7 通り。301 が既定、305 が既定の完了。306・307 は矛盾した行で、
///   307 は完了でないのに `is_default_done` を持つ。タスクが 2 件
/// - p202: 既定が 2 行（並び順は 312 が先）。完了が 2 行で `is_default_done` が無い（314 が先）
/// - p203: 既定も完了も無い
/// - p204: ステータスが無い
async fn existing_db(label: &str) -> DatabaseConnection {
    let db = scratch_db(label).await;
    Migrator::up(&db, Some(position("m20261210170000_status_category")))
        .await
        .expect("up to before");
    let uuid = "('00000000-0000-0000-0000-' || lpad(n::text, 12, '0'))::uuid";
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email) VALUES ('{u}', 'u1', 'u1@example.com');
         INSERT INTO tenants (id, display_id, name) VALUES ('{t}', 't1', 't1');
         INSERT INTO projects (id, name, tenant_id, key)
           SELECT {uuid}, 'p' || n, '{t}', 'P' || n FROM generate_series(201, 204) n;
         INSERT INTO project_statuses (id, project_id, name, color, \"position\", is_default,
                                       is_done_state, is_default_done, is_review_state,
                                       is_in_progress_state)
           SELECT {uuid}, ('00000000-0000-0000-0000-' || lpad(p::text, 12, '0'))::uuid,
                  's' || n, '#000000', pos, d, done, dd, review, wip
             FROM (VALUES
               (301, 201, 0, true,  false, false, false, false),
               (302, 201, 1, false, false, false, false, true),
               (303, 201, 2, false, false, false, true,  false),
               (304, 201, 3, false, true,  false, false, false),
               (305, 201, 4, false, true,  true,  false, false),
               (306, 201, 5, false, true,  false, true,  false),
               (307, 201, 6, false, false, true,  true,  true),
               (311, 202, 1, true,  false, false, false, false),
               (312, 202, 0, true,  false, false, false, false),
               (313, 202, 3, false, true,  false, false, false),
               (314, 202, 2, false, true,  false, false, false),
               (321, 203, 0, false, false, false, false, false)
             ) v(n, p, pos, d, done, dd, review, wip);
         INSERT INTO tasks (id, project_id, seq_id, title, status_id, created_by) VALUES
           ('{k1}', '{p1}', 1, 'a', '{s1}', '{u}'), ('{k2}', '{p1}', 2, 'b', '{s5}', '{u}')",
        u = id(1),
        t = id(101),
        p1 = id(201),
        s1 = id(301),
        s5 = id(305),
        k1 = id(401),
        k2 = id(402),
    ))
    .await
    .expect("seed");
    db
}

/// `up` の後の形。`before` は `up` の前の [`POINTERS_BEFORE`]
async fn assert_migrated(db: &DatabaseConnection, before: &[String]) {
    assert_eq!(
        rows(db, CATEGORIES).await,
        [
            "301|todo",
            "302|in_progress",
            "303|review",
            "304|done",
            "305|done",
            "306|done",
            "307|review",
            "311|todo",
            "312|todo",
            "313|done",
            "314|done",
            "321|todo",
        ]
    );
    // 既定・既定の完了・自動移動の移動先は、旧い読み手が選んでいたものと同じ
    assert_eq!(rows(db, POINTERS_AFTER).await, before);
    assert_eq!(
        before,
        [
            "201|301|305|302|303",
            "202|312|314|-|-",
            "203|-|-|-|-",
            "204|-|-|-|-",
        ]
    );
    let columns = columns(db, "project_statuses").await;
    assert!(columns.iter().all(|c| !c.starts_with("is_")), "{columns:?}");
}

#[tokio::test]
async fn flags_become_one_category_and_project_pointers() {
    let db = existing_db("status_up").await;
    let before = rows(&db, POINTERS_BEFORE).await;
    let done = rows(&db, DONE_BEFORE).await;
    let counts = rows(&db, COUNTS).await;

    Migrator::up(&db, None).await.expect("up");

    assert_migrated(&db, &before).await;
    assert_eq!(rows(&db, DONE_AFTER).await, done);
    assert_eq!(rows(&db, COUNTS).await, counts);
    assert_eq!(counts, ["12|2"]);
}

#[tokio::test]
async fn constraints_keep_category_and_pointers_valid() {
    let db = existing_db("status_constraints").await;
    Migrator::up(&db, None).await.expect("up");
    let exec = |sql: String| {
        let db = &db;
        async move { db.execute_unprepared(&sql).await.map(|_| ()) }
    };
    let refused = |result: Result<(), DbErr>, constraint: &str| {
        let err = result.expect_err(constraint);
        assert!(err.to_string().contains(constraint), "{err}");
    };

    // 別プロジェクトのステータスは既定にできない。同じプロジェクトのステータスならできる
    refused(
        exec(format!(
            "UPDATE projects SET default_status_id = '{}' WHERE id = '{}'",
            id(311),
            id(201)
        ))
        .await,
        "projects_default_status_fkey",
    );
    refused(
        exec(format!(
            "UPDATE projects SET default_done_status_id = '{}' WHERE id = '{}'",
            id(313),
            id(201)
        ))
        .await,
        "projects_default_done_status_fkey",
    );
    exec(format!(
        "UPDATE projects SET default_status_id = '{}' WHERE id = '{}'",
        id(302),
        id(201)
    ))
    .await
    .expect("same project");

    // 既定のステータスは消せない。既定でないステータスは消せる
    refused(
        exec(format!(
            "DELETE FROM project_statuses WHERE id = '{}'",
            id(302)
        ))
        .await,
        "projects_default_status_fkey",
    );
    refused(
        exec(format!(
            "DELETE FROM project_statuses WHERE id = '{}'",
            id(314)
        ))
        .await,
        "projects_default_done_status_fkey",
    );
    exec(format!(
        "DELETE FROM project_statuses WHERE id = '{}'",
        id(303)
    ))
    .await
    .expect("delete non-default");

    let insert = |n: u32, category: &'static str| {
        exec(format!(
            "INSERT INTO project_statuses (id, project_id, name, color, \"position\", category)
             VALUES ('{}', '{}', 'n{n}', '#000000', 9, '{category}')",
            id(n),
            id(203),
        ))
    };
    refused(
        insert(331, "blocked").await,
        "project_statuses_category_check",
    );
    insert(332, "in_progress").await.expect("in_progress");

    // プロジェクトを消すと、既定が指すステータスごと消える
    exec(format!("DELETE FROM projects WHERE id = '{}'", id(202)))
        .await
        .expect("delete project");
    assert_eq!(
        rows(
            &db,
            &format!(
                "SELECT count(*)::text FROM project_statuses WHERE project_id = '{}'",
                id(202)
            )
        )
        .await,
        ["0"]
    );
}

#[tokio::test]
async fn down_restores_the_flags_and_up_migrates_again() {
    let db = existing_db("status_round_trip").await;
    let before = rows(&db, POINTERS_BEFORE).await;
    let clean = rows(&db, CLEAN_FLAGS).await;
    let done = rows(&db, DONE_BEFORE).await;
    let constraints = rows(&db, CONSTRAINTS).await;
    let status_columns = columns(&db, "project_statuses").await;
    let project_columns = columns(&db, "projects").await;
    Migrator::up(&db, None).await.expect("up");
    assert_migrated(&db, &before).await;
    let first_up = rows(&db, CATEGORIES).await;

    Migrator::down(&db, Some(steps_down_to("m20261210170000_status_category")))
        .await
        .expect("down");

    // 旧い読み手が選ぶものと、矛盾の無い行の旗は up の前と同じ
    assert_eq!(rows(&db, POINTERS_BEFORE).await, before);
    assert_eq!(rows(&db, CLEAN_FLAGS).await, clean);
    assert_eq!(rows(&db, DONE_BEFORE).await, done);
    // 新しい列と制約は残らない
    assert_eq!(rows(&db, CONSTRAINTS).await, constraints);
    assert_eq!(columns(&db, "project_statuses").await, status_columns);
    assert_eq!(columns(&db, "projects").await, project_columns);
    // 同じ区分の 2 行目（307）は旗の無いステータスへ戻る
    assert_eq!(
        rows(
            &db,
            &format!(
                "SELECT concat_ws('|', is_review_state, is_in_progress_state, is_default_done)
                   FROM project_statuses WHERE id = '{}'",
                id(307)
            )
        )
        .await,
        ["f|f|f"]
    );

    // もう 1 度上げても、既定と移動先は同じ。旗を失った 307 だけが `todo` になる
    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(rows(&db, POINTERS_AFTER).await, before);
    assert_eq!(rows(&db, DONE_AFTER).await, done);
    let changed: Vec<String> = rows(&db, CATEGORIES)
        .await
        .into_iter()
        .filter(|row| !first_up.contains(row))
        .collect();
    assert_eq!(changed, ["307|todo"]);
}

#[tokio::test]
async fn fresh_database_gets_the_same_shape() {
    let fresh = scratch_db("status_fresh").await;
    Migrator::up(&fresh, None).await.expect("up");
    let existing = existing_db("status_fresh_existing").await;
    Migrator::up(&existing, None).await.expect("up existing");

    for table in ["project_statuses", "projects"] {
        let fresh_columns = columns(&fresh, table).await;
        assert_eq!(fresh_columns, columns(&existing, table).await);
        assert!(
            fresh_columns.iter().all(|c| !c.starts_with("is_d")
                && !c.starts_with("is_review")
                && !c.starts_with("is_in_progress")),
            "{fresh_columns:?}"
        );
    }
    let fresh_constraints = rows(&fresh, CONSTRAINTS).await;
    assert_eq!(fresh_constraints, rows(&existing, CONSTRAINTS).await);
    for expected in [
        "project_statuses_category_check CHECK",
        "project_statuses_project_id_id_key UNIQUE (project_id, id)",
        "projects_default_status_fkey FOREIGN KEY (id, default_status_id) \
         REFERENCES project_statuses(project_id, id)",
        "projects_default_done_status_fkey FOREIGN KEY (id, default_done_status_id) \
         REFERENCES project_statuses(project_id, id)",
    ] {
        assert!(
            fresh_constraints.iter().any(|c| c.starts_with(expected)),
            "{expected}: {fresh_constraints:?}"
        );
    }
}
