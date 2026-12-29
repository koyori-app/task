//! 1 つの操作が残す副作用の全部（docs/dev/design/domain-events.md）。
//!
//! 操作ごとに、アクティビティ・通知・Webhook の配信行・Issue への書き戻しの要求とジョブを
//! 丸ごと比べる。副作用を `service::events` へ移すときは、ここの期待値を変えずに通すこと。

use crate::common::{TestApp, TestTenantProject, TestUser, json_body};
use crate::forge_commit_links_integration::link_github_login;
use crate::review_summary_integration::{
    PR_NUMBER, REPO_NAME, REPO_OWNER, REVIEWED_HEAD, job_state, link_integration, mount_mocks_by,
};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use entity::project_statuses::StatusCategory;
use entity::{
    github_issue_links, notification_settings, notifications, project_task_types, projects,
    task_activities, task_description_revisions, task_watchers, tasks, webhook_deliveries,
    webhooks,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, Statement,
};
use serde_json::{Value, json};
use service::forge::events::{ForgeCommit, ForgeRepo};
use service::forge::pull_requests::PullRequestSnapshot;
use std::cell::RefCell;
use std::collections::HashSet;
use uuid::Uuid;

const HEAD: &str = "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e";

/// 1 つの操作が残した行。どれも書かれた順（同時刻の通知は宛先の ID 順）
#[derive(Debug, Default, PartialEq)]
struct Effects {
    activities: Vec<Value>,
    notifications: Vec<Value>,
    deliveries: Vec<Value>,
    /// `pending_push` が立ち、版（`updated_at`）も進んだタスク
    pending_push: Vec<Uuid>,
    /// 書き戻しのジョブが積まれたタスク
    push_jobs: Vec<Uuid>,
}

struct Fx {
    app: TestApp,
    tp: TestTenantProject,
    owner: TestUser,
    todo: Uuid,
    doing: Uuid,
    done: Uuid,
    /// `take` が返し終えたアクティビティ。行を消すと `dedupe_key` の重複が見えなくなるので残す
    seen: RefCell<HashSet<Uuid>>,
}

fn username(user: &TestUser) -> String {
    format!("test_{}", &user.id.to_string()[..8])
}

fn mark(user: &TestUser) -> String {
    format!("<@{}>", user.id)
}

fn utc(s: &str) -> DateTime<Utc> {
    s.parse().expect("timestamp")
}

/// リンクの版の初期値。書き戻しの要求が版を進めたかを見る
fn link_epoch() -> DateTime<Utc> {
    utc("2026-01-01T00:00:00Z")
}

/// 操作者のいるアクティビティ（`dedupe_key` なし）
fn activity(task: Uuid, actor: &TestUser, event_type: &str, payload: Value) -> Value {
    activity_row(task, Some(actor.id), event_type, payload, None)
}

fn activity_row(
    task: Uuid,
    user_id: Option<Uuid>,
    event_type: &str,
    payload: Value,
    dedupe_key: Option<String>,
) -> Value {
    json!({
        "task_id": task,
        "user_id": user_id,
        "event_type": event_type,
        "payload": payload,
        "dedupe_key": dedupe_key,
    })
}

impl Fx {
    /// オーナーがログイン済みで、全イベントを購読する Webhook が 1 件あるプロジェクト
    async fn new() -> Self {
        let mut app = TestApp::new_with_github().await;
        let owner = app.insert_user_default().await;
        app.login_session_no_content(&owner.email, &owner.password)
            .await;
        let tp = app.insert_tenant_project(owner.id).await;
        let mut ids = Vec::new();
        for (name, position, category) in [
            ("Todo", 0, StatusCategory::Todo),
            ("Doing", 1, StatusCategory::InProgress),
            ("Review", 2, StatusCategory::Review),
            ("Done", 3, StatusCategory::Done),
        ] {
            let status = crate::common::insert_status(
                &app.state.db,
                Uuid::new_v4(),
                tp.project_id,
                name,
                "#888888",
                position,
                category,
                name == "Todo",
                name == "Done",
            )
            .await
            .expect("insert status");
            ids.push(status.id);
        }
        let fx = Self {
            app,
            tp,
            owner,
            todo: ids[0],
            doing: ids[1],
            done: ids[3],
            seen: RefCell::default(),
        };
        fx.post(
            "/webhooks",
            json!({
                "url": "https://203.0.113.10/api/webhooks/1/x",
                "secret": "0123456789abcdef-secret",
                "events": ["task.created", "comment.created",
                           "review.round_created", "review.finding_changed"],
                "format": "json",
            }),
            StatusCode::CREATED,
        )
        .await;
        fx
    }

    fn path(&self, suffix: &str) -> String {
        format!(
            "/v1/tenants/{}/projects/{}{suffix}",
            self.tp.tenant_id, self.tp.project_id
        )
    }

    async fn post(&self, suffix: &str, body: Value, expected: StatusCode) -> Value {
        let res = self
            .app
            .post_json_with_session(&self.path(suffix), body)
            .await;
        let status = res.status();
        let body = json_body(res).await;
        assert_eq!(status, expected, "POST {suffix}: {body}");
        body
    }

    async fn put(&self, suffix: &str, body: Value) {
        let res = self
            .app
            .put_json_with_session(&self.path(suffix), body)
            .await;
        assert_eq!(res.status(), StatusCode::OK, "PUT {suffix}");
    }

    async fn delete(&self, suffix: &str) {
        let res = self.app.delete_with_session(&self.path(suffix)).await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT, "DELETE {suffix}");
    }

    async fn login(&mut self, user: &TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    async fn member(&self) -> TestUser {
        let user = self.app.insert_user_default().await;
        crate::common::ensure_tenant_member_for_project(
            &self.app.state.db,
            self.tp.project_id,
            user.id,
        )
        .await;
        user
    }

    async fn settings(&self, user: &TestUser, in_app: &[&str], email: &[&str]) {
        let owned = |events: &[&str]| events.iter().map(|e| (*e).to_string()).collect();
        notification_settings::ActiveModel {
            user_id: Set(user.id),
            project_id: Set(self.tp.project_id),
            in_app_events: Set(owned(in_app)),
            email_events: Set(owned(email)),
            discord_mention: Set(true),
        }
        .insert(&self.app.state.db)
        .await
        .expect("insert notification settings");
    }

    /// タスクを作り、作成の副作用は捨てる
    async fn task(&self, body: Value) -> Uuid {
        let mut full = json!({ "title": "対象", "status_id": self.todo });
        full.as_object_mut()
            .expect("object")
            .extend(body.as_object().expect("object").clone());
        let created = self.post("/tasks", full, StatusCode::CREATED).await;
        self.take().await;
        uuid_of(&created["id"])
    }

    async fn label(&self, name: &str) -> Uuid {
        let created = self
            .post(
                "/labels",
                json!({ "name": name, "color": "#112233" }),
                StatusCode::CREATED,
            )
            .await;
        uuid_of(&created["id"])
    }

    async fn watch(&self, task: Uuid, user: &TestUser) {
        task_watchers::ActiveModel {
            task_id: Set(task),
            user_id: Set(user.id),
            created_at: Set(Utc::now().into()),
        }
        .insert(&self.app.state.db)
        .await
        .expect("insert watcher");
    }

    async fn watchers(&self, task: Uuid) -> Vec<Uuid> {
        task_watchers::Entity::find()
            .filter(task_watchers::Column::TaskId.eq(task))
            .order_by_asc(task_watchers::Column::UserId)
            .all(&self.app.state.db)
            .await
            .expect("query watchers")
            .into_iter()
            .map(|row| row.user_id)
            .collect()
    }

    /// タスクを Issue に結ぶ（書き戻しの要求を見るため）。連携は先に作っておく
    async fn link_issue(&self, task: Uuid, number: i32) {
        let integration =
            service::forge::integration::find_for_project(&self.app.state.db, self.tp.project_id)
                .await
                .expect("query integration")
                .expect("integration");
        github_issue_links::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(self.tp.project_id),
            integration_id: Set(integration.id()),
            task_id: Set(task),
            github_number: Set(number),
            synced_hash: Set("synced".into()),
            github_updated_at: Set(link_epoch().into()),
            pending_push: Set(false),
            updated_at: Set(link_epoch().into()),
            github_state: Set(entity::github_issue_links::IssueState::Open),
            last_synced_at: Set(None),
            push_failed_at: Set(None),
            push_failure_status: Set(None),
            synced_body_hash: Set(None),
        }
        .insert(&self.app.state.db)
        .await
        .expect("insert issue link");
    }

    fn assigned(&self, to: &TestUser, task: Uuid, by: &TestUser, role: &str, email: bool) -> Value {
        self.notification(
            to,
            "assigned",
            Some(task),
            json!({ "assigned_by": username(by), "role": role }),
            email,
        )
    }

    fn notification(
        &self,
        to: &TestUser,
        notification_type: &str,
        task: Option<Uuid>,
        payload: Value,
        email: bool,
    ) -> Value {
        json!({
            "user_id": to.id,
            "type": notification_type,
            "project_id": self.tp.project_id,
            "task_id": task,
            "payload": payload,
            "email_queued": email,
        })
    }

    /// 配信行 1 件。封筒（`timestamp` を除く）に `fields` を重ねる
    async fn delivery(&self, event: &str, actor: &TestUser, fields: Value) -> Value {
        let project = projects::Entity::find_by_id(self.tp.project_id)
            .one(&self.app.state.db)
            .await
            .expect("query project")
            .expect("project");
        let mut payload = json!({
            "event": event,
            "project_id": project.id,
            "project": { "id": project.id, "key": project.key, "name": project.name },
            "actor": { "id": actor.id, "username": username(actor) },
        });
        payload
            .as_object_mut()
            .expect("object")
            .extend(fields.as_object().expect("object").clone());
        json!({ "event": event, "actor_id": actor.id, "payload": payload })
    }

    /// 前に呼んでから残った副作用を全部返し、次に備えて片付ける
    async fn take(&self) -> Effects {
        let db = &self.app.state.db;
        let project_id = self.tp.project_id;
        let task_ids: Vec<Uuid> = tasks::Entity::find()
            .filter(tasks::Column::ProjectId.eq(project_id))
            .order_by_asc(tasks::Column::SeqId)
            .all(db)
            .await
            .expect("query tasks")
            .into_iter()
            .map(|task| task.id)
            .collect();

        let activities = task_activities::Entity::find()
            .filter(task_activities::Column::TaskId.is_in(task_ids.clone()))
            .order_by_asc(task_activities::Column::CreatedAt)
            .all(db)
            .await
            .expect("query activities")
            .into_iter()
            .filter(|row| self.seen.borrow_mut().insert(row.id))
            .map(|row| {
                activity_row(
                    row.task_id,
                    row.user_id,
                    &row.event_type,
                    row.payload,
                    row.dedupe_key,
                )
            })
            .collect();

        let notifications = notifications::Entity::find()
            .filter(notifications::Column::ProjectId.eq(project_id))
            .order_by_asc(notifications::Column::CreatedAt)
            .order_by_asc(notifications::Column::UserId)
            .all(db)
            .await
            .expect("query notifications")
            .into_iter()
            .map(|row| {
                json!({
                    "user_id": row.user_id,
                    "type": row.notification_type,
                    "project_id": row.project_id,
                    "task_id": row.task_id,
                    "payload": row.payload,
                    "email_queued": row.email_queued_at.is_some(),
                })
            })
            .collect();
        notifications::Entity::delete_many()
            .filter(notifications::Column::ProjectId.eq(project_id))
            .exec(db)
            .await
            .expect("delete notifications");

        let hooks: Vec<Uuid> = webhooks::Entity::find()
            .filter(webhooks::Column::ProjectId.eq(project_id))
            .all(db)
            .await
            .expect("query webhooks")
            .into_iter()
            .map(|hook| hook.id)
            .collect();
        let deliveries = webhook_deliveries::Entity::find()
            .filter(webhook_deliveries::Column::WebhookId.is_in(hooks.clone()))
            .order_by_asc(webhook_deliveries::Column::CreatedAt)
            .all(db)
            .await
            .expect("query deliveries")
            .into_iter()
            .map(|row| {
                let mut payload = row.payload;
                let timestamp = payload
                    .as_object_mut()
                    .expect("payload object")
                    .remove("timestamp");
                assert!(timestamp.is_some_and(|t| t.is_string()));
                json!({ "event": row.event, "actor_id": row.actor_id, "payload": payload })
            })
            .collect();
        webhook_deliveries::Entity::delete_many()
            .filter(webhook_deliveries::Column::WebhookId.is_in(hooks))
            .exec(db)
            .await
            .expect("delete deliveries");

        let mut pending_push = Vec::new();
        for link in github_issue_links::Entity::find()
            .filter(github_issue_links::Column::ProjectId.eq(project_id))
            .order_by_asc(github_issue_links::Column::GithubNumber)
            .all(db)
            .await
            .expect("query issue links")
        {
            if !link.pending_push {
                continue;
            }
            assert!(
                link.updated_at > link_epoch(),
                "要求を立てたら版も進める（送信中の再更新を失わないため）"
            );
            pending_push.push(link.task_id);
            let mut active: github_issue_links::ActiveModel = link.into();
            active.pending_push = Set(false);
            active.updated_at = Set(link_epoch().into());
            active.update(db).await.expect("reset issue link");
        }

        let mut push_jobs = Vec::new();
        for task_id in task_ids {
            let deleted = db
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "DELETE FROM apalis.jobs \
                     WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2",
                    [
                        job::github_issue_sync::QUEUE_NAME.into(),
                        format!("%{task_id}%").into(),
                    ],
                ))
                .await
                .expect("delete push jobs")
                .rows_affected();
            push_jobs.extend(std::iter::repeat_n(task_id, deleted as usize));
        }

        Effects {
            activities,
            notifications,
            deliveries,
            pending_push,
            push_jobs,
        }
    }
}

