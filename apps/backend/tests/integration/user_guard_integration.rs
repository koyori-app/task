//! 停止・強制削除と重なった後追いの書き込み（`service::user_guard`）の統合テスト。
//!
//! テストが別の接続で行を持って管理者の操作を途中で止め、その間に、認証を通った後の書き込みを投げる。

use std::future::Future;

use entity::tenant_members::TenantRole;
use entity::{
    labels, personal_tokens, project_statuses, recovery_codes, task_assignees, tasks,
    tenant_invitations, tenant_members, totp_credentials, users,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend,
    DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter, Statement, TransactionTrait,
};
use serde_json::json;
use service::audit::AuditOrigin;
use service::auth::AuthError;
use service::error::AppError;
use service::oauth::OAuthError;
use service::tasks::CreateTaskContext;
use service::{admin_users, password_reset, two_factor};
use uuid::Uuid;

use crate::common::{
    TestApp, TestTenantProject, TestUser, current_totp_code, insert_status, secret_from_otpauth_uri,
};
use crate::task_update_concurrency_integration::wait_blocked;

struct Fixture {
    app: TestApp,
    admin: TestUser,
    target: TestUser,
    /// テナントのオーナー。[`setup_owned_by_target`] では対象と同じ人
    owner_id: Uuid,
    tp: TestTenantProject,
    status_id: Uuid,
}

/// 対象はテナントに所属していない。
async fn setup() -> Fixture {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let target = app.insert_user(false, false).await;
    build(app, target, owner.id).await
}

/// 対象はテナントのオーナー。強制削除の後も所属が残るので、プロジェクトの判定は通る。
async fn setup_owned_by_target() -> Fixture {
    let app = TestApp::new().await;
    let target = app.insert_user(false, false).await;
    let owner_id = target.id;
    build(app, target, owner_id).await
}

async fn build(app: TestApp, target: TestUser, owner_id: Uuid) -> Fixture {
    let admin = app.insert_user(true, false).await;
    let tp = app.insert_tenant_project(owner_id).await;
    let status_id = Uuid::new_v4();
    insert_status(
        &app.state.db,
        status_id,
        tp.project_id,
        "Todo",
        "#336699",
        0,
        project_statuses::StatusCategory::Todo,
        true,
        false,
    )
    .await
    .expect("insert status");
    Fixture {
        app,
        admin,
        target,
        owner_id,
        tp,
        status_id,
    }
}

impl Fixture {
    async fn target_row(&self) -> users::Model {
        users::Entity::find_by_id(self.target.id)
            .one(&self.app.state.db)
            .await
            .expect("load target")
            .expect("target row")
    }

    async fn create_task(
        &self,
        actor_id: Uuid,
        assignees: &[Uuid],
    ) -> Result<tasks::Model, AppError> {
        let assignees: Vec<_> = assignees
            .iter()
            .map(|id| json!({ "user_id": id, "role": "assignee" }))
            .collect();
        let ctx = CreateTaskContext {
            tenant_id: self.tp.tenant_id,
            project_id: self.tp.project_id,
            actor_id,
            created_via: tasks::TaskCreatedVia::User,
        };
        let payload = serde_json::from_value(
            json!({ "title": "task", "status_id": self.status_id, "assignees": assignees }),
        )
        .expect("payload");
        service::tasks::create_task(&self.app.state.db, &ctx, payload).await
    }

    async fn create_pat(
        &self,
        project_ids: Option<&[Uuid]>,
    ) -> Result<personal_tokens::Model, AppError> {
        let value = Uuid::new_v4().to_string();
        service::personal_tokens::create(
            &self.app.state.db,
            self.target.id,
            "late".into(),
            &value,
            value.clone(),
            None,
            serde_json::from_value(json!(["api"])).expect("scopes"),
            &[self.tp.tenant_id],
            project_ids,
        )
        .await
        .map(|(model, _)| model)
    }

    async fn active_pats(&self) -> u64 {
        personal_tokens::Entity::find()
            .filter(personal_tokens::Column::UserId.eq(self.target.id))
            .filter(personal_tokens::Column::Revoked.eq(false))
            .count(&self.app.state.db)
            .await
            .expect("count PATs")
    }

