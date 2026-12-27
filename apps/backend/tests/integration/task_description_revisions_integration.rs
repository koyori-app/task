//! タスクの説明文の変更履歴（版）。記録・一覧・取得・削除の経路と認可。

use axum::http::StatusCode;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::{
    TestApp, TestTenantProject, TestUser, create_status, ensure_tenant_member_for_project,
    execute_sql,
};
use entity::{
    audit_logs, project_members, scopes::Scope, task_activities, task_description_revisions,
    tenant_members,
};

const RW: [Scope; 2] = [Scope::ReadTask, Scope::WriteTask];

struct Fx {
    app: TestApp,
    tp: TestTenantProject,
    owner: TestUser,
    owner_pat: String,
    status_id: Uuid,
}

impl Fx {
    async fn new() -> Self {
        let mut app = TestApp::new().await;
        let owner = app.insert_user(false, false).await;
        app.login_session_no_content(&owner.email, &owner.password)
            .await;
        let tp = app.insert_tenant_project(owner.id).await;
        let status_id = create_status(&app, &tp, "Todo", false).await;
        let owner_pat = app
            .insert_pat(owner.id, tp.tenant_id, RW.to_vec(), None)
            .await;
        Self {
            app,
            tp,
            owner,
            owner_pat,
            status_id,
        }
    }

    fn tasks_path(&self) -> String {
        format!(
            "/v1/tenants/{}/projects/{}/tasks",
            self.tp.tenant_id, self.tp.project_id
        )
    }

    fn revisions_path(&self, task: &str) -> String {
        format!("{}/{task}/description-revisions", self.tasks_path())
    }

    async fn create_task(&self, description: Option<&str>) -> String {
        let res = self
            .app
            .post_json_with_bearer(
                &self.tasks_path(),
                json!({ "title": "履歴", "status_id": self.status_id, "description": description }),
                &self.owner_pat,
            )
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        res.json::<Value>().await.unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// テナントのメンバー（`role` は テナントロール）を足し、その人の PAT を返す
    async fn member(&self, scopes: &[Scope]) -> (TestUser, String) {
        let user = self.app.insert_user(false, false).await;
        ensure_tenant_member_for_project(&self.app.state.db, self.tp.project_id, user.id).await;
        let pat = self
            .app
            .insert_pat(user.id, self.tp.tenant_id, scopes.to_vec(), None)
            .await;
        (user, pat)
    }

    async fn tenant_admin(&self) -> (TestUser, String) {
        let (user, pat) = self.member(&RW).await;
        let row = tenant_members::Entity::find()
            .filter(tenant_members::Column::TenantId.eq(self.tp.tenant_id))
            .filter(tenant_members::Column::UserId.eq(user.id))
            .one(&self.app.state.db)
            .await
            .unwrap()
            .unwrap();
        let mut active: tenant_members::ActiveModel = row.into();
        active.role = Set(tenant_members::TenantRole::Admin);
        active.update(&self.app.state.db).await.unwrap();
        (user, pat)
    }

    async fn project_admin(&self) -> (TestUser, String) {
        let (user, pat) = self.member(&RW).await;
        project_members::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(self.tp.project_id),
            user_id: Set(user.id),
            role: Set(project_members::ProjectRole::Admin),
        }
        .insert(&self.app.state.db)
        .await
        .unwrap();
        (user, pat)
    }

    async fn put(&self, pat: &str, task: &str, body: Value) -> StatusCode {
        self.app
            .put_json_with_bearer(&format!("{}/{task}", self.tasks_path()), body, pat)
            .await
            .status()
    }

    async fn edit(&self, pat: &str, task: &str, description: &str) {
        assert_eq!(
            self.put(pat, task, json!({ "description": description }))
                .await,
            StatusCode::OK
        );
    }

