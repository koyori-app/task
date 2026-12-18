//! MCP の依存関係のツール（TASK-616）。規則は docs/dev/features/mcp.md。
//!
//! - 追加: `blocks` と `blocked_by` の両方向、相手の `KEY-N`（大文字小文字を問わない）、
//!   別プロジェクトの相手・自己依存・循環・重複の拒否
//! - 一覧: 空、親子と依存の 4 群、削除へ渡す `relation_id`
//! - 削除: 一覧の `relation_id` で外れる、ほかのタスクの関係と UUID でない値は断る
//! - scope と束縛: `read:task` だけでは変えられず、`write:task` だけで UUID 指定の追加と削除が通る。
//!   束縛の外のプロジェクトは 403
//!
//! scope を絞った PAT の試験では、`project` と `task` を UUID で渡す（`task` の `KEY-N` の解決は
//! `read:project` が要り、拒否の原因が混ざる。`target` の `KEY-N` には要らない）。

use crate::common::{TestApp, execute_sql, insert_extra_project};
use crate::mcp_integration::{Fixture, api_pat, call, create_task, fixture, project_key};
use entity::scopes::Scope;
use serde_json::{Value, json};

async fn pat(app: &TestApp, fx: &Fixture, scopes: Vec<Scope>) -> String {
    app.insert_pat(fx.user.id, fx.tp.tenant_id, scopes, None)
        .await
}

async fn list(app: &TestApp, token: &str, task: &str) -> Value {
    call(app, token, "list_task_relations", json!({ "task": task }))
        .await
        .json()
}

/// 依存の群の（タスクの id, relation_id）
fn entries(list: &Value, group: &str) -> Vec<(String, String)> {
    list[group]
        .as_array()
        .expect("group")
        .iter()
        .map(|entry| {
            let field = |name: &str| entry[name].as_str().expect(name).to_string();
            (field("id"), field("relation_id"))
        })
        .collect()
}

