use crate::common::TestApp;
use axum::http::StatusCode;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, prelude::Uuid};

// 通知メール（TASK-226）の統合テスト。
//
// 「email_events に入っている種別だけが送信待ちになり、掃き出しが 1 回だけ送る」ことを
// 固定する。仕様は docs/dev/features/tasks/5.notifications.md の「メール送信」。

struct Fixture {
    app: TestApp,
    tenant_id: Uuid,
    project_id: Uuid,
    status_id: String,
    owner: crate::common::TestUser,
    member: crate::common::TestUser,
}

impl Fixture {
    fn tasks_path(&self) -> String {
        format!(
            "/v1/tenants/{}/projects/{}/tasks",
            self.tenant_id, self.project_id
        )
    }

    fn settings_path(&self) -> String {
        format!("/v1/users/me/notification-settings/{}", self.project_id)
    }

    async fn login(&mut self, user: &crate::common::TestUser) {
        self.app.reset_session_client();
        self.app
            .login_session_no_content(&user.email, &user.password)
            .await;
    }

    /// 対象利用者の通知（新しい順ではなく作成順）。
    async fn notifications_of(&self, user_id: Uuid) -> Vec<entity::notifications::Model> {
        entity::notifications::Entity::find()
            .filter(entity::notifications::Column::UserId.eq(user_id))
            .all(&self.app.state.db)
            .await
            .expect("load notifications")
    }
}

fn job_state(app: &TestApp) -> job::JobState {
    job::JobState {
        settings: app.state.settings.clone(),
        db: app.state.db.clone(),
        redis_client: app.state.redis_client.clone(),
        smtp_client: app.state.smtp_client.clone(),
        http_client: app.state.http_client.clone(),
        review_summary_storage: app.state.review_summary_storage.clone(),
        github_issue_sync_storage: app.state.github_issue_sync_storage.clone(),
        pg_pool: app.state.pg_pool.clone(),
        oauth_settings: app.state.oauth_settings.clone(),
    }
}

/// オーナーとメンバーがいるプロジェクト（ステータス 1 つ）。
async fn setup() -> Fixture {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let member = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;

    let status_resp = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({"name":"Backlog","color":"#336699","position":0,"is_default":true}),
        )
        .await;
    assert_eq!(status_resp.status(), StatusCode::CREATED);
    let status_id = status_resp.json::<serde_json::Value>().await.expect("json")["id"]
        .as_str()
        .expect("status id")
        .to_string();

    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, member.id).await;
    let added = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/members",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({"user_id": member.id, "role": "Member"}),
        )
        .await;
    assert_eq!(added.status(), StatusCode::CREATED);

    Fixture {
        app,
        tenant_id: tp.tenant_id,
        project_id: tp.project_id,
        status_id,
        owner,
        member,
    }
}

/// いまログインしている利用者としてタスクを作り、メンバーを担当に足す。
async fn assign_task(fx: &Fixture, title: &str) {
    let task_resp = fx
        .app
        .post_json_with_session(
            &fx.tasks_path(),
            serde_json::json!({"title": title, "status_id": fx.status_id}),
        )
        .await;
    assert_eq!(task_resp.status(), StatusCode::CREATED);
    let task_id = task_resp.json::<serde_json::Value>().await.expect("json")["id"]
        .as_str()
        .expect("task id")
        .to_string();

    let assigned = fx
        .app
        .post_json_with_session(
            &format!("{}/{task_id}/assignees", fx.tasks_path()),
            serde_json::json!({"user_id": fx.member.id, "role": "primary"}),
        )
        .await;
    assert_eq!(assigned.status(), StatusCode::CREATED);
}