    async fn memberships(&self) -> u64 {
        tenant_members::Entity::find()
            .filter(tenant_members::Column::UserId.eq(self.target.id))
            .count(&self.app.state.db)
            .await
            .expect("count memberships")
    }

    async fn assignments(&self) -> u64 {
        task_assignees::Entity::find()
            .filter(task_assignees::Column::UserId.eq(self.target.id))
            .count(&self.app.state.db)
            .await
            .expect("count assignments")
    }

    async fn unused_recovery_codes(&self) -> u64 {
        recovery_codes::Entity::find()
            .filter(recovery_codes::Column::UserId.eq(self.target.id))
            .count(&self.app.state.db)
            .await
            .expect("count recovery codes")
    }

    async fn invite_target(&self) -> tenant_invitations::Model {
        let now = chrono::Utc::now();
        tenant_invitations::ActiveModel {
            id: Set(Uuid::new_v4()),
            tenant_id: Set(self.tp.tenant_id),
            email: Set(self.target.email.clone()),
            role: Set(TenantRole::Member),
            generation: Set(1),
            invited_by: Set(self.owner_id),
            expires_at: Set((now + chrono::Duration::days(1)).into()),
            created_at: Set(now.into()),
        }
        .insert(&self.app.state.db)
        .await
        .expect("insert invitation")
    }

    /// 2FA の登録を始め、今のコードを返す。
    async fn start_totp(&self) -> String {
        let settings = &self.app.state.settings;
        let setup = two_factor::start_totp_setup(&self.app.state.db, settings, self.target.id)
            .await
            .expect("start totp setup");
        let secret = secret_from_otpauth_uri(&setup.otpauth_uri);
        current_totp_code(&secret, &settings.totp_issuer, &self.target.email)
    }

    async fn complete_totp(&self, code: &str) -> Result<Vec<String>, AuthError> {
        let state = &self.app.state;
        two_factor::complete_totp_setup(
            &state.db,
            &state.redis_client,
            &state.settings,
            self.target.id,
            code,
        )
        .await
    }

    async fn suspend(&self) -> Result<(), AppError> {
        let db = &self.app.state.db;
        admin_users::update_user(db, self.admin.id, self.target.id, None, Some(true))
            .await
            .map(|_| ())
    }

    async fn delete(&self) -> Result<(), AppError> {
        admin_users::delete_user(&self.app.state.db, self.admin.id, self.target.id)
            .await
            .map(|_| ())
    }