#[tokio::test]
async fn relations_are_added_in_both_directions_listed_and_removed() {
    let mut app = TestApp::new().await;
    let fx = fixture(&mut app).await;
    let token = api_pat(&app, &fx).await;
    let (task, task_id) = create_task(&app, &token, &fx, "本体").await;
    let (next, next_id) = create_task(&app, &token, &fx, "後").await;
    let (before, before_id) = create_task(&app, &token, &fx, "先").await;

    let empty = list(&app, &token, &task).await;
    assert_eq!(
        empty,
        json!({ "parent": null, "subtasks": [], "blocks": [], "blocked_by": [] })
    );

    // 相手の KEY-N は小文字でも引ける
    let blocks = call(
        &app,
        &token,
        "add_task_relation",
        json!({ "task": task, "target": next.to_lowercase(), "type": "blocks" }),
    )
    .await
    .json();
    assert_eq!(blocks["blocker_task_id"], task_id.as_str());
    assert_eq!(blocks["blocked_task_id"], next_id.as_str());
    let blocked_by = call(
        &app,
        &token,
        "add_task_relation",
        json!({
            "task": task_id,
            "project": fx.tp.project_id.to_string(),
            "target": before,
            "type": "blocked_by",
        }),
    )
    .await
    .json();
    assert_eq!(blocked_by["blocker_task_id"], before_id.as_str());
    assert_eq!(blocked_by["blocked_task_id"], task_id.as_str());

    let child = call(
        &app,
        &token,
        "create_task",
        json!({ "project": fx.project_key, "title": "子", "parent_task_id": task_id }),
    )
    .await
    .json();
    let child_ref = format!("{}-{}", fx.project_key, child["seq_id"]);
    assert_eq!(
        list(&app, &token, &child_ref).await["parent"]["id"],
        task_id.as_str()
    );
    let listed = list(&app, &token, &task).await;
    assert_eq!(listed["subtasks"][0]["id"], child["id"]);
    let blocks_id = blocks["id"].as_str().expect("id").to_string();
    let blocked_by_id = blocked_by["id"].as_str().expect("id").to_string();
    assert_eq!(entries(&listed, "blocks"), [(next_id, blocks_id.clone())]);
    assert_eq!(
        entries(&listed, "blocked_by"),
        [(before_id, blocked_by_id.clone())]
    );

    // 一覧の relation_id で外し、もう一方と親子は残る
    let removed = call(
        &app,
        &token,
        "remove_task_relation",
        json!({ "task": task, "relation_id": blocks_id }),
    )
    .await;
    assert!(!removed.is_error, "{}", removed.text);
    let listed = list(&app, &token, &task).await;
    assert!(entries(&listed, "blocks").is_empty());
    assert_eq!(entries(&listed, "blocked_by").len(), 1);
    assert_eq!(listed["subtasks"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn invalid_relations_are_refused() {
    let mut app = TestApp::new().await;
    let fx = fixture(&mut app).await;
    let token = api_pat(&app, &fx).await;
    let (task, _) = create_task(&app, &token, &fx, "本体").await;
    let (next, _) = create_task(&app, &token, &fx, "後").await;
    let (other, _) = create_task(&app, &token, &fx, "無関係").await;
    let add =
        |task: &str, target: &str| json!({ "task": task, "target": target, "type": "blocks" });

    let relation = call(&app, &token, "add_task_relation", add(&task, &next))
        .await
        .json();

    // 重複・循環・自己依存
    for (from, to) in [(&task, &next), (&next, &task), (&task, &task)] {
        let outcome = call(&app, &token, "add_task_relation", add(from, to)).await;
        assert_eq!(outcome.error(), "409 conflict", "{from} -> {to}");
    }
    // 相手の形の誤りと、無いタスク
    let outcome = call(&app, &token, "add_task_relation", add(&task, "bad")).await;
    assert_eq!(outcome.error(), "Invalid task reference: bad");
    let missing = format!("{}-9999", fx.project_key);
    let outcome = call(&app, &token, "add_task_relation", add(&task, &missing)).await;
    assert_eq!(outcome.error(), "404 not-found");

    // 別プロジェクトの相手
    let elsewhere = insert_extra_project(&app, fx.tp.tenant_id).await;
    let foreign = format!("{}-1", project_key(&app, elsewhere).await);
    let outcome = call(&app, &token, "add_task_relation", add(&task, &foreign)).await;
    assert_eq!(outcome.error(), "404 not-found");

    // 関係に入っていないタスクからは外せない。UUID でない relation_id は呼ぶ前に断る
    let id = relation["id"].as_str().expect("id");
    let outcome = call(
        &app,
        &token,
        "remove_task_relation",
        json!({ "task": other, "relation_id": id }),
    )
    .await;
    assert_eq!(outcome.error(), "404 not-found");
    let outcome = call(
        &app,
        &token,
        "remove_task_relation",
        json!({ "task": task, "relation_id": "x" }),
    )
    .await;
    assert_eq!(outcome.error(), "relation_id must be a UUID");
    assert_eq!(entries(&list(&app, &token, &task).await, "blocks").len(), 1);
}

#[tokio::test]
async fn relation_tools_follow_the_scopes_and_the_project_binding() {
    let mut app = TestApp::new().await;
    let fx = fixture(&mut app).await;
    let api = api_pat(&app, &fx).await;
    let (_, task_id) = create_task(&app, &api, &fx, "本体").await;
    let (next, next_id) = create_task(&app, &api, &fx, "後").await;
    let project = fx.tp.project_id.to_string();
    let add = json!({ "task": task_id, "project": project, "target": next_id, "type": "blocks" });
    let listing = json!({ "task": task_id, "project": project });

    // read:task だけでは読めるが変えられない
    let reader = pat(&app, &fx, vec![Scope::ReadTask]).await;
    call(&app, &reader, "list_task_relations", listing.clone())
        .await
        .json();
    let outcome = call(&app, &reader, "add_task_relation", add.clone()).await;
    assert_eq!(outcome.error(), "403 forbidden");

    // write:task だけで、UUID 指定の追加と削除が通る
    let writer = pat(&app, &fx, vec![Scope::WriteTask]).await;
    let relation = call(&app, &writer, "add_task_relation", add.clone())
        .await
        .json();
    let remove = json!({ "task": task_id, "project": project, "relation_id": relation["id"] });
    let outcome = call(&app, &reader, "remove_task_relation", remove.clone()).await;
    assert_eq!(outcome.error(), "403 forbidden");
    let outcome = call(&app, &writer, "remove_task_relation", remove).await;
    assert!(!outcome.is_error, "{}", outcome.text);

    // プロジェクトの一覧を引けない PAT（`read:project` が無い、プロジェクトを絞った）でも、
    // 相手は KEY-N で指せる
    let by_key = json!({ "task": task_id, "project": project, "target": next, "type": "blocks" });
    let limited = app
        .insert_pat(
            fx.user.id,
            fx.tp.tenant_id,
            vec![Scope::Api],
            Some(vec![fx.tp.project_id]),
        )
        .await;
    for token in [&writer, &limited] {
        let relation = call(&app, token, "add_task_relation", by_key.clone())
            .await
            .json();
        let remove = json!({ "task": task_id, "project": project, "relation_id": relation["id"] });
        let outcome = call(&app, token, "remove_task_relation", remove).await;
        assert!(!outcome.is_error, "{}", outcome.text);
    }

    // タスクの scope が無ければ一覧も読めない
    let stranger = pat(&app, &fx, vec![Scope::ReadProject]).await;
    let outcome = call(&app, &stranger, "list_task_relations", listing.clone()).await;
    assert_eq!(outcome.error(), "403 forbidden");

    // 許したプロジェクトの外
    let allowed = insert_extra_project(&app, fx.tp.tenant_id).await;
    let narrowed = app
        .insert_pat(
            fx.user.id,
            fx.tp.tenant_id,
            vec![Scope::Api],
            Some(vec![allowed]),
        )
        .await;
    let outcome = call(&app, &narrowed, "list_task_relations", listing).await;
    assert_eq!(outcome.error(), "403 forbidden");
    let outcome = call(&app, &narrowed, "add_task_relation", add).await;
    assert_eq!(outcome.error(), "403 forbidden");
}

/// TASK-647: 循環の判定は再帰 CTE 1 本で行い、プロジェクトの全タスクを読まない。
/// 多段の循環は拒み、削除済みのタスク経由の辺は辿らず、既存の循環があっても止まる。
#[tokio::test]
async fn cycle_check_follows_live_edges_with_one_recursive_query() {
    let mut app = TestApp::new().await;
    let fx = fixture(&mut app).await;
    let token = api_pat(&app, &fx).await;
    let mut tasks = Vec::new();
    for title in ["a", "b", "c", "d", "p", "q", "r"] {
        tasks.push(create_task(&app, &token, &fx, title).await);
    }
    let key = |i: usize| tasks[i].0.clone();
    let id = |i: usize| tasks[i].1.clone();
    let add =
        |from: usize, to: usize| json!({ "task": key(from), "target": key(to), "type": "blocks" });
    let (a, b, c, d, p, q, r) = (0, 1, 2, 3, 4, 5, 6);

    for (from, to) in [(a, b), (b, c), (p, q), (q, r)] {
        let outcome = call(&app, &token, "add_task_relation", add(from, to)).await;
        assert!(outcome.json()["id"].is_string(), "{from} -> {to}");
    }
    // 多段の循環: c → a は a → b → c に戻る
    let outcome = call(&app, &token, "add_task_relation", add(c, a)).await;
    assert_eq!(outcome.error(), "409 conflict");

    // 既存の循環（c → b を直に挿す）があっても、届かない相手なら止まって通る
    execute_sql(
        &app.state.db,
        "INSERT INTO task_relations (id, blocker_task_id, blocked_task_id, created_at)
         VALUES (gen_random_uuid(), $1::uuid, $2::uuid, now())",
        vec![id(c).into(), id(b).into()],
    )
    .await;
    app.clear_sql_log();
    let outcome = call(&app, &token, "add_task_relation", add(d, a)).await;
    assert!(outcome.json()["id"].is_string(), "d → a は循環しない");
    let sql = app.sql_since_clear();
    assert_eq!(
        sql.iter()
            .filter(|s| s.contains("WITH RECURSIVE reachable"))
            .count(),
        1,
        "判定は 1 本: {sql:#?}"
    );
    assert!(
        !sql.iter().any(|s| s.contains(r#"FROM "task_relations""#)),
        "関係を丸ごと読まない: {sql:#?}"
    );

    // 削除済みの q を経由する p → q → r は辿らないので、r → p は通る
    execute_sql(
        &app.state.db,
        "UPDATE tasks SET deleted_at = now() WHERE id = $1::uuid",
        vec![id(q).into()],
    )
    .await;
    let outcome = call(&app, &token, "add_task_relation", add(r, p)).await;
    assert!(
        outcome.json()["id"].is_string(),
        "削除済み経由は循環に数えない"
    );
}