fn uuid_of(value: &Value) -> Uuid {
    value.as_str().expect("uuid string").parse().expect("uuid")
}

/// 同じ INSERT で作られる通知は同時刻なので、`take` と同じ宛先の ID 順に並べる
fn by_id<const N: usize>(mut users: [&TestUser; N]) -> [&TestUser; N] {
    users.sort_by_key(|user| user.id);
    users
}

/// 単体更新で全項目を一度に変える。種別・payload・順序と、誰に何が届くかを固定する
#[tokio::test]
async fn a_single_update_records_every_change_in_order() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let (alice, carol) = (fx.member().await, fx.member().await);
    let events = ["assigned", "mentioned", "status_changed"];
    fx.settings(&alice, &events, &["assigned", "status_changed"])
        .await;
    let (old_label, new_label) = (fx.label("旧").await, fx.label("新").await);
    let bug = project_task_types::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(fx.tp.project_id),
        name: Set("バグ".into()),
        color: Set("#111111".into()),
        position: Set(100),
        created_at: Set(Utc::now().into()),
    }
    .insert(&fx.app.state.db)
    .await
    .expect("insert task type")
    .id;
    let task = fx
        .task(json!({
            "label_ids": [old_label],
            "assignees": [{ "user_id": carol.id, "role": "assignee" }],
            "soft_deadline": "2026-10-01T00:00:00Z",
        }))
        .await;
    fx.link_issue(task, 1).await;

    let change = json!({
        "title": "変えた題",
        "description": format!("{} {} を見てください", mark(&alice), mark(&fx.owner)),
        "status_id": fx.doing,
        "require_all_assignees_done": true,
        "priority": "High",
        "task_type_id": bug,
        "soft_deadline": "2026-11-01T00:00:00Z",
        "hard_deadline": "2026-12-01T09:30:00Z",
        "planned_start_on": "2026-10-15",
        "is_archived": true,
        "label_ids": [new_label],
        "assignees": [
            { "user_id": alice.id, "role": "reviewer" },
            { "user_id": fx.owner.id, "role": "assignee" },
        ],
    });
    fx.put(&format!("/tasks/{task}"), change.clone()).await;

    let act = |event_type: &str, payload: Value| activity(task, &fx.owner, event_type, payload);
    let status_changed = json!({
        "from": "Todo", "to": "Doing", "changed_by": username(&fx.owner),
    });
    let mut notifications = vec![
        fx.assigned(&alice, task, &fx.owner, "reviewer", true),
        fx.notification(
            &alice,
            "mentioned",
            Some(task),
            json!({ "source": "task_description", "author": username(&fx.owner) }),
            false,
        ),
    ];
    // 外した担当者もウォッチャーのまま残る。操作者（自分で担当になった）には届かない
    notifications.extend(by_id([&alice, &carol]).map(|user| {
        fx.notification(
            user,
            "status_changed",
            Some(task),
            status_changed.clone(),
            user.id == alice.id,
        )
    }));
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![
                act(
                    "label_added",
                    json!({ "label_id": new_label, "name": "新" })
                ),
                act(
                    "label_removed",
                    json!({ "label_id": old_label, "name": "旧" })
                ),
                act(
                    "assignee_added",
                    json!({ "user_id": alice.id, "role": "reviewer" }),
                ),
                act(
                    "assignee_added",
                    json!({ "user_id": fx.owner.id, "role": "assignee" }),
                ),
                act("assignee_removed", json!({ "user_id": carol.id })),
                act("status_changed", json!({ "from": "Todo", "to": "Doing" })),
                act(
                    "completion_rule_changed",
                    json!({ "require_all_assignees_done": true }),
                ),
                act(
                    "priority_changed",
                    json!({ "from": "medium", "to": "high" })
                ),
                act("task_type_changed", json!({ "from": null, "to": "バグ" })),
                act(
                    "deadline_changed",
                    json!({
                        "field": "soft_deadline",
                        "from": "2026-10-01T00:00:00Z",
                        "to": "2026-11-01T00:00:00Z",
                    }),
                ),
                act(
                    "deadline_changed",
                    json!({
                        "field": "hard_deadline",
                        "from": null,
                        "to": "2026-12-01T09:30:00Z",
                    }),
                ),
                act(
                    "planned_start_changed",
                    json!({ "from": null, "to": "2026-10-15" }),
                ),
                act("archived", json!({})),
            ],
            notifications,
            deliveries: vec![],
            pending_push: vec![task],
            push_jobs: vec![task],
        }
    );
    let mut expected_watchers = vec![alice.id, carol.id, fx.owner.id];
    expected_watchers.sort();
    assert_eq!(fx.watchers(task).await, expected_watchers);

    // 同じ値の保存では何も積まない。書き戻しの要求だけは保存のたびに立つ
    fx.put(&format!("/tasks/{task}"), change).await;
    let only_push = || Effects {
        pending_push: vec![task],
        push_jobs: vec![task],
        ..Default::default()
    };
    assert_eq!(fx.take().await, only_push());
    // 題だけの変更も、履歴には残らず書き戻す
    fx.put(&format!("/tasks/{task}"), json!({ "title": "別の題" }))
        .await;
    assert_eq!(fx.take().await, only_push());

    // 外す側
    fx.put(
        &format!("/tasks/{task}"),
        json!({
            "require_all_assignees_done": false,
            "clear_task_type_id": true,
            "clear_soft_deadline": true,
            "clear_hard_deadline": true,
            "clear_planned_start_on": true,
            "is_archived": false,
        }),
    )
    .await;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![
                act(
                    "completion_rule_changed",
                    json!({ "require_all_assignees_done": false }),
                ),
                act("task_type_changed", json!({ "from": "バグ", "to": null })),
                act(
                    "deadline_changed",
                    json!({
                        "field": "soft_deadline",
                        "from": "2026-11-01T00:00:00Z",
                        "to": null,
                    }),
                ),
                act(
                    "deadline_changed",
                    json!({
                        "field": "hard_deadline",
                        "from": "2026-12-01T09:30:00Z",
                        "to": null,
                    }),
                ),
                act(
                    "planned_start_changed",
                    json!({ "from": "2026-10-15", "to": null }),
                ),
                act("unarchived", json!({})),
            ],
            ..only_push()
        }
    );
}

/// 一括更新は履歴だけを積み、通知もウォッチャーの登録もしない
#[tokio::test]
async fn a_bulk_update_records_without_notifying() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let (alice, bob) = (fx.member().await, fx.member().await);
    let (old_label, new_label) = (fx.label("旧").await, fx.label("新").await);
    let task = fx.task(json!({ "label_ids": [old_label] })).await;
    fx.watch(task, &bob).await;
    fx.link_issue(task, 1).await;

    let update = json!({
        "task_ids": [task],
        "update": {
            "status_id": fx.doing,
            "assignee_id": alice.id,
            "add_label_ids": [new_label],
            "remove_label_ids": [old_label],
        },
    });
    let updated = fx.post("/tasks/bulk", update.clone(), StatusCode::OK).await;
    assert_eq!(updated["updated"], 1);

    let act = |event_type: &str, payload: Value| activity(task, &fx.owner, event_type, payload);
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![
                act("status_changed", json!({ "from": "Todo", "to": "Doing" })),
                // 単体と違い `role` を持たない
                act("assignee_added", json!({ "user_id": alice.id })),
                act(
                    "label_added",
                    json!({ "label_id": new_label, "name": "新" })
                ),
                act(
                    "label_removed",
                    json!({ "label_id": old_label, "name": "旧" })
                ),
            ],
            pending_push: vec![task],
            push_jobs: vec![task],
            ..Default::default()
        }
    );
    assert_eq!(fx.watchers(task).await, [bob.id]);

    // 値の変わらない一括更新は履歴を積まない
    fx.post("/tasks/bulk", update, StatusCode::OK).await;
    assert_eq!(
        fx.take().await,
        Effects {
            pending_push: vec![task],
            push_jobs: vec![task],
            ..Default::default()
        }
    );
}