    /// `sql` の行を持ったトランザクションと、その接続の pid。
    async fn hold(&self, sql: &str, id: Uuid) -> (DatabaseTransaction, i32) {
        let txn = self.app.state.db.begin().await.expect("begin blocker");
        let row = txn
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                sql,
                [id.into()],
            ))
            .await
            .expect("lock row")
            .expect("row to lock");
        (txn, row.try_get("", "pid").expect("pid"))
    }

    /// `task_id` の活動を記録する文を、返すトランザクションが終わるまで止める（記録の前のトリガーが
    /// 勧告ロックを待つ）。トリガーは [`Self::release_activities`] で消す。
    async fn hold_activities(&self, task_id: Uuid) -> (DatabaseTransaction, i32) {
        self.hold_inserts("task_activities", task_id).await
    }

    async fn release_activities(&self, task_id: Uuid) {
        self.release_inserts("task_activities", task_id).await;
    }

    /// `table` へ `task_id` の行を足す文を、返すトランザクションが終わるまで止める（挿入の前のトリガーが
    /// 勧告ロックを待つので、外部キーの検査より前で止まる）。トリガーは [`Self::release_inserts`] で消す。
    async fn hold_inserts(&self, table: &str, task_id: Uuid) -> (DatabaseTransaction, i32) {
        let name = format!("hold_{table}_{}", task_id.simple());
        self.app
            .state
            .db
            .execute_unprepared(&format!(
                "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN PERFORM pg_advisory_xact_lock_shared(hashtext('{task_id}')); RETURN NEW; END $$;
                 CREATE TRIGGER {name} BEFORE INSERT ON {table} FOR EACH ROW
                 WHEN (NEW.task_id = '{task_id}'::uuid) EXECUTE FUNCTION {name}();"
            ))
            .await
            .expect("create trigger");
        self.hold(
            "SELECT pg_backend_pid() AS pid FROM (SELECT pg_advisory_xact_lock(hashtext($1::text))) l",
            task_id,
        )
        .await
    }

    async fn release_inserts(&self, table: &str, task_id: Uuid) {
        let name = format!("hold_{table}_{}", task_id.simple());
        self.app
            .state
            .db
            .execute_unprepared(&format!(
                "DROP TRIGGER {name} ON {table}; DROP FUNCTION {name}();"
            ))
            .await
            .expect("drop trigger");
    }

    /// `first` が持ち主の行で止まってから `second` を投げ、両方が待った後に行を放す。
    async fn race<A, B>(
        &self,
        (blocker, pid): (DatabaseTransaction, i32),
        first: impl Future<Output = A>,
        second: impl Future<Output = B>,
    ) -> (A, B) {
        let (first, second, ()) = tokio::join!(
            first,
            async {
                wait_blocked(&self.app, pid, 1).await;
                second.await
            },
            async {
                wait_blocked(&self.app, pid, 2).await;
                blocker.commit().await.expect("release blocker");
            },
        );
        (first, second)
    }

    /// 強制削除が対象の行を取った後に、`write` を投げる。
    async fn race_after_delete<T>(&self, write: impl Future<Output = T>) -> T {
        let task = self
            .create_task(self.target.id, &[])
            .await
            .expect("blocker task");
        let held = self
            .hold(
                "SELECT pg_backend_pid() AS pid FROM tasks WHERE id = $1 FOR UPDATE",
                task.id,
            )
            .await;
        let (deleted, written) = self.race(held, self.delete(), write).await;
        deleted.expect("delete user");
        written
    }

    /// 停止が対象の行を取った後に、`write` を投げる。
    async fn race_after_suspend<T>(&self, write: impl Future<Output = T>) -> T {
        let pat = self.create_pat(None).await.expect("blocker PAT");
        let held = self
            .hold(
                "SELECT pg_backend_pid() AS pid FROM personal_tokens WHERE id = $1 FOR UPDATE",
                pat.id,
            )
            .await;
        let (suspended, written) = self.race(held, self.suspend(), write).await;
        suspended.expect("suspend user");
        written
    }
}

fn origin() -> AuditOrigin {
    AuditOrigin {
        ip_address: None,
        user_agent: None,
    }
}

#[tokio::test]
async fn pat_is_not_issued_after_suspension() {
    let f = setup().await;
    let result = f.race_after_suspend(f.create_pat(None)).await;
    assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
    assert_eq!(f.active_pats().await, 0);
}

#[tokio::test]
async fn pat_is_not_issued_after_deletion() {
    let f = setup().await;
    let result = f.race_after_delete(f.create_pat(None)).await;
    assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
    assert_eq!(f.active_pats().await, 0);
}

/// 書き込みが先に利用者の行を取ったときは、停止が待ち、新しい PAT も失効させる。
#[tokio::test]
async fn suspension_revokes_a_pat_issued_first() {
    let f = setup().await;
    let held = f
        .hold(
            "SELECT pg_backend_pid() AS pid FROM projects WHERE id = $1 FOR UPDATE",
            f.tp.project_id,
        )
        .await;
    let projects = [f.tp.project_id];
    let (created, suspended) = f
        .race(held, f.create_pat(Some(&projects)), f.suspend())
        .await;
    created.expect("create PAT");
    suspended.expect("suspend user");
    assert_eq!(f.active_pats().await, 0);
}

