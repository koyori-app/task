//! m20261210150000_reviews_pull_request_fk。`reviews` は `pull_request_id` で PR 行を指し、
//! PR を値で指す列と題・作者・head の控えを持たない。
mod support;

use migration::Migrator;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, DatabaseConnection};
use support::{after, position, rows, scratch_db};

const GITHUB: &str = "'github', 'https://github.com'";
const FORGEJO: &str = "'forgejo', 'https://code.example'";
const UNLINKED: &str = "'', ''";
const DROPPED: [&str; 10] = [
    "host",
    "host_url",
    "integration_id",
    "pr_author",
    "pr_head_checked_at",
    "pr_head_sha",
    "pr_number",
    "pr_title",
    "repo_name",
    "repo_owner",
];
const UNIQUE_DEF: &str = "SELECT pg_get_constraintdef(oid) FROM pg_constraint
    WHERE conrelid = 'reviews'::regclass AND contype = 'u'";
const INDEXES: &str = "SELECT indexname || ' ' || indexdef FROM pg_indexes
    WHERE tablename = 'reviews' AND indexname LIKE 'idx_%' ORDER BY 1";
/// PR 行の `プロジェクトの名前|host|owner/name|番号|題|作者|head|state|html_url|updated_at`。
/// `up` が足した行の `updated_at` は `up` を流した時刻なので、空で出す
const PULL_REQUESTS: &str =
    "SELECT concat_ws('|', pj.name, fr.host, fr.owner || '/' || fr.name, p.number,
           p.title, p.author_handle, coalesce(p.head_sha, '-'), p.state, p.html_url,
           CASE WHEN p.updated_at < now() - interval '1 hour'
                THEN to_char(p.updated_at AT TIME ZONE 'UTC', 'MM-DD HH24') ELSE '' END)
      FROM forge_pull_requests p
      JOIN forge_repositories fr ON fr.id = p.repository_id
      JOIN projects pj ON pj.id = p.project_id
     ORDER BY 1";

/// 入れるラウンドの (id, project, integration_id とリポジトリ, 番号, round, 題, 作者, head の控え, 確認時刻)
type Round<'a> = (
    u32,
    &'a str,
    String,
    i32,
    i32,
    &'a str,
    &'a str,
    &'a str,
    &'a str,
);

fn id(n: u32) -> String {
    format!("00000000-0000-0000-0000-{n:012}")
}

async fn columns(db: &DatabaseConnection, table: &str) -> Vec<String> {
    rows(
        db,
        &format!(
            "SELECT column_name::text FROM information_schema.columns
              WHERE table_schema = 'public' AND table_name = '{table}' ORDER BY 1"
        ),
    )
    .await
}

async fn count(db: &DatabaseConnection, from: &str) -> String {
    rows(db, &format!("SELECT count(*)::text FROM {from}"))
        .await
        .remove(0)
}

/// 全ラウンドの `id|project_id|host|host_url|owner|name|番号|round|integration_id`。`up` の前は行の列から読む
async fn snapshot_before(db: &DatabaseConnection) -> Vec<String> {
    rows(
        db,
        "SELECT concat_ws('|', id, project_id, host, host_url, repo_owner, repo_name, pr_number, round,
                          coalesce(integration_id::text, '-'))
           FROM reviews ORDER BY id",
    )
    .await
}

/// `up` の後は PR 行とリポジトリの行を辿って読む。PR 行の `project_id` がラウンドと違えば、その行は出ない。
/// `integration_id` は列が無いので、控えの側から落として比べる
async fn snapshot_after(db: &DatabaseConnection) -> Vec<String> {
    rows(
        db,
        "SELECT concat_ws('|', r.id, r.project_id, fr.host, fr.host_url, fr.owner, fr.name, p.number, r.round)
           FROM reviews r
           JOIN forge_pull_requests p ON p.id = r.pull_request_id AND p.project_id = r.project_id
           JOIN forge_repositories fr ON fr.id = p.repository_id AND fr.project_id = r.project_id
          ORDER BY r.id",
    )
    .await
}

fn without_integration(snapshot: &[String]) -> Vec<String> {
    snapshot
        .iter()
        .map(|row| row.rsplit_once('|').unwrap().0.to_owned())
        .collect()
}

/// `pr_author` が埋まっていた（作者への通知の判定が済んでいた）ラウンドの id の下 4 桁
const NOTIFIED: [&str; 6] = ["1001", "1003", "1004", "1007", "1010", "1011"];