/// `email_events` に入れた種別だけが送信待ちになり、掃き出しは 1 回だけ送る。
#[tokio::test]
async fn queued_notification_is_emailed_once() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());

    // 担当になったらメールを受け取る設定にする
    fx.login(&member).await;
    let res = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({
                "email_events": ["assigned"],
                "in_app_events": ["assigned", "status_changed"],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    fx.login(&owner).await;
    assign_task(&fx, "OAuth 対応").await;

    let queued = fx.notifications_of(member.id).await;
    assert_eq!(queued.len(), 1);
    assert!(
        queued[0].email_queued_at.is_some(),
        "email_events に入れた種別は送信待ちになる"
    );
    assert!(queued[0].emailed_at.is_none());

    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        1
    );

    let mails = fx.app.sent_mails();
    assert_eq!(mails.len(), 1, "1 件だけ送る");
    assert_eq!(mails[0].to, member.email);
    assert!(
        mails[0].subject.contains("#1 OAuth 対応"),
        "件名: {}",
        mails[0].subject
    );
    assert!(
        mails[0].text.contains("/projects/"),
        "本文にタスクへの導線がある: {}",
        mails[0].text
    );

    let after = fx.notifications_of(member.id).await;
    assert!(after[0].emailed_at.is_some(), "送信済みの印が立つ");

    // 2 周目は送る物が無い
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("second sweep"),
        0
    );
    assert_eq!(fx.app.sent_mails().len(), 1, "同じ通知を二度送らない");
}

/// `email_events` に無い種別（既定は空）はメールにならない。
#[tokio::test]
async fn unsubscribed_event_is_not_queued() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());

    fx.login(&member).await;
    let res = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({
                "email_events": ["review_round_any"],
                "in_app_events": ["assigned"],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    fx.login(&owner).await;
    assign_task(&fx, "メールにしないタスク").await;

    let queued = fx.notifications_of(member.id).await;
    assert_eq!(queued.len(), 1, "in-app 通知は作られる");
    assert!(
        queued[0].email_queued_at.is_none(),
        "email_events に無い種別は送信待ちにならない"
    );

    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        0
    );
    assert!(fx.app.sent_mails().is_empty());
}

/// レビュー通知もメールになる（件名に PR 番号が入る）。
#[tokio::test]
async fn review_round_email_carries_pr_number() {
    assert_review_round_email("review_round_created").await;
}

#[tokio::test]
async fn review_round_subscription_also_enables_email() {
    assert_review_round_email("review_round_any").await;
}

async fn assert_review_round_email(email_event: &str) {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());

    // プロジェクトの全ラウンドを購読し、メールでも受け取る
    fx.login(&member).await;
    let res = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({
                "email_events": [email_event],
                "in_app_events": ["review_round_any"],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    fx.login(&owner).await;
    let created = fx
        .app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/reviews",
                fx.tenant_id, fx.project_id
            ),
            serde_json::json!({
                "pr_number": 618,
                "head_sha": "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e",
                "summary": "総評",
                "findings": [{ "severity": "high", "title": "認可が抜けている", "body": "根拠" }],
            }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);

    let queued = fx.notifications_of(member.id).await;
    assert_eq!(queued.len(), 1);
    assert!(queued[0].email_queued_at.is_some());

    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        1
    );
    let mails = fx.app.sent_mails();
    assert_eq!(mails.len(), 1);
    assert!(
        mails[0].subject.contains("PR #618"),
        "件名: {}",
        mails[0].subject
    );
    assert!(
        mails[0].text.contains("pr=618"),
        "本文に指摘一覧への導線がある: {}",
        mails[0].text
    );
}

/// メール未認証の利用者へは送らず、待ち行列からも落とす。
#[tokio::test]
async fn unverified_user_is_dropped_from_the_queue() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());

    fx.login(&member).await;
    let res = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({
                "email_events": ["assigned"],
                "in_app_events": ["assigned"],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    entity::users::Entity::update_many()
        .col_expr(
            entity::users::Column::EmailVerified,
            sea_orm::sea_query::Expr::value(false),
        )
        .filter(entity::users::Column::Id.eq(member.id))
        .exec(&fx.app.state.db)
        .await
        .expect("unverify member");

    fx.login(&owner).await;
    assign_task(&fx, "未認証の宛先").await;

    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        0
    );
    assert!(
        fx.app.sent_mails().is_empty(),
        "未認証のアドレスへは送らない"
    );

    let after = fx.notifications_of(member.id).await;
    assert!(
        after[0].email_queued_at.is_none(),
        "何度拾っても送れないので待ち行列から落とす"
    );
    assert!(after[0].emailed_at.is_none());
}