impl Fx {
    /// Issue に結んだタスクを作る。番号は 1 から順に振る
    async fn linked_tasks(&self, count: i32) -> Vec<Uuid> {
        let mut linked = Vec::new();
        for number in 1..=count {
            let task = self.task(json!({})).await;
            self.link_issue(task, number).await;
            linked.push(task);
        }
        linked
    }

    /// プロジェクトのリンクの全部に、書き戻しの要求だけが立ち、ジョブの登録に失敗した状態にする
    async fn mark_pending_push(&self) {
        github_issue_links::Entity::update_many()
            .col_expr(
                github_issue_links::Column::PendingPush,
                sea_orm::sea_query::Expr::value(true),
            )
            .col_expr(
                github_issue_links::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(Utc::now()),
            )
            .filter(github_issue_links::Column::ProjectId.eq(self.tp.project_id))
            .exec(&self.app.state.db)
            .await
            .expect("mark pending push");
    }

    /// タスクの書き戻しのジョブを、指定の状態と残りの試行回数へ進める。返すのは進めた行数
    async fn advance_push_jobs(&self, task_id: Uuid, status: &str, retries_left: i32) -> u64 {
        self.app
            .state
            .db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "UPDATE apalis.jobs SET status = $1, attempts = max_attempts - $2 \
                 WHERE job_type = $3 AND convert_from(job, 'UTF8') LIKE $4",
                [
                    status.into(),
                    retries_left.into(),
                    job::github_issue_sync::QUEUE_NAME.into(),
                    format!("%{task_id}%").into(),
                ],
            ))
            .await
            .expect("advance push job")
            .rows_affected()
    }

    /// タスクの書き戻しのジョブの状態の一覧
    async fn push_job_statuses(&self, task_id: Uuid) -> Vec<String> {
        self.app
            .state
            .db
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT status FROM apalis.jobs \
                 WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2 ORDER BY status",
                [
                    job::github_issue_sync::QUEUE_NAME.into(),
                    format!("%{task_id}%").into(),
                ],
            ))
            .await
            .expect("query push jobs")
            .iter()
            .map(|row| row.try_get("", "status").expect("status"))
            .collect()
    }
}

/// リンクのあるタスクが多くても、一括更新は書き戻しのジョブを 1 回の INSERT でまとめて積む
/// （1 件ずつだと件数ぶん DB を往復して応答が延びる）。対照: リンクの無いタスクは積まない
#[tokio::test]
async fn a_bulk_update_enqueues_every_push_job_in_one_insert() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    // ページサイズなどの境界（30 件）を越える件数にする
    let linked = fx.linked_tasks(31).await;
    let plain = fx.task(json!({})).await;
    let mut task_ids = linked.clone();
    task_ids.push(plain);

    let db = &fx.app.state.db;
    crate::common::start_push_insert_log(db).await;
    let updated = fx
        .post(
            "/tasks/bulk",
            json!({ "task_ids": task_ids, "update": { "status_id": fx.doing } }),
            StatusCode::OK,
        )
        .await;
    let inserts = crate::common::take_push_insert_log(db).await;
    assert_eq!(updated["updated"], 32);
    let effects = fx.take().await;
    assert_eq!(effects.pending_push, linked);
    assert_eq!(effects.push_jobs, linked);
    assert_eq!(inserts, vec![31], "1 回の INSERT で全件を積む");
}

/// 積めずに残った書き戻しの要求を、スイープは 1 回の INSERT でまとめて積み直す
#[tokio::test]
async fn the_sweep_enqueues_every_pending_push_in_one_insert() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let linked = fx.linked_tasks(31).await;
    let db = &fx.app.state.db;
    fx.mark_pending_push().await;

    crate::common::start_push_insert_log(db).await;
    let count = job::github_issue_sync::sweep_pending(
        db,
        &fx.app.state.github_issue_sync_storage,
        &fx.app.state.settings,
    )
    .await
    .expect("sweep");
    let inserts = crate::common::take_push_insert_log(db).await;
    // スイープは全プロジェクトを見るので、DB を共有する他の試験の残りも拾いうる
    assert!(count >= linked.len(), "{count}");
    assert_eq!(inserts, vec![count as i64], "1 回の INSERT で全件を積む");
    let effects = fx.take().await;
    assert_eq!(effects.pending_push, linked);
    assert_eq!(effects.push_jobs, linked);
}

/// スイープは、まだ走る書き戻しのジョブ（待機・取得済み・実行中・再試行待ち）があるタスクを
/// 積み増さない（積み増すと、書き戻しが進まないあいだ 5 分ごとに行が溜まる）。
/// ジョブが終わった（完了・打ち切り・回数切れの失敗）タスクは、終わった行を消して積み直す。
/// ホストの障害で毎回失敗しても、何周しても要求 1 件の行は 1 つに収まる
#[tokio::test]
async fn the_sweep_skips_tasks_whose_push_job_is_still_queued() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    // (1 回目のジョブを進める状態, 残りの試行回数, 2 回目のスイープで積み直すか)
    let cases = [
        ("Pending", 1, false),
        ("Queued", 1, false),
        ("Running", 1, false),
        ("Failed", 1, false),
        ("Failed", 0, true),
        ("Done", 1, true),
        ("Killed", 1, true),
    ];
    let linked = fx.linked_tasks(cases.len() as i32).await;
    let db = &fx.app.state.db;
    let storage = &fx.app.state.github_issue_sync_storage;
    let settings = &fx.app.state.settings;
    fx.mark_pending_push().await;
    job::github_issue_sync::sweep_pending(db, storage, settings)
        .await
        .expect("first sweep");

    for (task_id, (status, retries_left, _)) in linked.iter().zip(cases) {
        assert_eq!(
            fx.advance_push_jobs(*task_id, status, retries_left).await,
            1,
            "1 回目のスイープはタスクごとに 1 件積む"
        );
    }

    job::github_issue_sync::sweep_pending(db, storage, settings)
        .await
        .expect("second sweep");
    for (task_id, (status, _, again)) in linked.iter().zip(cases) {
        let expected = if again { "Pending" } else { status };
        assert_eq!(fx.push_job_statuses(*task_id).await, [expected], "{status}");
    }

    // 3 回目: どれも回数切れで失敗した（ホストの障害）。終わった行は積み直す前に消える
    for task_id in &linked {
        fx.advance_push_jobs(*task_id, "Failed", 0).await;
    }
    job::github_issue_sync::sweep_pending(db, storage, settings)
        .await
        .expect("third sweep");
    let effects = fx.take().await;
    assert_eq!(effects.pending_push, linked, "要求はどれも残る");
    assert_eq!(effects.push_jobs, linked, "タスクごとに 1 行");
}

/// どのホストの同期も無効なら、スイープは積まない（ジョブは何もせずに終わり、行だけが溜まる）
#[tokio::test]
async fn the_sweep_enqueues_nothing_when_no_forge_sync_is_enabled() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let linked = fx.linked_tasks(2).await;
    fx.mark_pending_push().await;
    let mut settings = fx.app.state.settings.clone();
    settings.github_app = None;
    settings.forgejo = None;
    settings.gitlab = None;

    let count = job::github_issue_sync::sweep_pending(
        &fx.app.state.db,
        &fx.app.state.github_issue_sync_storage,
        &settings,
    )
    .await
    .expect("sweep");
    assert_eq!(count, 0);
    let effects = fx.take().await;
    assert_eq!(
        effects.pending_push, linked,
        "要求は残す（設定を入れれば書き戻す）"
    );
    assert!(effects.push_jobs.is_empty());
}

/// 書き戻しは、二度と書けない要求（削除したタスク、連携の違うリンク）を下ろす。
/// 対照: ホストの設定が無いだけの要求は、設定を入れれば書けるので残す
#[tokio::test]
async fn push_drops_requests_that_can_never_be_written() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let linked = fx.linked_tasks(3).await;
    let (unconfigured, deleted, moved) = (linked[0], linked[1], linked[2]);
    fx.mark_pending_push().await;
    let db = &fx.app.state.db;
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "UPDATE tasks SET deleted_at = now() WHERE id = $1",
        [deleted.into()],
    ))
    .await
    .expect("delete task");
    let other = fx.app.insert_tenant_project(fx.owner.id).await;
    db.execute_raw(Statement::from_sql_and_values(
        DatabaseBackend::Postgres,
        "UPDATE github_issue_links SET project_id = $1 WHERE task_id = $2",
        [other.project_id.into(), moved.into()],
    ))
    .await
    .expect("move link");
    let mut settings = fx.app.state.settings.clone();
    settings.github_app = None;

    for task_id in &linked {
        service::github::sync::push_task(db, &fx.app.state.http_client, &settings, *task_id)
            .await
            .expect("push");
    }
    let pending: HashSet<Uuid> = github_issue_links::Entity::find()
        .filter(github_issue_links::Column::TaskId.is_in(linked.clone()))
        .filter(github_issue_links::Column::PendingPush.eq(true))
        .all(db)
        .await
        .expect("query links")
        .into_iter()
        .map(|link| link.task_id)
        .collect();
    assert_eq!(pending, HashSet::from([unconfigured]));
}