async fn short_ids(db: &DatabaseConnection, condition: &str) -> Vec<String> {
    rows(
        db,
        &format!("SELECT right(id::text, 4) FROM reviews WHERE {condition} ORDER BY 1"),
    )
    .await
}

/// 対象の手前まで流した DB（既存の DB の形）にラウンドを入れる。`up` の前の控えも返す
async fn existing_db(label: &str) -> (DatabaseConnection, Vec<String>) {
    let db = scratch_db(label).await;
    Migrator::up(
        &db,
        Some(position("m20261210150000_reviews_pull_request_fk")),
    )
    .await
    .expect("up to before");
    assert!(columns(&db, "reviews").await.contains(&"pr_number".into()));
    let (a, b, user, repo, integration) = (id(301), id(302), id(1), id(401), id(601));
    db.execute_unprepared(&format!(
        "INSERT INTO users (id, username, email) VALUES ('{user}', 'u1', 'u1@example.com');
         INSERT INTO tenants (id, display_id, name, owner_id) VALUES ('{t}', 't1', 't1', '{user}');
         INSERT INTO projects (id, name, tenant_id, key) VALUES
           ('{a}', 'a', '{t}', 'KA'), ('{b}', 'b', '{t}', 'KB');
         INSERT INTO forge_repositories (id, project_id, host, host_url, owner, name)
           VALUES ('{repo}', '{a}', {GITHUB}, 'org', 'app');
         INSERT INTO forge_integrations (id, project_id, host, host_url, repository_id,
                                         created_by, installation_id, access_token_enc, token_expires_at)
           VALUES ('{integration}', '{a}', {GITHUB}, '{repo}', '{user}', 7, 'enc', now());

         INSERT INTO forge_pull_requests (id, project_id, repository_id, number, title, author_handle,
                                          state, head_sha, html_url, updated_at) VALUES
           -- webhook 済み
           ('{p1}', '{a}', '{repo}', 1, 'hook title', 'hookauthor', 'open', 'aaa', 'https://h/1',
            '2026-01-01 00:00+00'),
           -- 起票で作った行
           ('{p2}', '{a}', '{repo}', 2, '', '', 'unknown', NULL, '', '2026-01-01 00:00+00'),
           -- webhook 済みで、ラウンドの控えより新しい
           ('{p3}', '{a}', '{repo}', 3, '', '', 'open', 'new', 'https://h/3', '2026-01-03 00:00+00');",
        t = id(101),
        p1 = id(901),
        p2 = id(902),
        p3 = id(903),
    ))
    .await
    .expect("seed");

    let app = format!("'{integration}', {GITHUB}, 'org', 'app'");
    let null = "NULL";
    let rounds: [Round; 14] = [
        (
            1001,
            &a,
            app.clone(),
            1,
            1,
            "'old t'",
            "'alice'",
            "'bbb'",
            "'2026-01-02 00:00+00'",
        ),
        (1002, &a, app.clone(), 1, 2, null, null, null, null),
        (
            1003,
            &a,
            app.clone(),
            2,
            1,
            "'t2a'",
            "'bob'",
            "'c1'",
            "'2026-01-02 05:00+00'",
        ),
        (
            1004,
            &a,
            app.clone(),
            2,
            2,
            "'t2b'",
            "'bob'",
            "'c2'",
            "'2026-01-02 06:00+00'",
        ),
        (
            1005,
            &a,
            app.clone(),
            3,
            1,
            null,
            null,
            "'stale'",
            "'2026-01-02 00:00+00'",
        ),
        // 古い連携先。番号は org/app の PR と同じ
        (
            1006,
            &a,
            format!("NULL, {GITHUB}, 'org', 'old'"),
            1,
            1,
            null,
            null,
            null,
            null,
        ),
        // 別ホストの同名リポジトリ
        (
            1007,
            &a,
            format!("NULL, {FORGEJO}, 'org', 'app'"),
            1,
            1,
            "'fj'",
            "'carol'",
            null,
            null,
        ),
        // 連携前
        (
            1008,
            &a,
            format!("NULL, {UNLINKED}, '', ''"),
            1,
            1,
            null,
            null,
            null,
            null,
        ),
        (
            1009,
            &b,
            format!("NULL, {UNLINKED}, '', ''"),
            1,
            1,
            null,
            null,
            null,
            null,
        ),
        // 題と作者は round が最も新しい非 NULL（辞書順の最大ではない）
        (1010, &a, app.clone(), 4, 1, "'a'", "'zed'", null, null),
        (1011, &a, app.clone(), 4, 2, null, "'amy'", null, null),
        (1012, &a, app.clone(), 4, 3, "'b'", null, null, null),
        // head だけがあって確認時刻が無い控えは写さない
        (1013, &a, app.clone(), 5, 1, null, null, "'orphan'", null),
        (1014, &a, app, 5, 2, null, null, null, null),
    ];
    for (n, project, repo, number, round, title, author, head, checked) in rounds {
        db.execute_unprepared(&format!(
            "INSERT INTO reviews (id, project_id, integration_id, host, host_url, repo_owner, repo_name,
                                  pr_number, round, head_sha, reviewer_id,
                                  pr_title, pr_author, pr_head_sha, pr_head_checked_at)
             VALUES ('{}', '{project}', {repo}, {number}, {round}, 'h', '{user}',
                     {title}, {author}, {head}, {checked})",
            id(n),
        ))
        .await
        .expect("insert round");
    }
    let before = snapshot_before(&db).await;
    assert_eq!(before.len(), 14);
    (db, before)
}

