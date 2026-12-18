use crate::common::TestApp;
use axum::http::StatusCode;
use entity::{notifications, task_activities, task_comments};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseTransaction, EntityTrait,
    PaginatorTrait, QueryFilter, Statement, TransactionTrait,
};
use serde_json::Value;
use std::time::Duration;

/// テナントに所属させたうえでログインし直す。
///
/// 所属させないユーザーの 403 は `ensure_tenant_access`（テナント境界）で
/// 止まり、update の投稿者判定・delete の投稿者/オーナー判定まで届かない。
/// 認可の細かい経路を検める試験は必ずこちらを通すこと。
async fn login_as_tenant_member(
    app: &mut TestApp,
    project_id: uuid::Uuid,
) -> crate::common::TestUser {
    let member = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, project_id, member.id).await;
    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    member
}

async fn setup_task(
    app: &mut TestApp,
) -> (
    crate::common::TestTenantProject,
    String,
    crate::common::TestUser,
) {
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;

    let status_path = format!(
        "/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let status_resp = app
        .post_json_with_session(
            &status_path,
            serde_json::json!({
                "name": "Backlog",
                "color": "#336699",
                "position": 0,
                "is_default": true
            }),
        )
        .await;
    assert_eq!(status_resp.status(), StatusCode::CREATED);
    let status: Value = status_resp.json().await.expect("status json");
    let status_id = status["id"].as_str().expect("status id");

    let tasks_path = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );
    let task_resp = app
        .post_json_with_session(
            &tasks_path,
            serde_json::json!({
                "title": "Collaboration test task",
                "status_id": status_id
            }),
        )
        .await;
    assert_eq!(task_resp.status(), StatusCode::CREATED);
    let task: Value = task_resp.json().await.expect("task json");
    let task_id = task["id"].as_str().expect("task id").to_string();

    (tp, task_id, user)
}

#[tokio::test]
async fn task_comments_integration_suite() {
    let mut app = TestApp::new().await;
    let (tp, task_id, owner) = setup_task(&mut app).await;

    let comments_base = format!(
        "/v1/tenants/{}/projects/{}/tasks/{}/comments",
        tp.tenant_id, tp.project_id, task_id
    );
    let activities_path = format!(
        "/v1/tenants/{}/projects/{}/tasks/{}/activities",
        tp.tenant_id, tp.project_id, task_id
    );

    let create_parent = app
        .post_json_with_session(
            &comments_base,
            serde_json::json!({ "body": "設計は完了しました。", "parent_comment_id": null }),
        )
        .await;
    assert_eq!(create_parent.status(), StatusCode::CREATED);
    let parent: Value = create_parent.json().await.expect("parent json");
    let parent_id = parent["id"].as_str().expect("parent id");
    // frontend は updated_at != created_at を「編集済み」と解釈する。
    // now() を 2 回呼ぶ実装に戻るとマイクロ秒差で新規コメントに
    // 「(編集済み)」が付くため、作成直後の完全一致を固定する
    assert_eq!(parent["created_at"], parent["updated_at"]);

    let create_reply = app
        .post_json_with_session(
            &comments_base,
            serde_json::json!({
                "body": "レビュー依頼します。",
                "parent_comment_id": parent_id
            }),
        )
        .await;
    assert_eq!(create_reply.status(), StatusCode::CREATED);
    let reply: Value = create_reply.json().await.expect("reply json");
    let reply_id = reply["id"].as_str().expect("reply id").to_string();

    let list = app.get_with_session(&comments_base).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list_body: Value = list.json().await.expect("list json");
    assert_eq!(list_body["comments"].as_array().expect("comments").len(), 1);
    assert_eq!(
        list_body["comments"][0]["replies"]
            .as_array()
            .expect("replies")
            .len(),
        1
    );

    let activities = app.get_with_session(&activities_path).await;
    assert_eq!(activities.status(), StatusCode::OK);
    let act_body: Value = activities.json().await.expect("activities json");
    let events: Vec<&str> = act_body["activities"]
        .as_array()
        .expect("activities")
        .iter()
        .filter_map(|a| a["event_type"].as_str())
        .collect();
    assert!(events.contains(&"task_created"));
    assert!(events.contains(&"comment_added"));

    let update_path = format!("{comments_base}/{reply_id}");
    let update = app
        .put_json_with_session(
            &update_path,
            serde_json::json!({ "body": "更新した返信です。" }),
        )
        .await;
    assert_eq!(update.status(), StatusCode::OK);

    let delete_parent = app
        .delete_with_session(&format!("{comments_base}/{parent_id}"))
        .await;
    assert_eq!(delete_parent.status(), StatusCode::NO_CONTENT);

    let list_after_delete = app.get_with_session(&comments_base).await;
    let after_body: Value = list_after_delete.json().await.expect("after delete json");
    assert_eq!(after_body["comments"][0]["is_deleted"], true);
    assert!(after_body["comments"][0]["body"].is_null());
    assert_eq!(
        after_body["comments"][0]["replies"]
            .as_array()
            .expect("replies remain")
            .len(),
        1
    );

    // --- 認可: テナント境界（ensure_tenant_access で止まる経路） ---
    let outsider = app.insert_user(false, false).await;
    app.reset_session_client();
    app.login_session_no_content(&outsider.email, &outsider.password)
        .await;
    let outsider_update = app
        .put_json_with_session(&update_path, serde_json::json!({ "body": "部外者の編集" }))
        .await;
    assert_eq!(
        outsider_update.status(),
        StatusCode::FORBIDDEN,
        "テナント非メンバーはテナント境界で 403"
    );

    // --- 認可: 投稿者判定（テナントには入れる = 境界を通過した先の 403） ---
    login_as_tenant_member(&mut app, tp.project_id).await;

    // 正の対照: メンバーはコメントを作れる。ここが通るので、続く 403 は
    // テナント境界ではなく投稿者判定・オーナー判定によるものだと言える
    let member_comment = app
        .post_json_with_session(
            &comments_base,
            serde_json::json!({ "body": "メンバーのコメント", "parent_comment_id": null }),
        )
        .await;
    assert_eq!(member_comment.status(), StatusCode::CREATED);
    let member_comment: Value = member_comment.json().await.expect("member comment json");
    let member_comment_id = member_comment["id"].as_str().expect("member comment id");

    let forbidden_update = app
        .put_json_with_session(&update_path, serde_json::json!({ "body": "他人の編集" }))
        .await;
    assert_eq!(
        forbidden_update.status(),
        StatusCode::FORBIDDEN,
        "テナントメンバーでも投稿者本人以外は編集できない"
    );

    // --- 認可: 削除の拒否系（投稿者でもオーナーでもないメンバー） ---
    let forbidden_delete = app.delete_with_session(&update_path).await;
    assert_eq!(
        forbidden_delete.status(),
        StatusCode::FORBIDDEN,
        "投稿者でもテナントオーナーでもないメンバーは削除できない"
    );
    // --- 認可: 削除の成功系（テナントオーナーは他人のコメントを消せる） ---
    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let owner_delete = app
        .delete_with_session(&format!("{comments_base}/{member_comment_id}"))
        .await;
    assert_eq!(
        owner_delete.status(),
        StatusCode::NO_CONTENT,
        "テナントオーナーは投稿者でなくても削除できる"
    );
}