/// 担当者の追加（他人・自分）・完了・取り消し・削除と、最後の 1 人の完了による移動
#[tokio::test]
async fn assignee_operations() {
    let mut fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let (owner, alice) = (fx.owner.clone(), fx.member().await);
    fx.settings(&alice, &["assigned"], &["assigned"]).await;
    let task = fx.task(json!({ "require_all_assignees_done": true })).await;
    fx.link_issue(task, 1).await;
    let assignees = format!("/tasks/{task}/assignees");

    fx.post(
        &assignees,
        json!({ "user_id": alice.id, "role": "assignee" }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                task,
                &owner,
                "assignee_added",
                json!({ "user_id": alice.id, "role": "assignee" }),
            )],
            notifications: vec![fx.assigned(&alice, task, &owner, "assignee", true)],
            ..Default::default()
        }
    );

    // 自分で自分を担当にしたときは、ウォッチャーの登録だけで通知しない
    fx.post(
        &assignees,
        json!({ "user_id": owner.id, "role": "reviewer" }),
        StatusCode::CREATED,
    )
    .await;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                task,
                &owner,
                "assignee_added",
                json!({ "user_id": owner.id, "role": "reviewer" }),
            )],
            ..Default::default()
        }
    );
    assert_eq!(
        fx.watchers(task).await,
        by_id([&owner, &alice]).map(|user| user.id)
    );

    let own = format!("{assignees}/{}", owner.id);
    for (operation, event_type) in [
        ("complete", "assignee_completed"),
        ("reopen", "assignee_reopened"),
    ] {
        let url = format!("{own}/{operation}");
        fx.post(&url, json!({}), StatusCode::OK).await;
        // 2 度目は何も変わらないので積まない
        fx.post(&url, json!({}), StatusCode::OK).await;
        assert_eq!(
            fx.take().await,
            Effects {
                activities: vec![activity(
                    task,
                    &owner,
                    event_type,
                    json!({ "user_id": owner.id })
                )],
                ..Default::default()
            }
        );
    }

    fx.delete(&own).await;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                task,
                &owner,
                "assignee_removed",
                json!({ "user_id": owner.id }),
            )],
            ..Default::default()
        }
    );

    // 最後の 1 人が完了にすると、その人を操作者としてタスクが完了へ移る
    fx.login(&alice).await;
    fx.post(
        &format!("{assignees}/{}/complete", alice.id),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![
                activity(
                    task,
                    &alice,
                    "assignee_completed",
                    json!({ "user_id": alice.id }),
                ),
                activity(
                    task,
                    &alice,
                    "status_changed",
                    json!({ "from": "Todo", "to": "Done" }),
                ),
            ],
            notifications: vec![fx.notification(
                &owner,
                "status_changed",
                Some(task),
                json!({ "from": "Todo", "to": "Done", "changed_by": username(&alice) }),
                false,
            )],
            pending_push: vec![task],
            push_jobs: vec![task],
            ..Default::default()
        }
    );
}

/// 作成。担当者の重複は初出を採用し、本人には通知せず、Webhook の `assignees` は初出の順
#[tokio::test]
async fn creating_a_task() {
    let fx = Fx::new().await;
    let (alice, bob) = (fx.member().await, fx.member().await);
    let label = fx.label("作成時").await;
    let created = fx
        .post(
            "/tasks",
            json!({
                "title": "新しいタスク",
                "description": format!("{} {} 確認", mark(&bob), mark(&fx.owner)),
                "status_id": fx.todo,
                "hard_deadline": "2026-12-01T09:30:00Z",
                "label_ids": [label],
                "assignees": [
                    { "user_id": alice.id, "role": "reviewer" },
                    { "user_id": fx.owner.id, "role": "assignee" },
                    { "user_id": alice.id, "role": "primary" },
                ],
            }),
            StatusCode::CREATED,
        )
        .await;
    let created_assignees = created["assignees"].as_array().expect("assignees array");
    assert_eq!(created_assignees.len(), 2);
    let alice_assignee = created_assignees
        .iter()
        .find(|a| a["user"]["id"] == alice.id.to_string())
        .expect("alice assignee");
    assert_eq!(alice_assignee["role"], "reviewer");
    let owner_assignee = created_assignees
        .iter()
        .find(|a| a["user"]["id"] == fx.owner.id.to_string())
        .expect("owner assignee");
    assert_eq!(owner_assignee["role"], "assignee");
    let task = uuid_of(&created["id"]);
    // `take` は表ごとに分けて返すので、表をまたぐ順はここで見る
    let order: Vec<String> = fx
        .app
        .state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT kind FROM ( \
                 SELECT created_at, notification_type::text AS kind \
                 FROM notifications WHERE task_id = $1 \
                 UNION ALL \
                 SELECT created_at, event_type::text FROM task_activities WHERE task_id = $1 \
                 UNION ALL \
                 SELECT d.created_at, d.event::text FROM webhook_deliveries d \
                 JOIN webhooks w ON w.id = d.webhook_id WHERE w.project_id = $2 \
             ) effects ORDER BY created_at",
            [task.into(), fx.tp.project_id.into()],
        ))
        .await
        .expect("query effect order")
        .iter()
        .map(|row| row.try_get("", "kind").expect("kind"))
        .collect();
    assert_eq!(
        order,
        ["assigned", "mentioned", "task_created", "task.created"]
    );
    assert_eq!(
        fx.take().await,
        Effects {
            // 担当者とラベルは作成時には個別に積まない
            activities: vec![activity(task, &fx.owner, "task_created", json!({}))],
            notifications: vec![
                fx.assigned(&alice, task, &fx.owner, "reviewer", false),
                fx.notification(
                    &bob,
                    "mentioned",
                    Some(task),
                    json!({ "source": "task_description", "author": username(&fx.owner) }),
                    false,
                ),
            ],
            deliveries: vec![
                fx.delivery(
                    "task.created",
                    &fx.owner,
                    json!({
                        "task": {
                            "id": task,
                            "seq_id": 1,
                            "title": "新しいタスク",
                            "priority": "medium",
                            "status": "Todo",
                            "assignees": [
                                { "user_id": alice.id, "role": "reviewer" },
                                { "user_id": fx.owner.id, "role": "assignee" },
                            ],
                            "hard_deadline": "2026-12-01T09:30:00Z",
                            "created_by": fx.owner.id,
                        },
                    }),
                )
                .await
            ],
            ..Default::default()
        }
    );
    // 名指しされた人もウォッチャーになる
    assert_eq!(
        fx.watchers(task).await,
        by_id([&fx.owner, &alice, &bob]).map(|user| user.id)
    );
}

/// 一括作成は 1 件でも失敗したら、先に作れた要素の副作用も残さない
#[tokio::test]
async fn a_failed_bulk_create_leaves_no_effects() {
    let fx = Fx::new().await;
    let alice = fx.member().await;
    let good = json!({
        "title": "作れる",
        "description": mark(&alice),
        "status_id": fx.todo,
        "assignees": [{ "user_id": alice.id, "role": "assignee" }],
    });
    let mut bad = good.clone();
    bad["status_id"] = json!(Uuid::new_v4());
    fx.post(
        "/tasks/bulk-create",
        json!({ "tasks": [good, bad] }),
        StatusCode::BAD_REQUEST,
    )
    .await;
    // `take` は残ったタスクから履歴を引くので、巻き戻りはタスクの件数でも確かめる
    assert_eq!(fx.take().await, Effects::default());
    let left = tasks::Entity::find()
        .filter(tasks::Column::ProjectId.eq(fx.tp.project_id))
        .count(&fx.app.state.db)
        .await
        .expect("count tasks");
    assert_eq!(left, 0);

    // 対照: 通る要素だけなら、件数ぶん残る
    fx.post(
        "/tasks/bulk-create",
        json!({ "tasks": [good, good] }),
        StatusCode::CREATED,
    )
    .await;
    let effects = fx.take().await;
    assert_eq!(effects.activities.len(), 2);
    assert_eq!(effects.notifications.len(), 4);
    assert_eq!(effects.deliveries.len(), 2);
}

/// コメントの投稿・編集・削除。メンションの通知が届いた人だけ `comment_added` から除く
#[tokio::test]
async fn comment_operations() {
    let fx = Fx::new().await;
    let (alice, bob, carol, dave) = (
        fx.member().await,
        fx.member().await,
        fx.member().await,
        fx.member().await,
    );
    // メンションの通知だけを切っている人。名指しされても `mentioned` は届かない
    fx.settings(&carol, &["comment_added"], &["comment_added"])
        .await;
    let task = fx.task(json!({ "title": "話題" })).await;
    for user in [&fx.owner, &alice, &bob] {
        fx.watch(task, user).await;
    }
    let comments = format!("/tasks/{task}/comments");

    let created = fx
        .post(
            &comments,
            json!({ "body": format!("{} {} {} どうですか", mark(&alice), mark(&carol), mark(&fx.owner)) }),
            StatusCode::CREATED,
        )
        .await;
    let comment = uuid_of(&created["id"]);
    let payload = json!({ "comment_id": comment, "author": username(&fx.owner) });
    let mut notifications =
        vec![fx.notification(&alice, "mentioned", Some(task), payload.clone(), false)];
    notifications.extend(by_id([&bob, &carol]).map(|user| {
        fx.notification(
            user,
            "comment_added",
            Some(task),
            payload.clone(),
            user.id == carol.id,
        )
    }));
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                task,
                &fx.owner,
                "comment_added",
                json!({ "comment_id": comment }),
            )],
            notifications,
            deliveries: vec![
                fx.delivery(
                    "comment.created",
                    &fx.owner,
                    json!({
                        "task": { "id": task, "seq_id": 1, "title": "話題" },
                        "comment": {
                            "id": comment,
                            "author": username(&fx.owner),
                            // 印ではなく今の表示名で外へ出す
                            "body": format!(
                                "@{} @{} @{} どうですか",
                                username(&alice),
                                username(&carol),
                                username(&fx.owner),
                            ),
                        },
                    }),
                )
                .await
            ],
            ..Default::default()
        }
    );
    assert_eq!(
        fx.watchers(task).await,
        by_id([&fx.owner, &alice, &bob, &carol]).map(|user| user.id),
        "通知を切っていても、名指しされた人はウォッチャーになる"
    );

    // 編集は増えた名指しにだけ届き、Webhook も `comment_added` も出さない
    fx.put(
        &format!("{comments}/{comment}"),
        json!({ "body": format!("{} {} どうですか", mark(&alice), mark(&dave)) }),
    )
    .await;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                task,
                &fx.owner,
                "comment_edited",
                json!({ "comment_id": comment }),
            )],
            notifications: vec![fx.notification(&dave, "mentioned", Some(task), payload, false)],
            ..Default::default()
        }
    );
    assert_eq!(
        fx.watchers(task).await,
        by_id([&fx.owner, &alice, &bob, &carol, &dave]).map(|user| user.id)
    );

    fx.delete(&format!("{comments}/{comment}")).await;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                task,
                &fx.owner,
                "comment_deleted",
                json!({ "comment_id": comment }),
            )],
            ..Default::default()
        }
    );
}