/// 通知を作った後にテナントから外れた利用者へは送らず、待ち行列からも落とす。
/// 一覧 API で見えなくなった通知の内容をメールで届けない。
#[tokio::test]
async fn user_who_lost_access_is_dropped_from_the_queue() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());

    fx.login(&member).await;
    let res = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({
                "email_events": ["assigned"],
                "in_app_events": ["assigned"],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);

    fx.login(&owner).await;
    assign_task(&fx, "外れた宛先").await;
    assert!(
        fx.notifications_of(member.id).await[0]
            .email_queued_at
            .is_some(),
        "作成時点では送信待ち"
    );

    entity::tenant_members::Entity::delete_many()
        .filter(entity::tenant_members::Column::TenantId.eq(fx.tenant_id))
        .filter(entity::tenant_members::Column::UserId.eq(member.id))
        .exec(&fx.app.state.db)
        .await
        .expect("remove member from tenant");

    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        0
    );
    assert!(
        fx.app.sent_mails().is_empty(),
        "権限を失った利用者へは送らない"
    );

    let after = fx.notifications_of(member.id).await;
    assert!(after[0].email_queued_at.is_none(), "待ち行列から落とす");
    assert!(after[0].emailed_at.is_none());
}

/// 一時障害では再試行時刻を待ち、連続掃き出しだけで打ち止めにならない。
#[tokio::test]
async fn smtp_failures_wait_for_backoff_and_can_recover() {
    use sea_orm::{ActiveModelTrait, ActiveValue::Set};
    use tokio::io::AsyncWriteExt;

    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    fx.login(&member).await;
    let response = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({"email_events": ["assigned"], "in_app_events": ["assigned"]}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    fx.login(&owner).await;
    assign_task(&fx, "SMTP recovery").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream
                .write_all(b"421 Service temporarily unavailable\r\n")
                .await;
        }
    });
    let mut state = job_state(&fx.app);
    let unavailable =
        service::smtp::SmtpClient::new("127.0.0.1", port, "test", "test", "sender@example.com")
            .unwrap();
    state.smtp_client = unavailable.clone();

    for (index, delay) in [30, 300, 1800, 7200].into_iter().enumerate() {
        let before = chrono::Utc::now();
        assert_eq!(
            job::notification_email::send_pending_once(&state)
                .await
                .unwrap(),
            0
        );
        let notification = fx.notifications_of(member.id).await.remove(0);
        assert_eq!(notification.email_attempts, (index + 1) as i16);
        let next = notification.email_queued_at.unwrap();
        assert!(next >= before + chrono::Duration::seconds(delay));
        assert!(next <= chrono::Utc::now() + chrono::Duration::seconds(delay));
        assert!(notification.emailed_at.is_none());
        for _ in 0..6 {
            assert_eq!(
                job::notification_email::send_pending_once(&state)
                    .await
                    .unwrap(),
                0
            );
        }
        assert_eq!(
            fx.notifications_of(member.id).await[0].email_attempts,
            notification.email_attempts
        );
        let mut active: entity::notifications::ActiveModel = notification.into();
        active.email_queued_at = Set(Some(
            (chrono::Utc::now() - chrono::Duration::seconds(1)).into(),
        ));
        active.update(&state.db).await.unwrap();
    }
    // 5 回目の前に SMTP が回復すれば、待っていたメールを一度だけ送れる。
    state.smtp_client = fx.app.state.smtp_client.clone();
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .unwrap(),
        0
    );
    assert_eq!(fx.app.sent_mails().len(), 1);
    assert!(fx.notifications_of(member.id).await[0].emailed_at.is_some());

    // 障害が続く場合も、間隔を空けた 5 回で打ち止めになり、それ以上は送らない。
    assign_task(&fx, "SMTP exhausted").await;
    state.smtp_client = unavailable;
    for attempt in 1..=job::notification_email::MAX_ATTEMPTS {
        assert_eq!(
            job::notification_email::send_pending_once(&state)
                .await
                .unwrap(),
            0
        );
        let notification = fx
            .notifications_of(member.id)
            .await
            .into_iter()
            .find(|n| n.emailed_at.is_none())
            .unwrap();
        assert_eq!(notification.email_attempts, attempt);
        if attempt == job::notification_email::MAX_ATTEMPTS {
            assert!(
                notification.email_queued_at.is_none(),
                "打ち止めた行は待ち行列（送信待ちの部分インデックス）から落とす"
            );
            break;
        }
        let mut active: entity::notifications::ActiveModel = notification.into();
        active.email_queued_at = Set(Some(
            (chrono::Utc::now() - chrono::Duration::seconds(1)).into(),
        ));
        active.update(&state.db).await.unwrap();
    }
    state.smtp_client = fx.app.state.smtp_client.clone();
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .unwrap(),
        0
    );
    assert_eq!(fx.app.sent_mails().len(), 1);
    server.abort();
}