// --- 編集・削除の重なり（コメント行で直列になること） ---

struct LockFx {
    app: TestApp,
    project_id: uuid::Uuid,
    task_id: uuid::Uuid,
    comments: String,
}

async fn setup_lock_fx() -> LockFx {
    let mut app = TestApp::new().await;
    let (tp, task_id, _owner) = setup_task(&mut app).await;
    let comments = format!(
        "/v1/tenants/{}/projects/{}/tasks/{}/comments",
        tp.tenant_id, tp.project_id, task_id
    );
    LockFx {
        app,
        project_id: tp.project_id,
        task_id: task_id.parse().expect("uuid"),
        comments,
    }
}

impl LockFx {
    async fn post(&self, body: serde_json::Value) -> String {
        let res = self.app.post_json_with_session(&self.comments, body).await;
        assert_eq!(res.status(), StatusCode::CREATED);
        let json: Value = res.json().await.expect("json");
        json["id"].as_str().expect("comment id").to_string()
    }

    async fn activities(&self, event_type: &str) -> u64 {
        task_activities::Entity::find()
            .filter(task_activities::Column::TaskId.eq(self.task_id))
            .filter(task_activities::Column::EventType.eq(event_type))
            .count(&self.app.state.db)
            .await
            .expect("count activities")
    }

    async fn mentioned(&self, user_id: uuid::Uuid) -> u64 {
        notifications::Entity::find()
            .filter(notifications::Column::UserId.eq(user_id))
            .filter(notifications::Column::NotificationType.eq("mentioned"))
            .count(&self.app.state.db)
            .await
            .expect("count notifications")
    }

    /// コメント行を `lock` の強さで持つトランザクションと、その接続の pid。
    async fn hold_comment(&self, comment_id: &str, lock: &str) -> (DatabaseTransaction, i32) {
        let blocker = self.app.state.db.begin().await.unwrap();
        let id: uuid::Uuid = comment_id.parse().unwrap();
        blocker
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                format!("SELECT id FROM task_comments WHERE id = $1 {lock}"),
                [id.into()],
            ))
            .await
            .unwrap();
        let pid: i32 = blocker
            .query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT pg_backend_pid() AS pid",
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "pid")
            .unwrap();
        (blocker, pid)
    }

    /// `pid` の接続を（間接にも）待っている要求が `n` 本になるまで待つ。
    async fn wait_blocked(&self, pid: i32, n: i64) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let row = self
                    .app
                    .state
                    .db
                    .query_one_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "WITH RECURSIVE blocked(pid) AS ( \
                             SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) \
                             UNION \
                             SELECT a.pid FROM pg_stat_activity a \
                             JOIN blocked b ON b.pid = ANY(pg_blocking_pids(a.pid)) \
                         ) SELECT count(*)::bigint AS n FROM blocked",
                        [pid.into()],
                    ))
                    .await
                    .unwrap()
                    .unwrap();
                if row.try_get::<i64>("", "n").unwrap() >= n {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("requests blocked on comment row");
    }

    fn spawn(
        &self,
        method: reqwest::Method,
        comment_id: &str,
        body: Option<Value>,
    ) -> tokio::task::JoinHandle<reqwest::Response> {
        let client = self.app.session_client();
        let url = format!("{}{}/{comment_id}", self.app.base_url(), self.comments);
        tokio::spawn(async move {
            let req = client.request(method, url);
            let req = match body {
                Some(body) => req.json(&body),
                None => req,
            };
            req.send().await.unwrap()
        })
    }
}