/// 関連の追加・解除、説明文の版の削除、アーカイブ。どれも履歴だけを残す
#[tokio::test]
async fn activity_only_operations() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let watcher = fx.member().await;
    let task = fx.task(json!({ "description": "初版" })).await;
    let other = fx.task(json!({ "title": "相手" })).await;
    for id in [task, other] {
        fx.watch(id, &watcher).await;
    }
    fx.link_issue(task, 1).await;
    let only = |event_type: &str, payload: Value| Effects {
        activities: vec![activity(task, &fx.owner, event_type, payload)],
        ..Default::default()
    };

    // 追加は `blocked_by` でも `blocks` と書き、解除は向きどおりに書く
    for relation_type in ["blocks", "blocked_by"] {
        let relation = fx
            .post(
                &format!("/tasks/{task}/relations"),
                json!({ "type": relation_type, "target_task_id": other }),
                StatusCode::CREATED,
            )
            .await;
        assert_eq!(
            fx.take().await,
            only(
                "relation_added",
                json!({ "type": "blocks", "target_seq_id": 2 })
            )
        );
        let id = uuid_of(&relation["id"]);
        fx.delete(&format!("/tasks/{task}/relations/{id}")).await;
        assert_eq!(
            fx.take().await,
            only(
                "relation_removed",
                json!({ "type": relation_type, "target_seq_id": 2 })
            )
        );
    }

    for (operation, event_type) in [("archive", "archived"), ("unarchive", "unarchived")] {
        fx.post(
            &format!("/tasks/{task}/{operation}"),
            json!({}),
            StatusCode::OK,
        )
        .await;
        assert_eq!(fx.take().await, only(event_type, json!({})));
    }

    // 初版（編集者なし）・2 版（オーナー）・3 版（最新。消せない）
    for body in ["2 版", "3 版"] {
        fx.put(&format!("/tasks/{task}"), json!({ "description": body }))
            .await;
    }
    fx.take().await;
    let revisions = task_description_revisions::Entity::find()
        .filter(task_description_revisions::Column::TaskId.eq(task))
        .order_by_asc(task_description_revisions::Column::CreatedAt)
        .all(&fx.app.state.db)
        .await
        .expect("query revisions");
    assert_eq!(revisions.len(), 3);
    for (revision, editor) in revisions.iter().zip([None, Some(fx.owner.id)]) {
        fx.delete(&format!(
            "/tasks/{task}/description-revisions/{}",
            revision.id
        ))
        .await;
        assert_eq!(
            fx.take().await,
            only(
                "description_revision_deleted",
                json!({
                    "revision_id": revision.id,
                    "revision_created_at": revision.created_at,
                    "revision_editor_id": editor,
                }),
            )
        );
    }
}

/// レビューの起票・指摘の遷移・引き継ぎ。通知と Webhook は同じ payload を持ち、履歴は
/// 繰り延べ先タスクの分だけ積む
#[tokio::test]
async fn review_operations() {
    let mut fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let (owner, alice) = (fx.owner.clone(), fx.member().await);
    // 全ラウンドの購読者。`review_round_created` は入れていないが、起票は届く
    fx.settings(&alice, &["review_round_any"], &["review_round_any"])
        .await;

    let summary = "総".repeat(201);
    let review = fx
        .post(
            "/reviews",
            json!({
                "pr_number": 10,
                "head_sha": HEAD,
                "summary": summary,
                "findings": [
                    { "severity": "low", "title": "境界値が未検証", "body": "根拠" },
                    { "severity": "nit", "title": "命名", "body": "根拠" },
                ],
            }),
            StatusCode::CREATED,
        )
        .await;
    let finding = review["findings"]
        .as_array()
        .expect("findings")
        .iter()
        .find(|f| f["severity"] == "low")
        .expect("low finding")["id"]
        .clone();
    let round = json!({
        "project_id": fx.tp.project_id,
        "review_id": review["id"],
        "repo": format!("{REPO_OWNER}/{REPO_NAME}"),
        "pr_number": 10,
        "round": 1,
        "head_sha": HEAD,
        "reviewer": username(&owner),
        "counts": { "high": 0, "medium": 0, "low": 1, "nit": 1 },
        "summary_excerpt": "総".repeat(200),
    });
    assert_eq!(
        fx.take().await,
        Effects {
            notifications: vec![fx.notification(
                &alice,
                "review_round_created",
                None,
                round.clone(),
                true
            )],
            deliveries: vec![
                fx.delivery("review.round_created", &owner, round.clone())
                    .await
            ],
            ..Default::default()
        }
    );

    // 遷移は関係者（起票者）にだけ届く
    fx.login(&alice).await;
    let changed = |from: &str, to: &str, note: Option<&str>| {
        json!({
            "project_id": fx.tp.project_id,
            "review_id": review["id"],
            "finding_id": finding,
            "repo": format!("{REPO_OWNER}/{REPO_NAME}"),
            "pr_number": 10,
            "round": 1,
            "title": "境界値が未検証",
            "severity": "low",
            "from": from,
            "to": to,
            "actor": username(&alice),
            "note": note,
        })
    };
    let url = format!("/review-findings/{}", finding.as_str().expect("id"));
    for (from, to, note) in [
        ("open", "deferred", None),
        ("deferred", "open", None),
        ("open", "fixed", Some("直しました")),
    ] {
        let mut body = json!({ "state": to });
        if let Some(note) = note {
            body["note"] = json!(note);
        }
        let res = fx.app.patch_json_with_session(&fx.path(&url), body).await;
        assert_eq!(res.status(), StatusCode::OK, "{from} -> {to}");
        let mut payload = changed(from, to, note);
        let deferred_task = entity::review_findings::Entity::find_by_id(uuid_of(&finding))
            .one(&fx.app.state.db)
            .await
            .expect("query finding")
            .expect("finding")
            .deferred_task_id;
        // 繰り延べ先タスクの起票とクローズは、タスクの履歴と Webhook を残す（TASK-775）。
        // ウォッチャーが居ないので status_changed の通知は無く、Issue のリンクも無いので要求も無い
        let (activities, mut deliveries) = match (from, to) {
            ("open", "deferred") => {
                let task = deferred_task.expect("deferred task");
                payload["deferred_task_id"] = json!(task);
                (
                    vec![activity(task, &alice, "task_created", json!({}))],
                    vec![
                        fx.delivery(
                            "task.created",
                            &alice,
                            json!({ "task": {
                                "id": task,
                                "seq_id": 1,
                                "title": "[レビュー指摘] 境界値が未検証",
                                "priority": "low",
                                "status": "Todo",
                                "assignees": [],
                                "hard_deadline": null,
                                "created_by": alice.id,
                            } }),
                        )
                        .await,
                    ],
                )
            }
            ("deferred", "open") => (
                vec![activity(
                    deferred_task.expect("deferred task"),
                    &alice,
                    "status_changed",
                    json!({ "from": "Todo", "to": "Done" }),
                )],
                vec![],
            ),
            _ => (vec![], vec![]),
        };
        let mut webhook_fields = payload.clone();
        webhook_fields
            .as_object_mut()
            .expect("object")
            .remove("actor");
        deliveries.push(
            fx.delivery("review.finding_changed", &alice, webhook_fields)
                .await,
        );
        assert_eq!(
            fx.take().await,
            Effects {
                activities,
                notifications: vec![fx.notification(
                    &owner,
                    "review_finding_changed",
                    None,
                    payload,
                    false
                )],
                deliveries,
                ..Default::default()
            },
            "{from} -> {to}"
        );
    }

    // 引き継ぎは、引き継いだ人を操作者として元のラウンドの起票者に届く
    let carried = fx
        .post(
            "/reviews/carry-over",
            json!({ "from_pr_number": 10, "from_repo": null, "to_pr_number": 11 }),
            StatusCode::CREATED,
        )
        .await;
    let copy = &carried["rounds"][0];
    let mut payload = round;
    payload["review_id"] = copy["id"].clone();
    payload["pr_number"] = json!(11);
    payload["summary_excerpt"] = json!(
        copy["summary"]
            .as_str()
            .expect("summary")
            .chars()
            .take(200)
            .collect::<String>()
    );
    payload["carried_by"] = json!(username(&alice));
    payload["carried_from"] = json!({ "review_id": review["id"], "pr_number": 10, "round": 1 });
    assert_eq!(
        fx.take().await,
        Effects {
            notifications: vec![fx.notification(
                &owner,
                "review_round_created",
                None,
                payload.clone(),
                false
            )],
            deliveries: vec![fx.delivery("review.round_created", &alice, payload).await],
            ..Default::default()
        }
    );
}

/// 要約ジョブが後から PR の作者を解決したら、その人にだけ 1 回知らせる。Webhook は出さない
// serial: GITHUB_API_BASE_URL を差し替えるため、他の GitHub テストと並列に走らせない。
#[serial_test::serial]
#[tokio::test]
async fn a_late_resolved_author_is_notified_once() {
    let mock_server = wiremock::MockServer::start().await;
    // SAFETY: serial アトリビュートにより他テストとの並列実行を防いでいる。
    unsafe {
        std::env::set_var("GITHUB_API_BASE_URL", mock_server.uri());
    }
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let marker = service::github::pr_comments::summary_marker(fx.tp.project_id);
    // モックの PR の作者。1 つの DB を共有する `cargo test` でも他の試験の接続とぶつからない名前にする
    let login = format!("yupix-{}", Uuid::new_v4().simple());
    mount_mocks_by(&mock_server, false, &marker, &login).await;
    let author = fx.member().await;
    fx.settings(
        &author,
        &["review_round_created"],
        &["review_round_created"],
    )
    .await;
    link_github_login(&fx.app, author.id, &login).await;
    let review = fx
        .post(
            "/reviews",
            json!({
                "pr_number": PR_NUMBER,
                "head_sha": REVIEWED_HEAD,
                "summary": "総評",
                "findings": [{ "severity": "low", "title": "命名", "body": "根拠" }],
            }),
            StatusCode::CREATED,
        )
        .await;
    let round = json!({
        "project_id": fx.tp.project_id,
        "review_id": review["id"],
        "repo": format!("{REPO_OWNER}/{REPO_NAME}"),
        "pr_number": PR_NUMBER,
        "round": 1,
        "head_sha": REVIEWED_HEAD,
        "reviewer": username(&fx.owner),
        "counts": { "high": 0, "medium": 0, "low": 1, "nit": 0 },
        "summary_excerpt": "総評",
    });
    // 起票の時点では作者が分からない
    assert_eq!(
        fx.take().await,
        Effects {
            deliveries: vec![
                fx.delivery("review.round_created", &fx.owner, round.clone())
                    .await
            ],
            ..Default::default()
        }
    );

    for expected in [
        vec![fx.notification(&author, "review_round_created", None, round, true)],
        vec![],
    ] {
        job::review_summary::process(
            job::ReviewSummaryJob {
                project_id: fx.tp.project_id,
                pr_number: PR_NUMBER,
                repo_owner: REPO_OWNER.into(),
                repo_name: REPO_NAME.into(),
                host: "github".into(),
                host_url: "https://github.com".into(),
            },
            apalis::prelude::Data::new(job_state(&fx.app)),
        )
        .await
        .expect("review summary job");
        assert_eq!(
            fx.take().await,
            Effects {
                notifications: expected,
                ..Default::default()
            }
        );
    }
}