#[tokio::test]
async fn totp_setup_is_not_started_after_deletion() {
    let f = setup().await;
    let state = &f.app.state;
    let result = f
        .race_after_delete(two_factor::start_totp_setup(
            &state.db,
            &state.settings,
            f.target.id,
        ))
        .await;
    assert!(matches!(result, Err(AuthError::Suspended)));
    let rows = totp_credentials::Entity::find_by_id(f.target.id)
        .count(&state.db)
        .await
        .expect("count totp credentials");
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn totp_setup_is_not_completed_after_deletion() {
    let f = setup().await;
    let code = f.start_totp().await;
    let result = f.race_after_delete(f.complete_totp(&code)).await;
    assert!(matches!(result, Err(AuthError::Suspended)), "{result:?}");
    assert!(!f.target_row().await.totp_enabled);
    assert_eq!(f.unused_recovery_codes().await, 0);
}

#[tokio::test]
async fn recovery_codes_are_not_regenerated_after_deletion() {
    let f = setup().await;
    let state = &f.app.state;
    let code = f.start_totp().await;
    f.complete_totp(&code).await.expect("enable totp");
    // 登録で使った時間枠のコードを、もう一度使えるようにする
    totp_credentials::ActiveModel {
        user_id: Set(f.target.id),
        last_used_step: Set(None),
        ..Default::default()
    }
    .update(&state.db)
    .await
    .expect("reset last used step");
    let result = f
        .race_after_delete(two_factor::regenerate_recovery_codes(
            &state.db,
            &state.redis_client,
            &state.settings,
            f.target.id,
            &code,
        ))
        .await;
    assert!(matches!(result, Err(AuthError::Suspended)), "{result:?}");
    assert_eq!(f.unused_recovery_codes().await, 0);
}

#[tokio::test]
async fn password_is_not_changed_after_deletion() {
    let f = setup().await;
    let before = f.target_row().await;
    let result = f
        .race_after_delete(password_reset::change_password(
            &f.app.state.db,
            before,
            "new-hash".into(),
        ))
        .await;
    assert!(matches!(result, Err(AuthError::Suspended)), "{result:?}");
    assert_eq!(f.target_row().await.password_hash, None);
}

#[tokio::test]
async fn password_is_not_reset_after_deletion() {
    let f = setup().await;
    let state = &f.app.state;
    let token = Uuid::new_v4().to_string();
    password_reset::store_token(&state.redis_client, f.target.id, &token)
        .await
        .expect("store token");
    let result = f
        .race_after_delete(password_reset::complete_reset(
            &state.db,
            &state.redis_client,
            &state.oauth_settings,
            &token,
            f.target.id,
            "new-hash".into(),
        ))
        .await;
    assert!(
        matches!(result, Err(AuthError::InvalidPasswordResetToken)),
        "{result:?}"
    );
    assert_eq!(f.target_row().await.password_hash, None);
    assert!(
        password_reset::token_exists(&state.redis_client, &token)
            .await
            .expect("token exists")
    );
}

#[tokio::test]
async fn initial_password_is_not_set_after_deletion() {
    let f = setup().await;
    let mut target: users::ActiveModel = f.target_row().await.into();
    target.password_hash = Set(None);
    target
        .update(&f.app.state.db)
        .await
        .expect("clear password");
    let result = f
        .race_after_delete(service::oauth::connections::set_initial_password(
            &f.app.state.db,
            f.target.id,
            "Password123!".into(),
        ))
        .await;
    assert!(
        matches!(result, Err(OAuthError::AccountSuspended)),
        "{result:?}"
    );
    assert_eq!(f.target_row().await.password_hash, None);
}

#[tokio::test]
async fn email_is_not_verified_after_deletion() {
    let f = setup().await;
    let mut target: users::ActiveModel = f.target_row().await.into();
    target.email_verified = Set(false);
    target
        .update(&f.app.state.db)
        .await
        .expect("unverify email");
    let result = f
        .race_after_delete(service::account::mark_email_verified(
            &f.app.state.db,
            f.target.id,
        ))
        .await;
    assert!(matches!(result, Err(AuthError::Forbidden)), "{result:?}");
    assert!(!f.target_row().await.email_verified);
}

#[tokio::test]
async fn deleted_user_is_not_added_to_a_tenant() {
    let f = setup().await;
    let result = f
        .race_after_delete(service::tenant_members::add_member(
            &f.app.state.db,
            f.tp.tenant_id.into(),
            f.owner_id,
            f.target.id,
            TenantRole::Member,
            origin(),
        ))
        .await;
    assert!(matches!(result, Err(AppError::NotFound)), "{result:?}");
    assert_eq!(f.memberships().await, 0);
}

#[tokio::test]
async fn invitation_is_not_accepted_after_deletion() {
    let f = setup().await;
    let invitation = f.invite_target().await;
    let invitation_id = invitation.id;
    let user = f.target_row().await;
    let result = f
        .race_after_delete(service::tenant_invitations::accept(
            &f.app.state.db,
            &user,
            invitation,
            origin(),
        ))
        .await;
    assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
    assert_eq!(f.memberships().await, 0);
    assert!(
        tenant_invitations::Entity::find_by_id(invitation_id)
            .one(&f.app.state.db)
            .await
            .expect("load invitation")
            .is_some()
    );
}

async fn assert_no_task_after_deletion(bulk: bool) {
    let f = setup().await;
    let write = async {
        if !bulk {
            return f.create_task(f.target.id, &[]).await.map(|_| ());
        }
        let ctx = CreateTaskContext {
            tenant_id: f.tp.tenant_id,
            project_id: f.tp.project_id,
            actor_id: f.target.id,
            created_via: tasks::TaskCreatedVia::User,
        };
        let payload = serde_json::from_value(
            json!({ "tasks": [{ "title": "bulk", "status_id": f.status_id }] }),
        )
        .expect("payload");
        service::tasks::bulk_create_tasks(&f.app.state.db, &ctx, payload)
            .await
            .map(|_| ())
    };
    let result = f.race_after_delete(write).await;
    assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
    let live = tasks::Entity::find()
        .filter(tasks::Column::CreatedBy.eq(f.target.id))
        .filter(tasks::Column::DeletedAt.is_null())
        .count(&f.app.state.db)
        .await
        .expect("count tasks");
    assert_eq!(live, 0);
}

#[tokio::test]
async fn task_is_not_created_after_deletion() {
    assert_no_task_after_deletion(false).await;
}

#[tokio::test]
async fn tasks_are_not_bulk_created_after_deletion() {
    assert_no_task_after_deletion(true).await;
}

/// 担当者を足す経路。
#[derive(Clone, Copy)]
enum Assign {
    Create,
    Update,
    /// 親も変える更新（SERIALIZABLE でやり直す）
    UpdateWithParent,
    BulkUpdate,
    Add,
}

async fn assign(f: &Fixture, via: Assign, task_id: Uuid) -> Result<(), AppError> {
    let db = &f.app.state.db;
    let (tenant_id, project_id) = (f.tp.tenant_id, f.tp.project_id);
    let (actor, user_id) = (f.admin.id, f.target.id);
    let assignee = json!({ "user_id": user_id, "role": "assignee" });
    match via {
        Assign::Create => f.create_task(actor, &[user_id]).await.map(|_| ()),
        Assign::Update | Assign::UpdateWithParent => {
            let payload = serde_json::from_value(json!({
                "assignees": [assignee],
                "clear_parent_task_id": matches!(via, Assign::UpdateWithParent),
            }))
            .expect("payload");
            service::task_update::update_task(db, tenant_id, project_id, task_id, actor, &payload)
                .await
                .map(|_| ())
        }
        Assign::BulkUpdate => {
            let update =
                serde_json::from_value(json!({ "assignee_id": user_id })).expect("payload");
            service::task_update::bulk_update_one(
                db, tenant_id, project_id, task_id, actor, &update,
            )
            .await
            .map(|_| ())
        }
        Assign::Add => {
            let payload = serde_json::from_value(assignee).expect("payload");
            service::task_assignees::add(db, tenant_id, project_id, task_id, actor, &payload)
                .await
                .map(|_| ())
        }
    }
}

async fn assert_not_assigned_after_deletion(via: Assign) {
    let f = setup_owned_by_target().await;
    let task = f.create_task(f.admin.id, &[]).await.expect("task");
    let result = f.race_after_delete(assign(&f, via, task.id)).await;
    assert!(matches!(result, Err(AppError::Forbidden)), "{result:?}");
    assert_eq!(f.assignments().await, 0);
}

#[tokio::test]
async fn deleted_user_is_not_assigned_on_create() {
    assert_not_assigned_after_deletion(Assign::Create).await;
}

#[tokio::test]
async fn deleted_user_is_not_assigned_on_update() {
    assert_not_assigned_after_deletion(Assign::Update).await;
}

#[tokio::test]
async fn deleted_user_is_not_assigned_on_update_with_parent() {
    assert_not_assigned_after_deletion(Assign::UpdateWithParent).await;
}

#[tokio::test]
async fn deleted_user_is_not_assigned_on_bulk_update() {
    assert_not_assigned_after_deletion(Assign::BulkUpdate).await;
}

#[tokio::test]
async fn deleted_user_is_not_assigned_on_add() {
    assert_not_assigned_after_deletion(Assign::Add).await;
}

/// 対象を担当に書いた単体更新がタスクの行を取った後に、対象の強制削除を投げる。どちらも成功し、
/// 担当は残らない。
async fn assert_update_then_deletion(f: &Fixture, task_id: Uuid) {
    let db = &f.app.state.db;
    let actor = f.app.insert_user(false, false).await;
    let label = labels::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("label".into()),
        description: Set(String::new()),
        color: Set("#111111".into()),
        icon_url: Set(None),
        project_id: Set(Some(f.tp.project_id)),
        icon_emoji: Set(None),
    }
    .insert(db)
    .await
    .expect("insert label");
    // ラベルを付けるときの外部キーの検査で、タスクの行を取った後の更新を止める
    let held = f
        .hold(
            "SELECT pg_backend_pid() AS pid FROM labels WHERE id = $1 FOR UPDATE",
            label.id,
        )
        .await;
    let payload = serde_json::from_value(json!({
        "add_label_ids": [label.id],
        "assignees": [{ "user_id": f.target.id, "role": "assignee" }],
    }))
    .expect("payload");
    let (updated, deleted) = f
        .race(
            held,
            service::task_update::update_task(
                db,
                f.tp.tenant_id,
                f.tp.project_id,
                task_id,
                actor.id,
                &payload,
            ),
            f.delete(),
        )
        .await;
    updated.expect("update task");
    deleted.expect("delete user");
    assert_eq!(f.assignments().await, 0);
}