/// 担当の通知をメール待ちにした fixture（member が `assigned` をメールで受ける）。
async fn email_ready(titles: &[&str]) -> Fixture {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    fx.login(&member).await;
    let res = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({"email_events": ["assigned"], "in_app_events": ["assigned"]}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    fx.login(&owner).await;
    for title in titles {
        assign_task(&fx, title).await;
    }
    fx
}

/// 接続を受けて `delay` 待ってから 421 を返す SMTP。
async fn slow_failing_smtp(delay: std::time::Duration) -> service::smtp::SmtpClient {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let _ = stream.write_all(b"421 slow and unavailable\r\n").await;
            });
        }
    });
    service::smtp::SmtpClient::new("127.0.0.1", port, "test", "test", "sender@example.com").unwrap()
}

/// TASK-649: SMTP を待つ間、通知の行ロックを持たない。リース中の行は別の掃き出しが拾わず、
/// 世代が変わった行へは古い送信の結果を書かない。
/// 修正前は SMTP の間も FOR UPDATE を持ち続け、別の接続の NOWAIT が失敗した — 赤。
#[tokio::test]
async fn smtp_wait_holds_no_row_lock_and_results_follow_the_lease() {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    let fx = email_ready(&["遅い SMTP"]).await;
    let member = fx.member.clone();
    let id = fx.notifications_of(member.id).await[0].id;
    let mut state = job_state(&fx.app);
    state.smtp_client = slow_failing_smtp(std::time::Duration::from_millis(1500)).await;

    let sweeping = tokio::spawn({
        let state = state.clone();
        async move { job::notification_email::send_pending_once(&state).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!sweeping.is_finished(), "SMTP を待っている");
    // 別の接続から NOWAIT で同じ行を掴める（ロックを持ち越していない）
    let other = sea_orm::Database::connect(&fx.app.state.settings.database_url)
        .await
        .unwrap();
    let txn = sea_orm::TransactionTrait::begin(&other).await.unwrap();
    txn.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT id FROM notifications WHERE id = $1 FOR UPDATE NOWAIT",
        [id.into()],
    ))
    .await
    .expect("SMTP の間は行ロックが無い");
    txn.rollback().await.unwrap();
    // リース中なので、別の掃き出しは拾わない
    assert_eq!(
        job::notification_email::send_pending_once(&job_state(&fx.app))
            .await
            .unwrap(),
        0
    );
    let leased = fx.notifications_of(member.id).await.remove(0);
    assert!(
        leased.email_queued_at.unwrap() > chrono::Utc::now(),
        "リースは先にある"
    );
    assert_eq!(leased.email_attempts, 0);

    // 送信中に世代を変える（期限切れの後に別の掃き出しが拾い直した状態）
    other
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE notifications SET email_queued_at = now() + interval '1 hour' WHERE id = $1",
            [id.into()],
        ))
        .await
        .unwrap();
    assert_eq!(sweeping.await.unwrap().unwrap(), 0);
    let after = fx.notifications_of(member.id).await.remove(0);
    assert_eq!(after.email_attempts, 0, "古い世代の失敗は書かない");
    assert!(after.emailed_at.is_none());
}