async fn join2(
    a: tokio::task::JoinHandle<reqwest::Response>,
    b: tokio::task::JoinHandle<reqwest::Response>,
) -> (StatusCode, StatusCode) {
    tokio::time::timeout(Duration::from_secs(10), async {
        (a.await.unwrap().status(), b.await.unwrap().status())
    })
    .await
    .unwrap()
}

/// 同時に 2 本の削除が来たら、片方だけが通り `comment_deleted` は 1 行。
#[tokio::test]
async fn concurrent_deletes_record_once() {
    let fx = setup_lock_fx().await;
    let id = fx.post(serde_json::json!({ "body": "消すコメント" })).await;
    let (blocker, pid) = fx.hold_comment(&id, "FOR UPDATE").await;
    let first = fx.spawn(reqwest::Method::DELETE, &id, None);
    let second = fx.spawn(reqwest::Method::DELETE, &id, None);
    fx.wait_blocked(pid, 2).await;
    blocker.commit().await.unwrap();
    let (a, b) = join2(first, second).await;
    let mut statuses = [a, b];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::NO_CONTENT, StatusCode::NOT_FOUND]);
    assert_eq!(fx.activities("comment_deleted").await, 1);
}

/// 待っている間に削除されたコメントの編集は 404 で、本文・履歴・通知を書かない。
#[tokio::test]
async fn edit_after_concurrent_delete_is_not_found() {
    let fx = setup_lock_fx().await;
    let alice = fx.app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&fx.app.state.db, fx.project_id, alice.id)
        .await;
    let id = fx.post(serde_json::json!({ "body": "元の本文" })).await;
    let (blocker, pid) = fx.hold_comment(&id, "FOR UPDATE").await;
    let pending = fx.spawn(
        reqwest::Method::PUT,
        &id,
        Some(serde_json::json!({ "body": format!("<@{}> 編集", alice.id) })),
    );
    fx.wait_blocked(pid, 1).await;
    blocker
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "UPDATE task_comments SET deleted_at = now() WHERE id = $1",
            [id.parse::<uuid::Uuid>().unwrap().into()],
        ))
        .await
        .unwrap();
    blocker.commit().await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let stored = task_comments::Entity::find_by_id(id.parse::<uuid::Uuid>().unwrap())
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.body, "元の本文");
    assert_eq!(fx.activities("comment_edited").await, 0);
    assert_eq!(fx.mentioned(alice.id).await, 0);
}

/// 同じ人を新しく名指しする編集が重なっても、両方通り `mentioned` は 1 件。
#[tokio::test]
async fn concurrent_edits_mention_once() {
    let fx = setup_lock_fx().await;
    let alice = fx.app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&fx.app.state.db, fx.project_id, alice.id)
        .await;
    let id = fx.post(serde_json::json!({ "body": "元の本文" })).await;
    let (blocker, pid) = fx.hold_comment(&id, "FOR UPDATE").await;
    let first = fx.spawn(
        reqwest::Method::PUT,
        &id,
        Some(serde_json::json!({ "body": format!("<@{}> 1 本目", alice.id) })),
    );
    let second = fx.spawn(
        reqwest::Method::PUT,
        &id,
        Some(serde_json::json!({ "body": format!("<@{}> 2 本目", alice.id) })),
    );
    fx.wait_blocked(pid, 2).await;
    blocker.commit().await.unwrap();
    assert_eq!(join2(first, second).await, (StatusCode::OK, StatusCode::OK));
    assert_eq!(fx.activities("comment_edited").await, 2);
    assert_eq!(fx.mentioned(alice.id).await, 1);
}

/// 編集がコメント行を待っている間も、そのコメントへの返信は待たずに通る。
#[tokio::test]
async fn reply_is_not_blocked_by_pending_edit() {
    let fx = setup_lock_fx().await;
    let id = fx.post(serde_json::json!({ "body": "親" })).await;
    // 編集・リアクションと同じ強さで持つ
    let (blocker, pid) = fx.hold_comment(&id, "FOR NO KEY UPDATE").await;
    let pending = fx.spawn(
        reqwest::Method::PUT,
        &id,
        Some(serde_json::json!({ "body": "編集" })),
    );
    fx.wait_blocked(pid, 1).await;
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        fx.app.post_json_with_session(
            &fx.comments,
            serde_json::json!({ "body": "返信", "parent_comment_id": id }),
        ),
    )
    .await
    .expect("reply must not wait for the comment row");
    assert_eq!(reply.status(), StatusCode::CREATED);
    blocker.commit().await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
}