/// 担当に残した人を更新の途中で強制削除しても、削除が更新の確定を待ってから担当を消す。
#[tokio::test]
async fn kept_assignee_is_removed_by_deletion_after_update() {
    let f = setup_owned_by_target().await;
    let task = f
        .create_task(f.admin.id, &[f.target.id])
        .await
        .expect("task");
    assert_update_then_deletion(&f, task.id).await;
}

/// 作成者を担当に足す更新は、作成者の行をタスクの行より先に取るので、強制削除とデッドロックしない。
#[tokio::test]
async fn update_adding_the_creator_does_not_deadlock_with_deletion() {
    let f = setup_owned_by_target().await;
    let task = f.create_task(f.target.id, &[]).await.expect("task");
    assert_update_then_deletion(&f, task.id).await;
}

/// 既に担当している人を指定した一括更新は、その人の行を先に取るので、強制削除とデッドロックしない。
#[tokio::test]
async fn bulk_update_with_current_assignee_does_not_deadlock_with_deletion() {
    let f = setup_owned_by_target().await;
    let task = f
        .create_task(f.target.id, &[f.target.id])
        .await
        .expect("task");
    assert_bulk_update_then_deletion(&f, task.id).await;
}

/// 一括更新で作成者を担当に足す場合も同じ。
#[tokio::test]
async fn bulk_update_adding_the_creator_does_not_deadlock_with_deletion() {
    let f = setup_owned_by_target().await;
    let task = f.create_task(f.target.id, &[]).await.expect("task");
    assert_bulk_update_then_deletion(&f, task.id).await;
}