    async fn list_as(&self, pat: &str, task: &str) -> (StatusCode, Value) {
        let res = self
            .app
            .get_with_bearer(&self.revisions_path(task), pat)
            .await;
        let status = res.status();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    async fn list(&self, task: &str) -> Vec<Value> {
        let (status, body) = self.list_as(&self.owner_pat, task).await;
        assert_eq!(status, StatusCode::OK);
        body["revisions"].as_array().unwrap().clone()
    }

    async fn get_as(&self, pat: &str, task: &str, revision: &str) -> (StatusCode, Value) {
        let res = self
            .app
            .get_with_bearer(&format!("{}/{revision}", self.revisions_path(task)), pat)
            .await;
        let status = res.status();
        (status, res.json().await.unwrap_or(Value::Null))
    }

    async fn body(&self, task: &str, revision: &Value) -> String {
        let (status, body) = self
            .get_as(&self.owner_pat, task, revision["id"].as_str().unwrap())
            .await;
        assert_eq!(status, StatusCode::OK);
        body["body"].as_str().unwrap().to_string()
    }

    async fn bodies(&self, task: &str) -> Vec<String> {
        let mut out = Vec::new();
        for revision in self.list(task).await {
            out.push(self.body(task, &revision).await);
        }
        out
    }

    async fn delete(&self, pat: &str, task: &str, revision: &str) -> StatusCode {
        self.app
            .client()
            .delete(format!(
                "{}{}/{revision}",
                self.app.base_url(),
                self.revisions_path(task)
            ))
            .bearer_auth(pat)
            .send()
            .await
            .unwrap()
            .status()
    }

    /// (削除の活動の件数, 削除の監査ログの件数)
    async fn trail(&self, task: &str) -> (u64, u64) {
        let task_id: Uuid = task.parse().unwrap();
        let activities = task_activities::Entity::find()
            .filter(task_activities::Column::TaskId.eq(task_id))
            .filter(task_activities::Column::EventType.eq("description_revision_deleted"))
            .count(&self.app.state.db)
            .await
            .unwrap();
        let audits = audit_logs::Entity::find()
            .filter(audit_logs::Column::TenantId.eq(self.tp.tenant_id))
            .filter(audit_logs::Column::Action.eq("task.description_revision.delete"))
            .count(&self.app.state.db)
            .await
            .unwrap();
        (activities, audits)
    }
}

fn id(revision: &Value) -> &str {
    revision["id"].as_str().unwrap()
}

#[tokio::test]
async fn description_edits_are_kept_as_revisions() {
    let fx = Fx::new().await;
    let task = fx.create_task(Some("A")).await;
    assert!(fx.list(&task).await.is_empty(), "作成だけでは版を残さない");

    // A → B: 書き換え前の A（編集者なし）を補ってから B を残す
    fx.edit(&fx.owner_pat, &task, "B").await;
    let revisions = fx.list(&task).await;
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[0]["editor"]["id"], fx.owner.id.to_string());
    assert!(revisions[1]["editor"].is_null());
    assert_eq!(fx.bodies(&task).await, ["B", "A"]);

    // 消しても、消す前の本文を版から取り出せる
    assert_eq!(
        fx.put(&fx.owner_pat, &task, json!({ "clear_description": true }))
            .await,
        StatusCode::OK
    );
    assert_eq!(fx.bodies(&task).await, ["", "B", "A"]);

    // 題だけの更新・同じ内容の再送では増えない（NULL と空文字も同じ）
    fx.edit(&fx.owner_pat, &task, "C").await;
    assert_eq!(
        fx.put(&fx.owner_pat, &task, json!({ "title": "題だけ" }))
            .await,
        StatusCode::OK
    );
    fx.edit(&fx.owner_pat, &task, "C").await;
    assert_eq!(fx.list(&task).await.len(), 4);