/// PR のリンク（レビュー待ちへの移動）・マージ・手のリンクと解除
#[tokio::test]
async fn pull_request_operations() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let (author, watcher) = (fx.member().await, fx.member().await);
    // 1 つの DB を共有する `cargo test` でも他の試験の接続とぶつからない名前にする
    let login = format!("octo-{}", Uuid::new_v4().simple());
    link_github_login(&fx.app, author.id, &login).await;
    let events = ["status_changed", "pr_merged"];
    fx.settings(&watcher, &events, &["pr_merged"]).await;
    let task = fx.task(json!({})).await;
    let other = fx.task(json!({})).await;
    fx.watch(task, &watcher).await;
    fx.link_issue(task, 1).await;
    fx.link_issue(other, 2).await;

    let db = &fx.app.state.db;
    let key = projects::Entity::find_by_id(fx.tp.project_id)
        .one(db)
        .await
        .expect("query project")
        .expect("project")
        .key;
    let repo = ForgeRepo {
        host: "github".into(),
        host_url: "https://github.com".into(),
        repo_owner: REPO_OWNER.into(),
        repo_name: REPO_NAME.into(),
    };
    let html_url = "https://github.com/acme/backend/pull/5";
    let opened = PullRequestSnapshot {
        title: format!("feat: 連携 ({key}-1)"),
        body: format!("Closes {key}-1"),
        author_handle: login.clone(),
        state: "open".into(),
        draft: Some(false),
        merged_at: None,
        head_sha: HEAD.into(),
        head_branch: "feat".into(),
        head_repo: Some(service::forge::pull_requests::HeadRepo {
            owner: REPO_OWNER.into(),
            name: REPO_NAME.into(),
        }),
        html_url: html_url.into(),
        updated_at: utc("2026-10-01T00:00:00Z"),
    };
    let apply = |snapshot: PullRequestSnapshot, requests_review: bool| {
        service::forge::pull_requests::apply_pull_request(
            db,
            fx.tp.project_id,
            &repo,
            5,
            snapshot,
            requests_review,
            None,
            || async { anyhow::bail!("取り直しは要らない") },
            |_| async { Ok(true) },
        )
    };
    apply(opened.clone(), true).await.expect("opened");
    let pull_request = entity::forge_pull_requests::Entity::find()
        .filter(entity::forge_pull_requests::Column::ProjectId.eq(fx.tp.project_id))
        .one(db)
        .await
        .expect("query pull request")
        .expect("pull request")
        .id;
    let system_status = |from: &str, to: &str| {
        fx.notification(
            &watcher,
            "status_changed",
            Some(task),
            json!({ "from": from, "to": to, "changed_by": "システム" }),
            false,
        )
    };
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![
                activity_row(
                    task,
                    Some(author.id),
                    "forge_pull_request_linked",
                    json!({
                        "host": "github",
                        "number": 5,
                        "title": opened.title,
                        "author_handle": login,
                        "html_url": html_url,
                        "state": "open",
                        "source": "title",
                    }),
                    Some(format!("forge_pull_request_linked:{pull_request}:{task}")),
                ),
                activity_row(
                    task,
                    None,
                    "status_changed",
                    json!({ "from": "Todo", "to": "Review" }),
                    None,
                ),
            ],
            notifications: vec![system_status("Todo", "Review")],
            // レビュー待ちへの移動は、題・本文・完了のどれも変えないので書き戻さない
            ..Default::default()
        }
    );

    let merged_at = utc("2026-10-02T00:00:00Z");
    let merged = PullRequestSnapshot {
        state: "closed".into(),
        merged_at: Some(merged_at),
        updated_at: merged_at,
        ..opened.clone()
    };
    apply(merged.clone(), false).await.expect("merged");
    // リンクの履歴は `dedupe_key` で 1 回きりなので、もう 1 度反映しても増えない
    assert_eq!(
        fx.take().await,
        Effects {
            notifications: vec![fx.notification(
                &watcher,
                "pr_merged",
                Some(task),
                json!({
                    "number": 5,
                    "title": opened.title,
                    "html_url": html_url,
                    "repo_owner": REPO_OWNER,
                    "repo_name": REPO_NAME,
                }),
                true,
            )],
            ..Default::default()
        }
    );

    let merge_effects = || {
        service::forge::merge_effects::apply_merge_effects(
            db,
            fx.tp.project_id,
            &repo,
            5,
            &merged,
            None,
        )
    };
    assert_eq!(
        merge_effects().await.expect("merge effects"),
        Some(vec![task]),
        "確定後に書き戻しのジョブを積むタスク"
    );
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![
                activity_row(
                    task,
                    None,
                    "forge_pull_request_merged",
                    json!({
                        "host": "github",
                        "number": 5,
                        "title": opened.title,
                        "author_handle": login,
                        "html_url": html_url,
                        "state": "merged",
                    }),
                    Some(format!("forge_pull_request_merged:{pull_request}:{task}")),
                ),
                activity_row(
                    task,
                    None,
                    "status_changed",
                    json!({ "from": "Review", "to": "Done" }),
                    None,
                ),
            ],
            notifications: vec![system_status("Review", "Done")],
            pending_push: vec![task],
            ..Default::default()
        }
    );
    let row = tasks::Entity::find_by_id(task)
        .one(db)
        .await
        .expect("query task")
        .expect("task");
    assert_eq!(row.status_id, fx.done);
    // 再送では何も起きない
    assert_eq!(merge_effects().await.expect("again"), None);
    assert_eq!(fx.take().await, Effects::default());

    // 手のリンクは操作者を主語にし、通知もステータスの移動もしない
    service::forge::pull_requests::link_manually(
        db,
        fx.tp.project_id,
        &repo,
        5,
        html_url,
        other,
        true,
        fx.owner.id,
    )
    .await
    .expect("link manually");
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity_row(
                other,
                Some(fx.owner.id),
                "forge_pull_request_linked",
                json!({
                    "host": "github",
                    "number": 5,
                    "title": opened.title,
                    "author_handle": login,
                    "html_url": html_url,
                    "state": "merged",
                    "source": "manual",
                }),
                Some(format!("forge_pull_request_linked:{pull_request}:{other}")),
            )],
            ..Default::default()
        }
    );
    assert!(
        service::forge::pull_requests::unlink(
            db,
            fx.tp.project_id,
            other,
            pull_request,
            fx.owner.id
        )
        .await
        .expect("unlink")
    );
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                other,
                &fx.owner,
                "forge_pull_request_unlinked",
                json!({
                    "host": "github",
                    "number": 5,
                    "html_url": html_url,
                    "pull_request_id": pull_request,
                }),
            )],
            ..Default::default()
        }
    );
}

/// `pr_merged` は 1 人 1 通。リンク先のタスクの側で可視性か設定に落ちた人も、
/// 後ろの候補（レビュアー）として通れば届く（落ちた候補を通知済みにしない）
#[tokio::test]
async fn a_merge_notifies_through_the_first_candidate_that_passes() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let db = &fx.app.state.db;
    let alice = fx.member().await;
    let repo = ForgeRepo {
        host: "github".into(),
        host_url: "https://github.com".into(),
        repo_owner: REPO_OWNER.into(),
        repo_name: REPO_NAME.into(),
    };
    let opened = PullRequestSnapshot {
        title: "feat: 連携".into(),
        body: String::new(),
        author_handle: "octo".into(),
        state: "open".into(),
        draft: Some(false),
        merged_at: None,
        head_sha: HEAD.into(),
        head_branch: "feat".into(),
        head_repo: None,
        html_url: "https://github.com/acme/backend/pull/5".into(),
        updated_at: utc("2026-10-01T00:00:00Z"),
    };
    let apply = |snapshot: PullRequestSnapshot| {
        service::forge::pull_requests::apply_pull_request(
            db,
            fx.tp.project_id,
            &repo,
            5,
            snapshot,
            false,
            None,
            || async { anyhow::bail!("取り直しは要らない") },
            |_| async { Ok(true) },
        )
    };
    apply(opened.clone()).await.expect("opened");
    let pull_request = entity::forge_pull_requests::Entity::find()
        .filter(entity::forge_pull_requests::Column::ProjectId.eq(fx.tp.project_id))
        .one(db)
        .await
        .expect("query pull request")
        .expect("pull request")
        .id;

    // レビュアーは持ち主と alice（alice のラウンドは持ち主のものの写し）
    let review = fx
        .post(
            "/reviews",
            json!({ "pr_number": 5, "head_sha": HEAD, "summary": "総評", "findings": [] }),
            StatusCode::CREATED,
        )
        .await;
    let mut second: entity::reviews::ActiveModel =
        entity::reviews::Entity::find_by_id(uuid_of(&review["id"]))
            .one(db)
            .await
            .expect("query review")
            .expect("review")
            .into();
    second.id = Set(Uuid::new_v4());
    second.round = Set(2);
    second.reviewer_id = Set(alice.id);
    second.insert(db).await.expect("insert second round");

    // よそのテナントのプロジェクトのタスクが、この PR に結ばれている
    let stranger = fx.app.insert_user_default().await;
    let elsewhere = fx.app.insert_tenant_project(stranger.id).await;
    let status = crate::common::insert_status(
        db,
        Uuid::new_v4(),
        elsewhere.project_id,
        "Todo",
        "#888888",
        0,
        StatusCategory::Todo,
        true,
        false,
    )
    .await
    .expect("insert status");
    let local = fx.task(json!({})).await;
    let mut remote: tasks::ActiveModel = tasks::Entity::find_by_id(local)
        .one(db)
        .await
        .expect("query task")
        .expect("task")
        .into();
    let remote_id = Uuid::new_v4();
    remote.id = Set(remote_id);
    remote.project_id = Set(elsewhere.project_id);
    remote.status_id = Set(status.id);
    remote.insert(db).await.expect("insert remote task");
    entity::forge_pull_request_links::ActiveModel {
        pull_request_id: Set(pull_request),
        task_id: Set(remote_id),
        closes: Set(false),
        source: Set(entity::forge_pull_request_links::LinkSource::Manual),
        created_at: Set(Utc::now().into()),
    }
    .insert(db)
    .await
    .expect("insert link");
    // 3 人ともそのタスクのウォッチャー。持ち主はそのテナントに居ない（可視性で落ちる）。
    // alice は居るが、そのプロジェクトでは `pr_merged` を切っている（設定で落ちる）
    crate::common::ensure_tenant_member_for_project(db, elsewhere.project_id, alice.id).await;
    notification_settings::ActiveModel {
        user_id: Set(alice.id),
        project_id: Set(elsewhere.project_id),
        in_app_events: Set(vec!["status_changed".into()]),
        email_events: Set(vec![]),
        discord_mention: Set(true),
    }
    .insert(db)
    .await
    .expect("insert notification settings");
    for user in [&fx.owner, &alice, &stranger] {
        fx.watch(remote_id, user).await;
    }
    fx.take().await;

    let merged_at = utc("2026-10-02T00:00:00Z");
    apply(PullRequestSnapshot {
        state: "closed".into(),
        merged_at: Some(merged_at),
        updated_at: merged_at,
        ..opened
    })
    .await
    .expect("merged");

    let mut sent: Vec<(Uuid, Option<Uuid>, Option<Uuid>)> = notifications::Entity::find()
        .filter(notifications::Column::NotificationType.eq("pr_merged"))
        .filter(notifications::Column::UserId.is_in([fx.owner.id, alice.id, stranger.id]))
        .all(db)
        .await
        .expect("query notifications")
        .into_iter()
        .map(|row| (row.user_id, row.project_id, row.task_id))
        .collect();
    sent.sort();
    let mut expected = vec![
        (fx.owner.id, Some(fx.tp.project_id), None),
        (alice.id, Some(fx.tp.project_id), None),
        (stranger.id, Some(elsewhere.project_id), Some(remote_id)),
    ];
    expected.sort();
    assert_eq!(sent, expected);
}