/// [`assert_update_then_deletion`] の一括更新版。
async fn assert_bulk_update_then_deletion(f: &Fixture, task_id: Uuid) {
    let db = &f.app.state.db;
    let actor = f.app.insert_user(false, false).await;
    let doing = Uuid::new_v4();
    insert_status(
        db,
        doing,
        f.tp.project_id,
        "Doing",
        "#336699",
        1,
        project_statuses::StatusCategory::InProgress,
        false,
        false,
    )
    .await
    .expect("insert status");
    // ステータスの変更の記録で、タスクの行を取った後（担当を足す前）の更新を止める
    let held = f.hold_activities(task_id).await;
    let update = serde_json::from_value(json!({ "status_id": doing, "assignee_id": f.target.id }))
        .expect("payload");
    let (updated, deleted) = f
        .race(
            held,
            service::task_update::bulk_update_one(
                db,
                f.tp.tenant_id,
                f.tp.project_id,
                task_id,
                actor.id,
                &update,
            ),
            f.delete(),
        )
        .await;
    f.release_activities(task_id).await;
    updated.expect("bulk update");
    deleted.expect("delete user");
    assert_eq!(f.assignments().await, 0);
}

/// 対象が自分の作ったタスクを担当を変えずに更新し、タスクの行を取った後に対象の強制削除を投げる。
/// 更新は操作者の行をタスクの行より先に取るので、削除は更新の確定を待ち、デッドロックしない。
#[tokio::test]
async fn creator_updating_own_task_does_not_deadlock_with_deletion() {
    let f = setup_owned_by_target().await;
    let db = &f.app.state.db;
    let task = f.create_task(f.target.id, &[]).await.expect("task");
    let label = labels::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("label".into()),
        description: Set(String::new()),
        color: Set("#111111".into()),
        icon_url: Set(None),
        project_id: Set(Some(f.tp.project_id)),
        icon_emoji: Set(None),
    }
    .insert(db)
    .await
    .expect("insert label");
    // ラベルを付けるときの外部キーの検査で、タスクの行を取った後の更新を止める
    let held = f
        .hold(
            "SELECT pg_backend_pid() AS pid FROM labels WHERE id = $1 FOR UPDATE",
            label.id,
        )
        .await;
    let payload = serde_json::from_value(json!({ "add_label_ids": [label.id] })).expect("payload");
    let (updated, deleted) = f
        .race(
            held,
            service::task_update::update_task(
                db,
                f.tp.tenant_id,
                f.tp.project_id,
                task.id,
                f.target.id,
                &payload,
            ),
            f.delete(),
        )
        .await;
    updated.expect("update task");
    deleted.expect("delete user");
    let task = tasks::Entity::find_by_id(task.id)
        .one(db)
        .await
        .expect("load task")
        .expect("task row");
    assert!(task.deleted_at.is_some());
}