/// TASK-649: 2 つの掃き出しが同時に回っても、1 通は 1 回だけ送り、確定した件数の和が通知の数になる。
#[tokio::test]
async fn concurrent_sweepers_send_each_mail_once() {
    let fx = email_ready(&["一", "二", "三", "四", "五"]).await;
    let (a, b) = (job_state(&fx.app), job_state(&fx.app));
    let (x, y) = tokio::join!(
        job::notification_email::send_pending_once(&a),
        job::notification_email::send_pending_once(&b)
    );
    assert_eq!(x.unwrap() + y.unwrap(), 5);
    assert_eq!(fx.app.sent_mails().len(), 5, "重複なし");
    assert!(
        fx.notifications_of(fx.member.id)
            .await
            .iter()
            .all(|n| n.emailed_at.is_some())
    );
}

/// TASK-649: 期限切れのリースは拾い直される（送信中に止まった掃き出しの行を回収する）。
#[tokio::test]
async fn expired_lease_is_picked_up_again() {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    let fx = email_ready(&["回収"]).await;
    let id = fx.notifications_of(fx.member.id).await[0].id;
    // 止まった掃き出しが残したリース（期限前）
    let lease = |sql: &'static str| {
        let db = fx.app.state.db.clone();
        async move {
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                sql,
                [id.into()],
            ))
            .await
            .unwrap();
        }
    };
    lease("UPDATE notifications SET email_queued_at = now() + interval '2 minutes' WHERE id = $1")
        .await;
    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .unwrap(),
        0
    );
    lease("UPDATE notifications SET email_queued_at = now() - interval '1 second' WHERE id = $1")
        .await;
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .unwrap(),
        1
    );
    assert_eq!(fx.app.sent_mails().len(), 1);
}

// --- 停止中の利用者へは通知メールを送らない（TASK-855） ---

async fn subscribe_to_assigned_mail(fx: &mut Fixture, user: &crate::common::TestUser) {
    fx.login(user).await;
    let res = fx
        .app
        .put_json_with_session(
            &fx.settings_path(),
            serde_json::json!({
                "email_events": ["assigned"],
                "in_app_events": ["assigned"],
            }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
}

async fn set_suspended(fx: &Fixture, user_id: Uuid, suspended: bool) {
    entity::users::Entity::update_many()
        .col_expr(
            entity::users::Column::IsSuspended,
            sea_orm::sea_query::Expr::value(suspended),
        )
        .filter(entity::users::Column::Id.eq(user_id))
        .exec(&fx.app.state.db)
        .await
        .expect("set suspended");
}

/// 通知を積んだ後に停止された利用者へは、掃き出しがメールを送らず、待ち行列から落とす。
/// 通知そのもの（アプリ内）は残る。
#[tokio::test]
async fn user_suspended_after_queueing_gets_no_mail() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    subscribe_to_assigned_mail(&mut fx, &member).await;

    fx.login(&owner).await;
    assign_task(&fx, "停止される宛先").await;
    assert!(
        fx.notifications_of(member.id).await[0]
            .email_queued_at
            .is_some(),
        "作成時点では送信待ち"
    );

    set_suspended(&fx, member.id, true).await;

    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        0
    );
    assert!(fx.app.sent_mails().is_empty(), "停止中の利用者へは送らない");
    let after = fx.notifications_of(member.id).await;
    assert_eq!(after.len(), 1, "通知そのものは残る");
    assert!(after[0].email_queued_at.is_none(), "待ち行列から落とす");
    assert!(after[0].emailed_at.is_none());
}