/// `pr_merged` の宛先が 2 つのリンク先タスクの候補になるとき、通知はタスクの ID の
/// 若い方に結ぶ（DB が行を返す順に左右されない）。行は ID の大きい方から入れる
#[tokio::test]
async fn a_merge_binds_the_notification_to_the_lowest_task_id() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let db = &fx.app.state.db;
    let alice = fx.member().await;
    let repo = ForgeRepo {
        host: "github".into(),
        host_url: "https://github.com".into(),
        repo_owner: REPO_OWNER.into(),
        repo_name: REPO_NAME.into(),
    };
    let opened = PullRequestSnapshot {
        title: "feat: 連携".into(),
        body: String::new(),
        author_handle: "octo".into(),
        state: "open".into(),
        draft: Some(false),
        merged_at: None,
        head_sha: HEAD.into(),
        head_branch: "feat".into(),
        head_repo: None,
        html_url: "https://github.com/acme/backend/pull/5".into(),
        updated_at: utc("2026-10-01T00:00:00Z"),
    };
    let apply = |snapshot: PullRequestSnapshot| {
        service::forge::pull_requests::apply_pull_request(
            db,
            fx.tp.project_id,
            &repo,
            5,
            snapshot,
            false,
            None,
            || async { anyhow::bail!("取り直しは要らない") },
            |_| async { Ok(true) },
        )
    };
    apply(opened.clone()).await.expect("opened");
    let pull_request = entity::forge_pull_requests::Entity::find()
        .filter(entity::forge_pull_requests::Column::ProjectId.eq(fx.tp.project_id))
        .one(db)
        .await
        .expect("query pull request")
        .expect("pull request")
        .id;

    let template = tasks::Entity::find_by_id(fx.task(json!({})).await)
        .one(db)
        .await
        .expect("query task")
        .expect("task");
    let (high, low) = (Uuid::from_u128(u128::MAX), Uuid::from_u128(1));
    for (seq_id, id) in [(1001, high), (1002, low)] {
        let mut row: tasks::ActiveModel = template.clone().into();
        row.id = Set(id);
        row.seq_id = Set(seq_id);
        row.insert(db).await.expect("insert task");
        entity::forge_pull_request_links::ActiveModel {
            pull_request_id: Set(pull_request),
            task_id: Set(id),
            closes: Set(false),
            source: Set(entity::forge_pull_request_links::LinkSource::Manual),
            created_at: Set(Utc::now().into()),
        }
        .insert(db)
        .await
        .expect("insert link");
        fx.watch(id, &alice).await;
    }
    fx.take().await;

    let merged_at = utc("2026-10-02T00:00:00Z");
    apply(PullRequestSnapshot {
        state: "closed".into(),
        merged_at: Some(merged_at),
        updated_at: merged_at,
        ..opened
    })
    .await
    .expect("merged");

    let sent: Vec<Option<Uuid>> = notifications::Entity::find()
        .filter(notifications::Column::NotificationType.eq("pr_merged"))
        .filter(notifications::Column::UserId.eq(alice.id))
        .all(db)
        .await
        .expect("query notifications")
        .into_iter()
        .map(|row| row.task_id)
        .collect();
    assert_eq!(sent, vec![Some(low)]);
}

/// コミットのリンクと、マージの効果の確認は、履歴だけを 1 回残す。
/// 通知・Webhook・書き戻しの要求は出さず、ステータスも動かさない
#[tokio::test]
async fn commit_link_and_merge_acknowledgement() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let (author, watcher) = (fx.member().await, fx.member().await);
    let login = format!("octo-{}", Uuid::new_v4().simple());
    link_github_login(&fx.app, author.id, &login).await;
    let events = ["status_changed", "pr_merged", "comment_added"];
    fx.settings(&watcher, &events, &events).await;
    let task = fx.task(json!({})).await;
    fx.watch(task, &watcher).await;
    fx.link_issue(task, 1).await;
    fx.take().await;

    let db = &fx.app.state.db;
    let key = projects::Entity::find_by_id(fx.tp.project_id)
        .one(db)
        .await
        .expect("query project")
        .expect("project")
        .key;
    let repo = ForgeRepo {
        host: "github".into(),
        host_url: "https://github.com".into(),
        repo_owner: REPO_OWNER.into(),
        repo_name: REPO_NAME.into(),
    };
    let commits = [ForgeCommit {
        sha: HEAD.into(),
        message: format!("fix: 直す\n\nCloses {key}-1"),
        author_handle: login.clone(),
        author_name: "Octo Cat".into(),
        committed_at: utc("2026-10-01T00:00:00Z"),
        html_url: "https://github.com/acme/backend/commit/60cdd77".into(),
    }];
    let push = || service::forge::commits::apply_push(db, fx.tp.project_id, &repo, &commits);
    push().await.expect("push");
    let commit = entity::forge_commits::Entity::find()
        .filter(entity::forge_commits::Column::ProjectId.eq(fx.tp.project_id))
        .one(db)
        .await
        .expect("query commit")
        .expect("commit")
        .id;
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity_row(
                task,
                Some(author.id),
                "forge_commit_linked",
                json!({
                    "host": "github",
                    "sha": HEAD,
                    "message": "fix: 直す",
                    "author_handle": login,
                    "author_name": "Octo Cat",
                    "html_url": "https://github.com/acme/backend/commit/60cdd77",
                }),
                Some(format!("forge_commit_linked:{commit}:{task}")),
            )],
            ..Default::default()
        }
    );
    push().await.expect("push again");
    assert_eq!(fx.take().await, Effects::default());

    let html_url = "https://github.com/acme/backend/pull/5";
    let pull_request = service::forge::pull_requests::link_manually(
        db,
        fx.tp.project_id,
        &repo,
        5,
        html_url,
        task,
        true,
        fx.owner.id,
    )
    .await
    .expect("link manually");
    let mut row: entity::forge_pull_requests::ActiveModel =
        entity::forge_pull_requests::Entity::find_by_id(pull_request)
            .one(db)
            .await
            .expect("query pull request")
            .expect("pull request")
            .into();
    row.state = Set(entity::forge_pull_requests::PullRequestState::Merged);
    row.update(db).await.expect("mark merged");
    fx.take().await;
    service::forge::merge_effects::acknowledge_merge_effects(
        db,
        fx.tp.project_id,
        pull_request,
        fx.owner.id,
        &[fx.tp.project_id].into(),
    )
    .await
    .expect("acknowledge");
    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity_row(
                task,
                Some(fx.owner.id),
                "forge_merge_effects_acknowledged",
                json!({
                    "host": "github",
                    "number": 5,
                    "html_url": html_url,
                    "pull_request_id": pull_request,
                }),
                Some(format!(
                    "forge_merge_effects_acknowledged:{pull_request}:{task}"
                )),
            )],
            ..Default::default()
        }
    );
    let row = tasks::Entity::find_by_id(task)
        .one(db)
        .await
        .expect("query task")
        .expect("task");
    assert_eq!(row.status_id, fx.todo);
}

/// Issue を取り込み、題を変えて閉じる。履歴の `payload` はどちらも `payload` で、
/// 完了に移っても通知・Webhook・書き戻しの要求は出さない（相手から来た変更なので）
async fn issue_import_and_sync(fx: &Fx, payload: Value) {
    let db = &fx.app.state.db;
    let watcher = fx.member().await;
    fx.settings(&watcher, &["status_changed"], &["status_changed"])
        .await;
    let integration = service::forge::integration::find_for_project(db, fx.tp.project_id)
        .await
        .expect("query integration")
        .expect("integration");
    for (title, closed, updated_at, event_type) in [
        ("題", false, "2026-10-01T00:00:00Z", "github_issue_imported"),
        (
            "変えた題",
            true,
            "2026-10-02T00:00:00Z",
            "github_issue_synced",
        ),
    ] {
        service::github::sync::apply_issue(
            db,
            &integration,
            &service::github::sync::IssueUpdate {
                number: 12,
                content: service::github::sync::SyncedContent {
                    title: title.into(),
                    body: "本文".into(),
                    closed,
                },
                updated_at: utc(updated_at),
            },
        )
        .await
        .expect("apply issue");
        let task = tasks::Entity::find()
            .filter(tasks::Column::ProjectId.eq(fx.tp.project_id))
            .one(db)
            .await
            .expect("query task")
            .expect("task");
        assert_eq!(task.status_id, if closed { fx.done } else { fx.todo });
        assert_eq!(
            fx.take().await,
            Effects {
                activities: vec![activity_row(
                    task.id,
                    None,
                    event_type,
                    payload.clone(),
                    None
                )],
                ..Default::default()
            }
        );
        if !closed {
            fx.watch(task.id, &watcher).await;
        }
    }
}

/// GitHub の Issue の履歴には `host` を付けない
#[tokio::test]
async fn github_issue_import_and_sync() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    issue_import_and_sync(
        &fx,
        json!({ "repo_owner": REPO_OWNER, "repo_name": REPO_NAME, "issue_number": 12 }),
    )
    .await;
}

/// GitHub 以外は `host` を足す
#[tokio::test]
async fn gitlab_issue_import_and_sync() {
    let fx = Fx::new().await;
    crate::common::insert_gitlab_integration(
        &fx.app.state.db,
        fx.tp.project_id,
        "https://gitlab.example.test",
        "group/sub",
        "app",
        7,
        fx.owner.id,
    )
    .await;
    issue_import_and_sync(
        &fx,
        json!({
            "repo_owner": "group/sub",
            "repo_name": "app",
            "issue_number": 12,
            "host": "gitlab",
        }),
    )
    .await;
}