/// 対象が自分の作ったタスクにリアクションを付け、タスクの行を取った後に対象の強制削除を投げる。
/// リアクションも操作者の行をタスクの行より先に取るので、デッドロックしない。
#[tokio::test]
async fn creator_reacting_to_own_task_does_not_deadlock_with_deletion() {
    let f = setup_owned_by_target().await;
    let db = &f.app.state.db;
    let task = f.create_task(f.target.id, &[]).await.expect("task");
    let held = f.hold_inserts("reactions", task.id).await;
    let (reacted, deleted) = f
        .race(
            held,
            service::reactions::add(
                db,
                task.id,
                service::reactions::ReactionTarget::Task(task.id),
                f.target.id,
                "👍",
            ),
            f.delete(),
        )
        .await;
    f.release_inserts("reactions", task.id).await;
    reacted.expect("add reaction");
    deleted.expect("delete user");
}

/// 対象が自分の作ったタスクの説明の版を消し、タスクの行を取った後に対象の強制削除を投げる。
/// 版の削除も操作者の行をタスクの行より先に取るので、デッドロックしない。
#[tokio::test]
async fn creator_deleting_own_description_revision_does_not_deadlock_with_deletion() {
    let f = setup_owned_by_target().await;
    let db = &f.app.state.db;
    let task = f.create_task(f.target.id, &[]).await.expect("task");
    let now = chrono::Utc::now();
    let old = entity::task_description_revisions::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task.id),
        body: Set("old".into()),
        editor_id: Set(Some(f.target.id)),
        created_at: Set((now - chrono::Duration::seconds(10)).into()),
    }
    .insert(db)
    .await
    .expect("old revision");
    entity::task_description_revisions::ActiveModel {
        id: Set(Uuid::new_v4()),
        task_id: Set(task.id),
        body: Set("new".into()),
        editor_id: Set(Some(f.target.id)),
        created_at: Set(now.into()),
    }
    .insert(db)
    .await
    .expect("latest revision");
    let held = f.hold_activities(task.id).await;
    let (deleted_revision, deleted_user) = f
        .race(
            held,
            service::task_description_revisions::delete_revision(
                db,
                f.tp.tenant_id,
                f.tp.project_id,
                task.id,
                old.id,
                f.target.id,
                origin(),
            ),
            f.delete(),
        )
        .await;
    f.release_activities(task.id).await;
    deleted_revision.expect("delete revision");
    deleted_user.expect("delete user");
    assert!(
        entity::task_description_revisions::Entity::find_by_id(old.id)
            .one(db)
            .await
            .expect("query revision")
            .is_none()
    );
}