/// 停止中の利用者への通知は、作る時点でメールの待ち行列に積まない（停止を解いた後に、
/// 古い通知がまとめて届かない）。対照: 停止の無い利用者には送られる。
#[tokio::test]
async fn notification_for_a_suspended_user_is_not_queued_for_mail() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    subscribe_to_assigned_mail(&mut fx, &member).await;
    set_suspended(&fx, member.id, true).await;

    fx.login(&owner).await;
    assign_task(&fx, "停止中の宛先").await;
    let created = fx.notifications_of(member.id).await;
    assert_eq!(created.len(), 1, "通知そのものは作る");
    assert!(created[0].email_queued_at.is_none(), "メールは積まない");

    // 停止を解いても、積まれなかった通知は後から届かない
    set_suspended(&fx, member.id, false).await;
    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        0
    );
    assert!(fx.app.sent_mails().is_empty());

    // 対照: 停止の無い利用者への通知は、これまでどおり積まれ、送られる
    assign_task(&fx, "普通の宛先").await;
    let notifications = fx.notifications_of(member.id).await;
    assert_eq!(
        notifications
            .iter()
            .filter(|n| n.email_queued_at.is_some())
            .count(),
        1
    );
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        1
    );
    assert_eq!(fx.app.sent_mails().len(), 1);
    assert_eq!(fx.app.sent_mails()[0].to, member.email);
}

/// 停止がかかる前に積まれた通知でも、掃き出しの時点で停止が解けていれば送る
/// （判定は送る直前の今の行で行う）。
#[tokio::test]
async fn suspension_is_checked_against_the_current_row_at_send_time() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    subscribe_to_assigned_mail(&mut fx, &member).await;

    fx.login(&owner).await;
    assign_task(&fx, "停止して解く").await;
    set_suspended(&fx, member.id, true).await;
    set_suspended(&fx, member.id, false).await;

    let state = job_state(&fx.app);
    assert_eq!(
        job::notification_email::send_pending_once(&state)
            .await
            .expect("sweep"),
        1
    );
    assert_eq!(fx.app.sent_mails().len(), 1);
}

/// まとめて作る期限の通知（`notify_deadline_soon`）も、停止中の宛先にはメールを積まない。
#[tokio::test]
async fn deadline_soon_batch_does_not_queue_mail_for_a_suspended_user() {
    let mut fx = setup().await;
    let (owner, member) = (fx.owner.clone(), fx.member.clone());
    for user in [&owner, &member] {
        fx.login(user).await;
        let res = fx
            .app
            .put_json_with_session(
                &fx.settings_path(),
                serde_json::json!({
                    "email_events": ["deadline_soon"],
                    "in_app_events": ["deadline_soon"],
                }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::OK);
    }
    set_suspended(&fx, member.id, true).await;

    let item = |user_id: Uuid| service::events::notify::BatchNotification {
        user_id,
        task_id: None,
        payload: service::events::notify::DeadlineSoonNotification {
            task_id: Uuid::new_v4(),
            seq_key: "T-1".into(),
            title: "期限".into(),
            kind: "soft".into(),
            deadline: "2026-12-25T00:00:00Z".into(),
        },
    };
    let created = service::events::notify::notify_deadline_soon(
        &fx.app.state.db,
        fx.project_id,
        vec![item(owner.id), item(member.id)],
    )
    .await
    .expect("notify");
    assert_eq!(created, 2, "通知そのものは両方に作る");
    assert!(
        fx.notifications_of(owner.id).await[0]
            .email_queued_at
            .is_some(),
        "対照: 停止の無い利用者にはメールを積む"
    );
    assert!(
        fx.notifications_of(member.id).await[0]
            .email_queued_at
            .is_none(),
        "停止中の利用者にはメールを積まない"
    );
}