#[tokio::test]
async fn fresh_database_gets_the_foreign_key_and_loses_the_copied_columns() {
    let db = scratch_db("reviews_fk_fresh").await;
    Migrator::up(&db, None).await.expect("up");

    let columns = columns(&db, "reviews").await;
    for kept in ["pull_request_id", "author_notified_at"] {
        assert!(columns.contains(&kept.into()), "{kept} が無い: {columns:?}");
    }
    for dropped in DROPPED {
        assert!(!columns.contains(&dropped.into()), "{dropped} が残っている");
    }
    assert_eq!(
        rows(&db, UNIQUE_DEF).await,
        ["UNIQUE (pull_request_id, round)"]
    );
    assert_eq!(
        rows(
            &db,
            "SELECT concat_ws('|', is_nullable, (SELECT confdeltype::text FROM pg_constraint
                                                   WHERE conname = 'reviews_pull_request_id_fkey'))
               FROM information_schema.columns
              WHERE table_name = 'reviews' AND column_name = 'pull_request_id'",
        )
        .await,
        // a = NO ACTION
        ["NO|a"]
    );
    assert_eq!(
        rows(&db, INDEXES).await,
        [
            "idx_reviews_project CREATE INDEX idx_reviews_project ON public.reviews USING btree (project_id)"
        ]
    );
}

#[tokio::test]
async fn existing_rounds_are_linked_to_pull_request_rows() {
    let (db, before) = existing_db("reviews_fk_existing").await;

    Migrator::up(&db, None).await.expect("up");

    // ラウンドは消えず、PR 行を辿った値が元の列と一致する（PR 行の project_id もラウンドと同じ）
    assert_eq!(snapshot_after(&db).await, without_integration(&before));
    assert_eq!(
        rows(&db, PULL_REQUESTS).await,
        [
            // 連携前のラウンドは、プロジェクトごとの空のリポジトリの行の PR 行を指す
            "a||/|1|||-|unknown||",
            // 別ホスト・古い連携先の同じ番号の PR は別の行。題と作者は控えから入る
            "a|forgejo|org/app|1|fj|carol|-|unknown||",
            // webhook の題・作者は上書きしない。head は PR 行より後に確かめた控えを写し、時刻も写す
            "a|github|org/app|1|hook title|hookauthor|bbb|open|https://h/1|01-02 00",
            // 起票で作った行は、最も新しく確かめた head と、round が最も新しい題・作者
            "a|github|org/app|2|t2b|bob|c2|unknown||01-02 06",
            // PR 行の方が新しければ、古い控えで上書きしない
            "a|github|org/app|3|||new|open|https://h/3|01-03 00",
            "a|github|org/app|4|b|amy|-|unknown||",
            // 題・作者が全ラウンドで NULL なら空文字。確認時刻の無い head は写さない
            "a|github|org/app|5|||-|unknown||",
            "a|github|org/old|1|||-|unknown||",
            "b||/|1|||-|unknown||",
        ]
    );
    assert_eq!(count(&db, "forge_repositories").await, "5");
    assert_eq!(
        short_ids(&db, "author_notified_at IS NOT NULL").await,
        NOTIFIED
    );
}