    // 失敗した更新では版も残らない
    assert_ne!(
        fx.put(
            &fx.owner_pat,
            &task,
            json!({ "description": "D", "status_id": Uuid::new_v4() })
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(fx.bodies(&task).await, ["C", "", "B", "A"]);

    // 版を残さない経路で書き換わった内容は、次の編集の前に補う
    execute_sql(
        &fx.app.state.db,
        "UPDATE tasks SET description = 'X' WHERE id = $1",
        vec![task.parse::<Uuid>().unwrap().into()],
    )
    .await;
    fx.edit(&fx.owner_pat, &task, "E").await;
    let revisions = fx.list(&task).await;
    assert!(revisions[1]["editor"].is_null());
    assert_eq!(fx.bodies(&task).await[..3], ["E", "X", "C"]);

    // 説明の無いタスクに初めて書く: 空文字の版と書いた版
    let empty = fx.create_task(None).await;
    fx.edit(&fx.owner_pat, &empty, "first").await;
    assert_eq!(fx.bodies(&empty).await, ["first", ""]);

    fx.app.cleanup_user(fx.owner.id).await;
}

#[tokio::test]
async fn revisions_are_capped_at_one_hundred() {
    let fx = Fx::new().await;
    let task = fx.create_task(Some("v0")).await;
    let task_id: Uuid = task.parse().unwrap();
    // 補完の 1 件と合わせて 103 件ぶん書く
    for i in 1..=102 {
        let before = format!("v{}", i - 1);
        let after = format!("v{i}");
        backend::utils::task_description_revisions::record(
            &fx.app.state.db,
            task_id,
            Some(&before),
            chrono::Utc::now().into(),
            Some(&after),
            Some(fx.owner.id),
        )
        .await
        .unwrap();
    }
    let revisions = fx.list(&task).await;
    assert_eq!(revisions.len(), 100);
    assert_eq!(fx.body(&task, &revisions[0]).await, "v102");
    assert_eq!(
        fx.body(&task, &revisions[99]).await,
        "v3",
        "v0〜v2 が消える"
    );
    let stored = task_description_revisions::Entity::find()
        .filter(task_description_revisions::Column::TaskId.eq(task_id))
        .count(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(stored, 100);

    // 版を消して 99 件になった後の編集で 100 件に戻り、それ以上は消さない
    assert_eq!(
        fx.delete(&fx.owner_pat, &task, id(&revisions[50])).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(fx.list(&task).await.len(), 99);
    execute_sql(
        &fx.app.state.db,
        "UPDATE tasks SET description = 'v102' WHERE id = $1",
        vec![task_id.into()],
    )
    .await;
    fx.edit(&fx.owner_pat, &task, "v103").await;
    let revisions = fx.list(&task).await;
    assert_eq!(revisions.len(), 100);
    assert_eq!(fx.body(&task, &revisions[99]).await, "v3");

    fx.app.cleanup_user(fx.owner.id).await;
}

#[tokio::test]
async fn reading_revisions_follows_task_access() {
    let fx = Fx::new().await;
    let task = fx.create_task(Some("A")).await;
    fx.edit(&fx.owner_pat, &task, "B").await;
    let other = fx.create_task(Some("O")).await;
    fx.edit(&fx.owner_pat, &other, "P").await;
    let revision = fx.list(&task).await[0].clone();
    let foreign = fx.list(&other).await[0].clone();

    let (member, member_pat) = fx.member(&RW).await;
    assert_eq!(fx.list_as(&member_pat, &task).await.0, StatusCode::OK);
    assert_eq!(
        fx.get_as(&member_pat, &task, id(&revision)).await.0,
        StatusCode::OK
    );

    let (no_read, no_read_pat) = fx.member(&[Scope::WriteProject]).await;
    assert_eq!(
        fx.list_as(&no_read_pat, &task).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.get_as(&no_read_pat, &task, id(&revision)).await.0,
        StatusCode::FORBIDDEN
    );

    let outsider = fx.app.insert_user(false, false).await;
    let outsider_pat = fx
        .app
        .insert_pat(outsider.id, fx.tp.tenant_id, RW.to_vec(), None)
        .await;
    assert_eq!(
        fx.list_as(&outsider_pat, &task).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.get_as(&outsider_pat, &task, id(&revision)).await.0,
        StatusCode::FORBIDDEN
    );

    // 別のタスクの版・存在しない版は 404
    assert_eq!(
        fx.get_as(&member_pat, &task, id(&foreign)).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fx.get_as(&member_pat, &task, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    for user in [&member, &no_read, &outsider] {
        fx.app.cleanup_user(user.id).await;
    }
    fx.app.cleanup_user(fx.owner.id).await;
}

#[tokio::test]
async fn editor_deletes_own_revision_with_trail() {
    let fx = Fx::new().await;
    let task = fx.create_task(None).await;
    let (x, x_pat) = fx.member(&RW).await;
    fx.edit(&x_pat, &task, "secret-A").await;
    fx.edit(&x_pat, &task, "secret-B").await;
    fx.edit(&x_pat, &task, "C").await;
    let revisions = fx.list(&task).await;
    // C, secret-B, secret-A, ""（補完）
    assert_eq!(fx.bodies(&task).await, ["C", "secret-B", "secret-A", ""]);
    let b = revisions[1].clone();

    assert_eq!(
        fx.delete(&x_pat, &task, id(&b)).await,
        StatusCode::NO_CONTENT
    );
    assert!(fx.list(&task).await.iter().all(|r| r["id"] != b["id"]));
    assert_eq!(
        fx.get_as(&x_pat, &task, id(&b)).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fx.delete(&x_pat, &task, id(&b)).await,
        StatusCode::NOT_FOUND
    );

    let activities = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(task.parse::<Uuid>().unwrap()))
        .filter(task_activities::Column::EventType.eq("description_revision_deleted"))
        .all(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(activities.len(), 1);
    assert_eq!(activities[0].user_id, Some(x.id));
    assert_eq!(activities[0].payload["revision_id"], b["id"]);
    assert_eq!(
        activities[0].payload["revision_editor_id"],
        x.id.to_string()
    );
    assert!(!activities[0].payload.to_string().contains("secret"));

    let audits = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("task.description_revision.delete"))
        .filter(audit_logs::Column::ResourceId.eq(id(&b)))
        .all(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].actor_id, Some(x.id));
    assert_eq!(audits[0].tenant_id, Some(fx.tp.tenant_id));
    assert_eq!(audits[0].resource_type, "task_description_revision");
    let metadata = audits[0].metadata.clone().unwrap();
    assert_eq!(metadata["task_id"], task);
    assert_eq!(metadata["project_id"], fx.tp.project_id.to_string());
    assert!(!metadata.to_string().contains("secret"));

    // 消した本文は次の編集で補完されない
    let a = fx.list(&task).await[1].clone();
    assert_eq!(
        fx.delete(&x_pat, &task, id(&a)).await,
        StatusCode::NO_CONTENT
    );
    fx.edit(&x_pat, &task, "D").await;
    let bodies = fx.bodies(&task).await;
    assert_eq!(bodies, ["D", "C", ""]);

    fx.app.cleanup_user(x.id).await;
    fx.app.cleanup_user(fx.owner.id).await;
}

#[tokio::test]
async fn deleting_revision_records_full_audit_row() {
    let fx = Fx::new().await;
    let task = fx.create_task(None).await;
    let (x, x_pat) = fx.member(&RW).await;
    fx.edit(&x_pat, &task, "A").await;
    fx.edit(&x_pat, &task, "B").await;
    let revision_id: Uuid = id(&fx.list(&task).await[1]).parse().unwrap();
    let revision = task_description_revisions::Entity::find_by_id(revision_id)
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap();

    let status = fx
        .app
        .client()
        .delete(format!(
            "{}{}/{revision_id}",
            fx.app.base_url(),
            fx.revisions_path(&task)
        ))
        .bearer_auth(&x_pat)
        .header("x-forwarded-for", "203.0.113.42")
        .header(axum::http::header::USER_AGENT, "RevisionAuditTest/1.0")
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::NO_CONTENT);

    let audits = audit_logs::Entity::find()
        .filter(audit_logs::Column::Action.eq("task.description_revision.delete"))
        .filter(audit_logs::Column::ResourceId.eq(revision_id.to_string()))
        .all(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(audits.len(), 1);
    let audit = &audits[0];
    assert_eq!(audit.actor_id, Some(x.id));
    assert_eq!(audit.actor_type, audit_logs::ActorType::User);
    assert_eq!(audit.resource_type, "task_description_revision");
    assert_eq!(audit.resource_id, revision_id.to_string());
    assert_eq!(audit.tenant_id, Some(fx.tp.tenant_id));
    assert_eq!(audit.ip_address.as_deref(), Some("203.0.113.42"));
    assert_eq!(audit.user_agent.as_deref(), Some("RevisionAuditTest/1.0"));
    assert_eq!(
        audit.metadata,
        Some(json!({
            "tenant_id": fx.tp.tenant_id,
            "task_id": task,
            "project_id": fx.tp.project_id,
            "revision_created_at": revision.created_at,
            "revision_editor_id": x.id,
        }))
    );

    fx.app.cleanup_user(x.id).await;
    fx.app.cleanup_user(fx.owner.id).await;
}

#[tokio::test]
async fn deleting_revisions_requires_editor_or_project_admin() {
    let fx = Fx::new().await;
    let task = fx.create_task(Some("seed")).await;
    let (x, x_pat) = fx.member(&RW).await;
    let (y, y_pat) = fx.member(&RW).await;
    let (tenant_admin, tenant_admin_pat) = fx.tenant_admin().await;
    let (project_admin, project_admin_pat) = fx.project_admin().await;
    let (no_write, no_write_pat) = fx.member(&[Scope::ReadTask]).await;
    let outsider = fx.app.insert_user(false, false).await;
    let outsider_pat = fx
        .app
        .insert_pat(outsider.id, fx.tp.tenant_id, RW.to_vec(), None)
        .await;

    for i in 0..6 {
        fx.edit(&x_pat, &task, &format!("x{i}")).await;
    }
    fx.edit(&y_pat, &task, "y").await;
    fx.edit(&x_pat, &task, "latest").await;
    // latest(x), y(y), x5..x0(x), seed(null)
    let revisions = fx.list(&task).await;
    assert_eq!(revisions.len(), 9);
    let seed = revisions[8].clone();
    assert!(seed["editor"].is_null());

    // can_delete: 最新は誰にも false。自分の版と、管理できる人は true
    let can = |body: &Value| -> Vec<bool> {
        body["revisions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["can_delete"].as_bool().unwrap())
            .collect()
    };
    let x_view = can(&fx.list_as(&x_pat, &task).await.1);
    assert_eq!(
        x_view,
        [false, false, true, true, true, true, true, true, false]
    );
    let y_view = can(&fx.list_as(&y_pat, &task).await.1);
    assert_eq!(
        y_view,
        [false, true, false, false, false, false, false, false, false]
    );
    for pat in [&fx.owner_pat, &tenant_admin_pat, &project_admin_pat] {
        let view = can(&fx.list_as(pat, &task).await.1);
        assert_eq!(
            view,
            [false, true, true, true, true, true, true, true, true]
        );
    }

    // 拒否: 他人の版・編集者なしの版・write:task なし・テナント外。版も記録も残らない
    let x_rev = id(&revisions[2]);
    for (pat, rev) in [
        (&y_pat, x_rev),
        (&y_pat, id(&seed)),
        (&no_write_pat, x_rev),
        (&outsider_pat, x_rev),
    ] {
        assert_eq!(fx.delete(pat, &task, rev).await, StatusCode::FORBIDDEN);
    }
    // 403 が 409 より先: 権限の無い人が他人の最新の版を指定
    assert_eq!(
        fx.delete(&y_pat, &task, id(&revisions[0])).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(fx.list(&task).await.len(), 9);
    assert_eq!(fx.trail(&task).await, (0, 0));

    // 対照: 同じ y でも自分の版なら消せる
    assert_eq!(
        fx.delete(&y_pat, &task, id(&revisions[1])).await,
        StatusCode::NO_CONTENT
    );
    // 管理できる人は他人の版と編集者なしの版を消せる
    assert_eq!(
        fx.delete(&fx.owner_pat, &task, id(&revisions[2])).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fx.delete(&tenant_admin_pat, &task, id(&revisions[3])).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fx.delete(&project_admin_pat, &task, id(&revisions[4]))
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        fx.delete(&project_admin_pat, &task, id(&seed)).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(fx.list(&task).await.len(), 4);
    assert_eq!(fx.trail(&task).await, (5, 5));

    for user in [&x, &y, &tenant_admin, &project_admin, &no_write, &outsider] {
        fx.app.cleanup_user(user.id).await;
    }
    fx.app.cleanup_user(fx.owner.id).await;
}

#[tokio::test]
async fn latest_revision_cannot_be_deleted() {
    let fx = Fx::new().await;
    let task = fx.create_task(Some("A")).await;
    let other = fx.create_task(Some("O")).await;
    fx.edit(&fx.owner_pat, &other, "P").await;
    let foreign = fx.list(&other).await[1].clone();
    let (x, x_pat) = fx.member(&RW).await;
    fx.edit(&x_pat, &task, "B").await;
    let latest = fx.list(&task).await[0].clone();

    // 編集者本人でも、管理できる人でも 409。行も記録も残らない
    assert_eq!(
        fx.delete(&x_pat, &task, id(&latest)).await,
        StatusCode::CONFLICT
    );
    let res = fx
        .app
        .client()
        .delete(format!(
            "{}{}/{}",
            fx.app.base_url(),
            fx.revisions_path(&task),
            id(&latest)
        ))
        .bearer_auth(&fx.owner_pat)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["message"], "現在の説明と同じ最新の版は削除できません");
    assert_eq!(fx.list(&task).await.len(), 2);
    assert_eq!(fx.trail(&task).await, (0, 0));

    // 版が 1 件だけでも 409
    let single = fx.create_task(None).await;
    execute_sql(
        &fx.app.state.db,
        "INSERT INTO task_description_revisions (id, task_id, body, editor_id, created_at)
         VALUES ($1, $2, '', NULL, now())",
        vec![
            Uuid::new_v4().into(),
            single.parse::<Uuid>().unwrap().into(),
        ],
    )
    .await;
    let only = fx.list(&single).await;
    assert_eq!(only.len(), 1);
    assert_eq!(
        fx.delete(&fx.owner_pat, &single, id(&only[0])).await,
        StatusCode::CONFLICT
    );

    // 次の編集で最新でなくなれば消せる
    fx.edit(&x_pat, &task, "C").await;
    assert_eq!(
        fx.delete(&x_pat, &task, id(&latest)).await,
        StatusCode::NO_CONTENT
    );

    // 別のタスクの版・存在しない版は 404
    assert_eq!(
        fx.delete(&fx.owner_pat, &task, id(&foreign)).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fx.delete(&fx.owner_pat, &task, &Uuid::new_v4().to_string())
            .await,
        StatusCode::NOT_FOUND
    );

    fx.app.cleanup_user(x.id).await;
    fx.app.cleanup_user(fx.owner.id).await;
}