/// 対象が自分の作ったタスクで自分の分を完了にし、タスクの行を取った後に対象の強制削除を投げる。
/// 完了も操作者の行を先に取るので、デッドロックしない。
#[tokio::test]
async fn creator_completing_own_assignment_does_not_deadlock_with_deletion() {
    let f = setup_owned_by_target().await;
    let db = &f.app.state.db;
    let task = f
        .create_task(f.target.id, &[f.target.id])
        .await
        .expect("task");
    insert_status(
        db,
        Uuid::new_v4(),
        f.tp.project_id,
        "Done",
        "#336699",
        1,
        project_statuses::StatusCategory::Done,
        false,
        true,
    )
    .await
    .expect("insert done status");
    let mut active: tasks::ActiveModel = task.clone().into();
    active.require_all_assignees_done = Set(true);
    active.update(db).await.expect("require all assignees");
    let assignee = task_assignees::Entity::find()
        .filter(task_assignees::Column::TaskId.eq(task.id))
        .one(db)
        .await
        .expect("load assignee")
        .expect("assignee row");
    // 担当者の行を取るところで、タスクの行を取った後の完了を止める
    let held = f
        .hold(
            "SELECT pg_backend_pid() AS pid FROM task_assignees WHERE id = $1 FOR UPDATE",
            assignee.id,
        )
        .await;
    let (completed, deleted) = f
        .race(
            held,
            service::task_assignees::complete(db, f.tp.project_id, task.id, f.target.id),
            f.delete(),
        )
        .await;
    completed.expect("complete assignment");
    deleted.expect("delete user");
    assert_eq!(f.assignments().await, 0);
}

/// 対照: 通常の停止中の利用者は、名指しとメールのトークンの操作を拒否されない。
#[tokio::test]
async fn suspended_user_can_still_be_named_and_use_mail_tokens() {
    let f = setup().await;
    let state = &f.app.state;
    let mut target: users::ActiveModel = f.target_row().await.into();
    target.email_verified = Set(false);
    target.update(&state.db).await.expect("unverify email");
    f.suspend().await.expect("suspend user");

    service::tenant_members::add_member(
        &state.db,
        f.tp.tenant_id.into(),
        f.owner_id,
        f.target.id,
        TenantRole::Member,
        origin(),
    )
    .await
    .expect("add suspended member");
    for via in [
        Assign::Create,
        Assign::Update,
        Assign::BulkUpdate,
        Assign::Add,
    ] {
        let task = f.create_task(f.owner_id, &[]).await.expect("task");
        assign(&f, via, task.id)
            .await
            .expect("assign suspended user");
    }
    assert_eq!(f.assignments().await, 4);

    assert!(
        service::account::mark_email_verified(&state.db, f.target.id)
            .await
            .expect("verify email")
    );
    let token = Uuid::new_v4().to_string();
    password_reset::store_token(&state.redis_client, f.target.id, &token)
        .await
        .expect("store token");
    password_reset::complete_reset(
        &state.db,
        &state.redis_client,
        &state.oauth_settings,
        &token,
        f.target.id,
        "new-hash".into(),
    )
    .await
    .expect("reset password");
    assert_eq!(
        f.target_row().await.password_hash.as_deref(),
        Some("new-hash")
    );
}