#[tokio::test]
async fn round_numbers_are_unique_per_pull_request_and_rows_with_rounds_stay() {
    let (db, _) = existing_db("reviews_fk_constraints").await;
    Migrator::up(&db, None).await.expect("up");
    let user = id(1);
    let insert = |n: u32, pull_request: String, round: i32| {
        let sql = format!(
            "INSERT INTO reviews (id, project_id, round, head_sha, reviewer_id, pull_request_id)
             VALUES ('{}', '{}', {round}, 'h', '{user}', '{pull_request}')",
            id(n),
            id(301),
        );
        let db = &db;
        async move { db.execute_unprepared(&sql).await }
    };

    // 同じ PR 行の同じ round は入らない。別の PR 行の同じ round は入る（#3 には R1 しか無い）
    let err = insert(2001, id(901), 2).await.expect_err("duplicate round");
    assert!(err.to_string().contains("uq_reviews_round"), "{err}");
    insert(2002, id(903), 2)
        .await
        .expect("same round elsewhere");
    let err = insert(2003, id(999), 1).await.expect_err("no such pr row");
    assert!(
        err.to_string().contains("reviews_pull_request_id_fkey"),
        "{err}"
    );

    // ラウンドの在る PR 行は消せない。ラウンドの無い PR 行は消せる
    let delete = format!("DELETE FROM forge_pull_requests WHERE id = '{}'", id(901));
    let err = db.execute_unprepared(&delete).await.expect_err("in use");
    assert!(
        err.to_string().contains("reviews_pull_request_id_fkey"),
        "{err}"
    );
    db.execute_unprepared(&format!(
        "INSERT INTO forge_pull_requests (id, project_id, repository_id, number)
           VALUES ('{free}', '{}', '{}', 99);
         DELETE FROM forge_pull_requests WHERE id = '{free}'",
        id(301),
        id(401),
        free = id(998),
    ))
    .await
    .expect("delete a pr row without rounds");
}

#[tokio::test]
async fn deleting_a_project_removes_its_rounds_and_pull_request_rows() {
    let (db, _) = existing_db("reviews_fk_project_delete").await;
    Migrator::up(&db, None).await.expect("up");

    db.execute_unprepared(&format!("DELETE FROM projects WHERE id = '{}'", id(301)))
        .await
        .expect("delete project a");

    assert_eq!(short_ids(&db, "true").await, ["1009"]);
    assert_eq!(count(&db, "forge_pull_requests").await, "1");
    assert_eq!(count(&db, "forge_repositories").await, "1");
    assert_eq!(snapshot_after(&db).await.len(), 1);
}

#[tokio::test]
async fn down_restores_the_columns_and_up_migrates_again() {
    let (db, before) = existing_db("reviews_fk_round_trip").await;
    let old_unique = rows(&db, UNIQUE_DEF).await;
    let old_indexes = rows(&db, INDEXES).await;
    Migrator::up(&db, None).await.expect("up");
    let pull_requests = count(&db, "forge_pull_requests").await;

    // 後ろの増分（オーナーの所属行・ステータスの区分・種別の CHECK・is_personal の削除）と合わせて 5 本戻す
    Migrator::down(&db, Some(after("m20261210150000_reviews_pull_request_fk")))
        .await
        .expect("down");

    let columns = columns(&db, "reviews").await;
    assert!(!columns.contains(&"pull_request_id".into()));
    assert!(!columns.contains(&"author_notified_at".into()));
    // integration_id は、今の連携行がそのリポジトリを指しているラウンドにだけ戻る
    assert_eq!(snapshot_before(&db).await, before);
    assert_eq!(rows(&db, UNIQUE_DEF).await, old_unique);
    assert_eq!(
        old_unique,
        ["UNIQUE (project_id, repo_owner, repo_name, pr_number, round, host, host_url)"]
    );
    assert_eq!(rows(&db, INDEXES).await, old_indexes);
    assert_eq!(old_indexes.len(), 1);
    assert!(old_indexes[0].starts_with("idx_reviews_project_repo_pr "));
    assert_eq!(short_ids(&db, "pr_author IS NOT NULL").await, NOTIFIED);
    // head の控えは PR 行の今の値と、その更新の時刻で戻る
    assert_eq!(
        rows(
            &db,
            "SELECT concat_ws('|', right(id::text, 4), pr_head_sha,
                              to_char(pr_head_checked_at AT TIME ZONE 'UTC', 'MM-DD HH24'))
               FROM reviews WHERE pr_head_sha IS NOT NULL ORDER BY 1",
        )
        .await,
        [
            "1001|bbb|01-02 00",
            "1002|bbb|01-02 00",
            "1003|c2|01-02 06",
            "1004|c2|01-02 06",
            "1005|new|01-03 00",
        ]
    );

    Migrator::up(&db, None).await.expect("up again");
    assert_eq!(snapshot_after(&db).await, without_integration(&before));
    assert_eq!(count(&db, "forge_pull_requests").await, pull_requests);
    assert_eq!(
        short_ids(&db, "author_notified_at IS NOT NULL").await,
        NOTIFIED
    );
}