#[tokio::test]
async fn forgejo_issue_import_and_sync() {
    let fx = Fx::new().await;
    crate::common::insert_forgejo_integration(
        &fx.app.state.db,
        fx.tp.project_id,
        "https://forgejo.example.test",
        "acme",
        "app",
        7,
        fx.owner.id,
    )
    .await;
    issue_import_and_sync(
        &fx,
        json!({
            "repo_owner": "acme",
            "repo_name": "app",
            "issue_number": 12,
            "host": "forgejo",
        }),
    )
    .await;
}

/// 書き戻しの要求を立てるのは `Updated` だけ。同じトランザクションの後段が失敗すれば、要求も記録も残らない
#[tokio::test]
async fn only_the_updated_event_requests_a_push() {
    use sea_orm::TransactionTrait;
    use service::events::task::{TaskEvent, TaskEventContext, dispatch};

    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let member = fx.member().await;
    let linked = fx.task(json!({})).await;
    let unlinked = fx.task(json!({ "title": "リンクなし" })).await;
    fx.link_issue(linked, 1).await;
    let db = &fx.app.state.db;
    let ctx = |task_id| TaskEventContext {
        project_id: fx.tp.project_id,
        task_id,
        actor_id: Some(fx.owner.id),
        notify: true,
    };
    let moved = || TaskEvent::StatusChanged {
        from: "Todo".into(),
        to: "In Review".into(),
    };

    // ステータスの変更だけでは立たない（レビュー待ちへの移動で、中身の無い書き戻しを走らせない）
    let dispatched = dispatch(db, &ctx(linked), moved()).await.expect("moved");
    assert!(!dispatched.pending_push);
    let effects = fx.take().await;
    assert_eq!(effects.activities.len(), 1);
    assert!(effects.pending_push.is_empty());

    // リンクの無いタスクは false
    let dispatched = dispatch(db, &ctx(unlinked), TaskEvent::Updated)
        .await
        .expect("updated without a link");
    assert!(!dispatched.pending_push);
    assert!(fx.take().await.pending_push.is_empty());

    // リンクがあれば true。要求が立ち、版が進む（`take` が版を確かめる）。ほかの副作用は無く、ジョブも積まない
    let dispatched = dispatch(db, &ctx(linked), TaskEvent::Updated)
        .await
        .expect("updated");
    assert!(dispatched.pending_push);
    let effects = fx.take().await;
    assert_eq!(effects.pending_push, vec![linked]);
    assert!(effects.activities.is_empty());
    assert!(effects.notifications.is_empty());
    assert!(effects.deliveries.is_empty());
    assert!(effects.push_jobs.is_empty());

    // 後段の失敗（存在しない利用者へのメンション）で、要求も記録も戻る
    let txn = db.begin().await.expect("begin");
    dispatch(&txn, &ctx(linked), moved()).await.expect("moved");
    let dispatched = dispatch(&txn, &ctx(linked), TaskEvent::Updated)
        .await
        .expect("updated");
    assert!(dispatched.pending_push);
    let mentioned = [member.id, Uuid::new_v4()];
    let failed = dispatch(
        &txn,
        &ctx(linked),
        TaskEvent::DescriptionMentioned {
            mentioned: &mentioned,
        },
    )
    .await;
    assert!(failed.is_err(), "外部キー違反で失敗する");
    txn.rollback().await.expect("rollback");
    let effects = fx.take().await;
    assert!(effects.activities.is_empty());
    assert!(effects.notifications.is_empty());
    assert!(effects.pending_push.is_empty());
}

/// 親の変更と一緒に種別を付ける更新（SERIALIZABLE）が、種別の改名の確定を待つと直列化の失敗（40001）になる。
/// やり直して 200 になり、履歴・書き戻しの要求・ジョブは成功した 1 回分だけ残る（修正前は 500 で何も残らない）
#[tokio::test]
async fn a_parent_change_retried_after_a_task_type_rename_records_once() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let bug = project_task_types::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(fx.tp.project_id),
        name: Set("バグ".into()),
        color: Set("#111111".into()),
        position: Set(100),
        created_at: Set(Utc::now().into()),
    }
    .insert(&fx.app.state.db)
    .await
    .expect("insert task type")
    .id;
    let parent = fx.task(json!({ "title": "親" })).await;
    let task = fx.task(json!({})).await;
    fx.link_issue(task, 1).await;

    // 改名は `(project_id, name)` の UNIQUE の列を変えるので、種別の行を `FOR UPDATE` の強さで持つ
    let (holder, pid) = crate::sprints_integration::hold(
        &fx.app,
        "UPDATE project_task_types SET name = '不具合' WHERE id = $1",
        bug,
    )
    .await;
    let url = format!(
        "{}{}",
        fx.app.base_url(),
        fx.path(&format!("/tasks/{task}"))
    );
    let client = fx.app.session_client();
    let update = tokio::spawn(async move {
        client
            .put(url)
            .json(&json!({ "parent_task_id": parent, "task_type_id": bug }))
            .send()
            .await
            .expect("update")
            .status()
    });
    crate::task_update_concurrency_integration::wait_blocked(&fx.app, pid, 1).await;
    holder.commit().await.expect("commit rename");
    assert_eq!(update.await.expect("join"), StatusCode::OK);

    assert_eq!(
        fx.take().await,
        Effects {
            activities: vec![activity(
                task,
                &fx.owner,
                "task_type_changed",
                json!({ "from": null, "to": "不具合" }),
            )],
            notifications: vec![],
            deliveries: vec![],
            pending_push: vec![task],
            push_jobs: vec![task],
        }
    );
}

/// 直列化の失敗が続けば、3 回で諦めて 409 を返し、何も残さない。やり直すのは親を変える更新だけで、
/// ほかの更新は 1 回で返す（今と同じ 500）
#[tokio::test]
async fn a_parent_change_that_keeps_failing_to_serialize_is_a_conflict() {
    let fx = Fx::new().await;
    link_integration(&fx.app, fx.tp.project_id, fx.owner.id).await;
    let parent = fx.task(json!({ "title": "親" })).await;
    let task = fx.task(json!({})).await;
    fx.link_issue(task, 1).await;

    // このタスクの行を書くたびに直列化の失敗かデッドロックを投げ、試した回数をシーケンス（巻き戻らない）で数える
    let db = &fx.app.state.db;
    let fx = &fx;
    let put = |body: Value| async move {
        fx.app
            .put_json_with_session(&fx.path(&format!("/tasks/{task}")), body)
            .await
            .status()
    };
    let attempts = || async {
        db.query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT last_value FROM test_serialize_attempts",
        ))
        .await
        .expect("read sequence")
        .expect("row")
        .try_get::<i64>("", "last_value")
        .expect("last_value")
    };
    // 同じ DB へ繰り返し回しても前の実行の残りに当たらないよう、消してから作る
    let drop = "DROP TRIGGER IF EXISTS test_fail_to_serialize ON tasks; \
                DROP FUNCTION IF EXISTS test_fail_to_serialize(); \
                DROP SEQUENCE IF EXISTS test_serialize_attempts";
    for code in ["40001", "40P01"] {
        db.execute_unprepared(drop).await.expect("drop trigger");
        for sql in [
            "CREATE SEQUENCE test_serialize_attempts".to_string(),
            format!(
                "CREATE FUNCTION test_fail_to_serialize() RETURNS trigger LANGUAGE plpgsql AS $$ \
                 BEGIN PERFORM nextval('test_serialize_attempts'); \
                 RAISE EXCEPTION 'could not serialize' USING ERRCODE = '{code}'; END $$"
            ),
            format!(
                "CREATE TRIGGER test_fail_to_serialize BEFORE UPDATE ON tasks FOR EACH ROW \
                 WHEN (OLD.id = '{task}') EXECUTE FUNCTION test_fail_to_serialize()"
            ),
        ] {
            db.execute_unprepared(&sql).await.expect("install trigger");
        }

        assert_eq!(
            put(json!({ "parent_task_id": parent, "priority": "High" })).await,
            StatusCode::CONFLICT,
            "{code}"
        );
        assert_eq!(attempts().await, 3, "{code}");
        assert_eq!(
            put(json!({ "priority": "High" })).await,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{code}"
        );
        assert_eq!(attempts().await, 4, "{code}");
    }
    db.execute_unprepared(drop).await.expect("drop trigger");
    assert_eq!(fx.take().await, Effects::default());
}

/// ブロック関係の追加も、直列化の失敗が続けば 3 回で諦めて 409 を返し、何も残さない
#[tokio::test]
async fn a_relation_add_that_keeps_failing_to_serialize_is_a_conflict() {
    let fx = Fx::new().await;
    let task = fx.task(json!({})).await;
    let other = fx.task(json!({ "title": "相手" })).await;

    // 関係の行を書くたびに直列化の失敗かデッドロックを投げ、試した回数をシーケンス（巻き戻らない）で数える
    let db = &fx.app.state.db;
    let attempts = || async {
        db.query_one_raw(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT last_value FROM test_relation_attempts",
        ))
        .await
        .expect("read sequence")
        .expect("row")
        .try_get::<i64>("", "last_value")
        .expect("last_value")
    };
    let drop = "DROP TRIGGER IF EXISTS test_fail_to_serialize ON task_relations; \
                DROP FUNCTION IF EXISTS test_fail_relation(); \
                DROP SEQUENCE IF EXISTS test_relation_attempts";
    for code in ["40001", "40P01"] {
        db.execute_unprepared(drop).await.expect("drop trigger");
        for sql in [
            "CREATE SEQUENCE test_relation_attempts".to_string(),
            format!(
                "CREATE FUNCTION test_fail_relation() RETURNS trigger LANGUAGE plpgsql AS $$ \
                 BEGIN PERFORM nextval('test_relation_attempts'); \
                 RAISE EXCEPTION 'could not serialize' USING ERRCODE = '{code}'; END $$"
            ),
            format!(
                "CREATE TRIGGER test_fail_to_serialize BEFORE INSERT ON task_relations FOR EACH ROW \
                 WHEN (NEW.blocker_task_id = '{task}') EXECUTE FUNCTION test_fail_relation()"
            ),
        ] {
            db.execute_unprepared(&sql).await.expect("install trigger");
        }

        fx.post(
            &format!("/tasks/{task}/relations"),
            json!({ "type": "blocks", "target_task_id": other }),
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(attempts().await, 3, "{code}");
    }
    db.execute_unprepared(drop).await.expect("drop trigger");
    assert_eq!(fx.take().await, Effects::default());
}
