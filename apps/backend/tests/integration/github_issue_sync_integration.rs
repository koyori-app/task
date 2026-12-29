use crate::common::{
    TestApp, TestTenantProject, progress_of, set_auto_progress, set_progress,
    unique_installation_id,
};
use axum::http::StatusCode;
use backend::utils::github::sync::{apply_issue_event, import_project, push_task};
use entity::{
    forge_integrations, github_issue_links, project_statuses, task_activities, task_assignees,
    tasks,
};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    QueryFilter, QueryOrder, Statement,
};
use service::events::task::{TaskEvent, TaskEventContext, dispatch};
use uuid::Uuid;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// 利用者の保存と同じに、書き戻しの要求を立てる（リンクがあれば true）。
async fn mark_pending_push(
    db: &sea_orm::DatabaseConnection,
    task_id: Uuid,
) -> Result<bool, service::error::AppError> {
    let task = tasks::Entity::find_by_id(task_id)
        .one(db)
        .await?
        .expect("task");
    let ctx = TaskEventContext {
        project_id: task.project_id,
        task_id,
        actor_id: None,
        notify: false,
    };
    Ok(dispatch(db, &ctx, TaskEvent::Updated).await?.pending_push)
}

const REPO_OWNER: &str = "acme";
const REPO_NAME: &str = "backend";

fn import_path(tp: &TestTenantProject) -> String {
    format!(
        "/v1/tenants/{}/projects/{}/github/import",
        tp.tenant_id, tp.project_id
    )
}

/// 積まれている取り込みジョブの件数。ペイロードは JSON なので project_id で絞る
/// （apalis.jobs.job は bytea。SeaORM の生 SQL では `?` ではなく `$N` を使う）。
async fn queued_import_jobs(app: &TestApp, project_id: Uuid) -> i64 {
    let row = app
        .state
        .db
        .query_one_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT COUNT(*) AS count FROM apalis.jobs \
             WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2",
            [
                backend::jobs::github_issue_sync::QUEUE_NAME.into(),
                format!("%{project_id}%").into(),
            ],
        ))
        .await
        .expect("count import jobs")
        .expect("count row");
    row.try_get::<i64>("", "count").expect("count column")
}

fn issue_json(
    number: i32,
    title: &str,
    body: Option<&str>,
    state: &str,
    updated_at: &str,
) -> serde_json::Value {
    serde_json::json!({
        "number": number,
        "title": title,
        "body": body,
        "state": state,
        "updated_at": updated_at,
    })
}

/// インポート時点の Issue 更新時刻。イベントはこれより新しい時刻を使う。
const T_IMPORT: &str = "2026-08-01T00:00:00Z";
const T_EVENT: &str = "2026-08-02T00:00:00Z";
/// 書き戻し（PATCH）で GitHub 側の updated_at が進む先。T_EVENT より後。
const T_PUSH: &str = "2026-08-03T00:00:00Z";
/// 書き戻した後に、書き戻したのと同じ内容のイベントが届く時刻。T_PUSH より後にして、
/// 時刻のガードではなくハッシュ一致でループが止まることを確かめる
/// （自分の PATCH の跳ね返りそのものは updated_at が T_PUSH ちょうどで届くため、
/// ハッシュ比較の前に時刻のガードで捨てられる）。
const T_ECHO: &str = "2026-08-04T00:00:00Z";
const T_STALE: &str = "2026-07-01T00:00:00Z";

/// インポート対象のリポジトリ Issue 一覧。呼ばれるたび同じ 2 件 + PR 1 件を返す。
fn issue_list() -> serde_json::Value {
    serde_json::json!([
        issue_json(1, "ログインできない", Some("再現手順"), "open", T_IMPORT),
        issue_json(2, "古いバグ", None, "closed", T_IMPORT),
        {
            "number": 3,
            "title": "feat: 何か",
            "body": null,
            "state": "open",
            "updated_at": T_IMPORT,
            "pull_request": { "url": "https://api.github.com/repos/acme/backend/pulls/3" }
        },
    ])
}

async fn mount_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path_regex(r"^/app/installations/\d+/access_tokens$"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "token": "ghs_test_installation_token",
            "expires_at": "2030-01-01T00:00:00Z"
        })))
        .mount(server)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO_OWNER}/{REPO_NAME}/issues")))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_list()))
        .mount(server)
        .await;

    // GitHub と同じく更新後の Issue を返す。書き戻し側が使うのは updated_at だけ
    // （リンク行のウォーターマークを PATCH 後の時刻へ進めるため）なので、他のフィールドは
    // 固定にしている。番号もタイトルも状態も、実際に PATCH した内容とは対応していない。
    // 書き戻し側が updated_at 以外を見るようになったら、ここも送信内容に合わせること。
    Mock::given(method("PATCH"))
        .and(path_regex(r"^/repos/acme/backend/issues/\d+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(issue_json(
            1,
            "書き戻し後",
            None,
            "open",
            T_PUSH,
        )))
        .mount(server)
        .await;
}

/// PATCH（書き戻し）が今まで何回飛んだか。
async fn patch_count(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .expect("received requests")
        .iter()
        .filter(|r| r.method == wiremock::http::Method::PATCH)
        .count()
}

/// 既定ステータスと完了ステータスを 1 つずつ用意する（`(default_id, done_id)`）。
async fn seed_statuses(app: &TestApp, project_id: Uuid) -> (Uuid, Uuid) {
    let mut ids = Vec::new();
    for (name, position, is_default, is_done) in
        [("Todo", 0i16, true, false), ("Done", 1i16, false, true)]
    {
        let id = Uuid::new_v4();
        crate::common::insert_status(
            &app.state.db,
            id,
            project_id,
            name,
            "#888888",
            position,
            if is_done {
                project_statuses::StatusCategory::Done
            } else {
                project_statuses::StatusCategory::Todo
            },
            is_default,
            is_done,
        )
        .await
        .expect("insert status");
        ids.push(id);
    }
    (ids[0], ids[1])
}

async fn insert_integration(
    app: &TestApp,
    project_id: Uuid,
    created_by: Uuid,
) -> forge_integrations::Model {
    crate::common::insert_github_integration(
        &app.state.db,
        project_id,
        unique_installation_id(),
        REPO_OWNER,
        REPO_NAME,
        created_by,
    )
    .await
}

async fn project_tasks(app: &TestApp, project_id: Uuid) -> Vec<tasks::Model> {
    tasks::Entity::find()
        .filter(tasks::Column::ProjectId.eq(project_id))
        .order_by_asc(tasks::Column::SeqId)
        .all(&app.state.db)
        .await
        .expect("query tasks")
}

async fn link_for_number(
    app: &TestApp,
    project_id: Uuid,
    number: i32,
) -> github_issue_links::Model {
    github_issue_links::Entity::find()
        .filter(github_issue_links::Column::ProjectId.eq(project_id))
        .filter(github_issue_links::Column::GithubNumber.eq(number))
        .one(&app.state.db)
        .await
        .expect("query link")
        .expect("link row")
}

async fn assert_issue_activities(app: &TestApp, project_id: Uuid, number: i32, expected: &[&str]) {
    let link = link_for_number(app, project_id, number).await;
    let activities = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(link.task_id))
        .order_by_asc(task_activities::Column::CreatedAt)
        .all(&app.state.db)
        .await
        .expect("query issue activities");
    assert_eq!(
        activities
            .iter()
            .map(|a| a.event_type.as_str())
            .collect::<Vec<_>>(),
        expected,
    );
    for activity in activities {
        assert_eq!(activity.user_id, None, "同期はシステム操作として記録する");
        assert_eq!(
            activity.payload,
            serde_json::json!({
                "repo_owner": REPO_OWNER,
                "repo_name": REPO_NAME,
                "issue_number": number,
            })
        );
    }
}

// serial: GITHUB_API_BASE_URL を差し替えるため、他の GitHub テストと並列に走らせない。
#[serial_test::serial]
#[tokio::test]
async fn github_issue_sync_suite() {
    let mock_server = MockServer::start().await;
    // SAFETY: serial アトリビュートにより他テストとの並列実行を防いでいる。
    unsafe {
        std::env::set_var("GITHUB_API_BASE_URL", mock_server.uri());
    }
    mount_mocks(&mock_server).await;

    let mut app = TestApp::new_with_github().await;
    let github = app
        .state
        .settings
        .github_app
        .clone()
        .expect("github app settings");

    // 所有者でないトークンでは現在のロックを消せず、所有者だけが解放できる。
    {
        let project_id = Uuid::new_v4();
        let current_token =
            backend::utils::github::try_acquire_import_slot(&app.state.redis_client, project_id)
                .await
                .expect("acquire import slot")
                .expect("current import slot should be available");
        let stale_token = Uuid::new_v4().to_string();

        assert!(
            !backend::utils::github::release_import_slot(
                &app.state.redis_client,
                project_id,
                &stale_token,
            )
            .await
            .expect("release stale import slot"),
            "古いトークンでは後続ロックを削除しない"
        );
        assert!(
            backend::utils::github::try_acquire_import_slot(&app.state.redis_client, project_id,)
                .await
                .expect("check current import slot")
                .is_none(),
            "後続ロックは保持されている"
        );
        assert!(
            backend::utils::github::release_import_slot(
                &app.state.redis_client,
                project_id,
                &current_token,
            )
            .await
            .expect("release current import slot"),
            "現在の所有者はロックを解放できる"
        );
    }

    // 1. POST /import — 未連携なら 404、非オーナーは 403、オーナーは 202
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        app.login_session(&owner.email, &owner.password).await;

        let not_connected = app
            .post_json_with_session(&import_path(&tp), serde_json::json!({}))
            .await;
        assert_eq!(
            not_connected.status(),
            StatusCode::NOT_FOUND,
            "未連携プロジェクトのインポートは 404"
        );

        insert_integration(&app, tp.project_id, owner.id).await;

        let accepted = app
            .post_json_with_session(&import_path(&tp), serde_json::json!({}))
            .await;
        assert_eq!(
            accepted.status(),
            StatusCode::ACCEPTED,
            "オーナーのインポートは 202（過剰拒否でないこと）"
        );

        assert_eq!(
            queued_import_jobs(&app, tp.project_id).await,
            1,
            "202 を返したら取り込みジョブが 1 件積まれている"
        );

        // 連打しても、取り込み中のあいだは積み直さない（GitHub API のレート制限と
        // ワーカー時間を無駄に食わせない）。既に実行中であることは 409 で伝える
        let repeated = app
            .post_json_with_session(&import_path(&tp), serde_json::json!({}))
            .await;
        assert_eq!(
            repeated.status(),
            StatusCode::CONFLICT,
            "連打は 409（取り込みは開始済み）"
        );
        assert_eq!(
            queued_import_jobs(&app, tp.project_id).await,
            1,
            "連打しても取り込みジョブは増えない"
        );

        // 取り込みが終われば（ジョブ側が枠を返せば）また積める
        let lock_token =
            backend::utils::github::get_import_slot_token(&app.state.redis_client, tp.project_id)
                .await
                .expect("get import slot")
                .expect("import slot token should exist");
        backend::utils::github::release_import_slot(
            &app.state.redis_client,
            tp.project_id,
            &lock_token,
        )
        .await
        .expect("release import slot");
        let after_release = app
            .post_json_with_session(&import_path(&tp), serde_json::json!({}))
            .await;
        assert_eq!(
            after_release.status(),
            StatusCode::ACCEPTED,
            "枠が返っていれば再実行できる"
        );
        assert_eq!(
            queued_import_jobs(&app, tp.project_id).await,
            2,
            "枠が返っていれば取り込みジョブが積まれる"
        );

        app.reset_session_client();
        let outsider = app.insert_user(false, false).await;
        app.login_session(&outsider.email, &outsider.password).await;
        let forbidden = app
            .post_json_with_session(&import_path(&tp), serde_json::json!({}))
            .await;
        assert_eq!(
            forbidden.status(),
            StatusCode::FORBIDDEN,
            "テナントオーナー以外のインポートは 403"
        );

        app.cleanup_user(outsider.id).await;
        app.cleanup_user(owner.id).await;
        app.reset_session_client();
    }

    // 2. 一括インポート — open/closed が対応するステータスに入り、PR は取り込まれない
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let (todo_id, done_id) = seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;

        let imported = import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");
        assert_eq!(imported, 2, "PR は取り込まない");

        let rows = project_tasks(&app, tp.project_id).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].title, "ログインできない");
        assert_eq!(rows[0].description.as_deref(), Some("再現手順"));
        assert_eq!(rows[0].status_id, todo_id);
        assert!(rows[0].completed_at.is_none());
        assert_eq!(rows[1].title, "古いバグ");
        assert_eq!(rows[1].description, None, "本文 null は NULL のまま");
        assert_eq!(rows[1].status_id, done_id, "closed は完了ステータス");
        assert!(rows[1].completed_at.is_some());
        for number in [1, 2] {
            assert_issue_activities(&app, tp.project_id, number, &["github_issue_imported"]).await;
        }

        app.login_session(&owner.email, &owner.password).await;
        let response = app
            .get_with_session(&format!(
                "/v1/tenants/{}/projects/{}/tasks/{}/activities",
                tp.tenant_id, tp.project_id, rows[0].id,
            ))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value = response.json().await.expect("activities response");
        assert_eq!(body["activities"][0]["event_type"], "github_issue_imported");
        assert!(body["activities"][0]["user"].is_null());
        assert_eq!(body["activities"][0]["payload"]["issue_number"], 1);
        app.reset_session_client();

        // 3. 同じ内容で再インポートしてもタスクは増えず、更新もされない
        let before = rows[0].updated_at;
        let again = import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("re-import");
        assert_eq!(again, 2);
        let rows = project_tasks(&app, tp.project_id).await;
        assert_eq!(rows.len(), 2, "重複したタスクを作らない");
        assert_eq!(rows[0].updated_at, before, "内容が同じなら書き込まない");
        for number in [1, 2] {
            assert_issue_activities(&app, tp.project_id, number, &["github_issue_imported"]).await;
        }

        app.cleanup_user(owner.id).await;
    }

    // 4. webhook の issues イベント — edited は反映し、deleted は反映しない
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let (_, done_id) = seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");

        let applied = apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "closed",
                "issue": issue_json(1, "ログインできない", Some("再現手順"), "closed", T_EVENT),
            }),
        )
        .await
        .expect("apply closed event");
        assert!(applied);

        let rows = project_tasks(&app, tp.project_id).await;
        assert_eq!(rows[0].status_id, done_id, "closed イベントで完了になる");
        assert!(rows[0].completed_at.is_some());
        assert_issue_activities(
            &app,
            tp.project_id,
            1,
            &["github_issue_imported", "github_issue_synced"],
        )
        .await;

        let applied = apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "deleted",
                "issue": issue_json(9, "消えた Issue", None, "open", T_EVENT),
            }),
        )
        .await
        .expect("apply deleted event");
        assert!(!applied, "deleted は取り込まない");
        assert_eq!(
            project_tasks(&app, tp.project_id).await.len(),
            2,
            "deleted で新しいタスクを作らない"
        );

        let opened = serde_json::json!({
            "action": "opened",
            "issue": issue_json(9, "新しい Issue", None, "open", T_EVENT),
        });
        for _ in 0..2 {
            assert!(
                apply_issue_event(&app.state.db, tp.project_id, &opened)
                    .await
                    .expect("apply opened")
            );
        }
        assert_issue_activities(&app, tp.project_id, 9, &["github_issue_imported"]).await;

        let reopened = serde_json::json!({
            "action": "reopened",
            "issue": issue_json(1, "ログインできない", Some("再現手順"), "open", T_ECHO),
        });
        apply_issue_event(&app.state.db, tp.project_id, &reopened)
            .await
            .expect("apply reopened");
        assert_issue_activities(
            &app,
            tp.project_id,
            1,
            &[
                "github_issue_imported",
                "github_issue_synced",
                "github_issue_synced",
            ],
        )
        .await;

        app.cleanup_user(owner.id).await;
    }

    // 4a. 完了時に進捗を 100% にする設定（TASK-686）— 取り込み・close・reopen で同じ規則になる
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        set_auto_progress(&app.state.db, tp.project_id, true).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");
        let rows = project_tasks(&app, tp.project_id).await;
        let (open, closed) = (rows[0].id, rows[1].id);
        assert_eq!(progress_of(&app.state.db, open).await, (0, None));
        assert_eq!(progress_of(&app.state.db, closed).await, (100, Some(0)));

        set_progress(&app.state.db, open, 37, None).await;
        for (action, title, state, at, expected) in [
            (
                "closed",
                "ログインできない",
                "closed",
                T_EVENT,
                (100, Some(37)),
            ),
            // 古い再送は捨てる
            (
                "reopened",
                "ログインできない",
                "open",
                T_STALE,
                (100, Some(37)),
            ),
            // 閉じたままの編集では退避し直さない
            ("edited", "題を変えた", "closed", T_PUSH, (100, Some(37))),
            ("reopened", "題を変えた", "open", T_ECHO, (37, None)),
        ] {
            let event = serde_json::json!({
                "action": action,
                "issue": issue_json(1, title, Some("再現手順"), state, at),
            });
            apply_issue_event(&app.state.db, tp.project_id, &event)
                .await
                .expect("apply issue event");
            assert_eq!(
                progress_of(&app.state.db, open).await,
                expected,
                "{action} {at}"
            );
        }
        // 閉じた状態で取り込んだタスクは、再開で 0 に戻る
        let event = serde_json::json!({
            "action": "reopened",
            "issue": issue_json(2, "古いバグ", None, "open", T_EVENT),
        });
        apply_issue_event(&app.state.db, tp.project_id, &event)
            .await
            .expect("reopen imported issue");
        assert_eq!(progress_of(&app.state.db, closed).await, (0, None));

        app.cleanup_user(owner.id).await;
    }

    // 4b. 担当者ごとの完了 — Issue の close では担当者の完了を残し、reopen（完了から未完了）で全員分消す
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let (todo_id, done_id) = seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");
        let task = project_tasks(&app, tp.project_id).await.remove(0);
        let mut active: tasks::ActiveModel = task.clone().into();
        active.require_all_assignees_done = Set(true);
        active.update(&app.state.db).await.expect("set rule");
        let other = app.insert_user(false, false).await;
        for user_id in [owner.id, other.id] {
            task_assignees::ActiveModel {
                id: Set(Uuid::new_v4()),
                task_id: Set(task.id),
                user_id: Set(user_id),
                role: Set("assignee".into()),
                assigned_at: Set(chrono::Utc::now().into()),
                completed_at: Set(Some(chrono::Utc::now().into())),
            }
            .insert(&app.state.db)
            .await
            .expect("insert assignee");
        }
        let completed = || async {
            task_assignees::Entity::find()
                .filter(task_assignees::Column::TaskId.eq(task.id))
                .filter(task_assignees::Column::CompletedAt.is_not_null())
                .all(&app.state.db)
                .await
                .expect("query assignees")
                .len()
        };

        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "closed",
                "issue": issue_json(1, "ログインできない", Some("再現手順"), "closed", T_EVENT),
            }),
        )
        .await
        .expect("apply closed event");
        assert_eq!(
            project_tasks(&app, tp.project_id).await[0].status_id,
            done_id
        );
        assert_eq!(completed().await, 2, "close では担当者の完了を消さない");

        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "reopened",
                "issue": issue_json(1, "ログインできない", Some("再現手順"), "open", T_ECHO),
            }),
        )
        .await
        .expect("apply reopened event");
        assert_ne!(
            project_tasks(&app, tp.project_id).await[0].status_id,
            done_id
        );
        assert_eq!(completed().await, 0, "reopen で担当者の完了を全員分消す");

        // 既定のステータスが完了の区分なら、reopen でも完了のまま移るので担当者の完了は消さない
        let event = |state: &str, at: &str| {
            serde_json::json!({
                "action": if state == "open" { "reopened" } else { "closed" },
                "issue": issue_json(1, "ログインできない", Some("再現手順"), state, at),
            })
        };
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &event("closed", "2026-08-05T00:00:00Z"),
        )
        .await
        .expect("apply closed again");
        app.state
            .db
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "UPDATE task_assignees SET completed_at = now() WHERE task_id = $1",
                [task.id.into()],
            ))
            .await
            .expect("complete assignees");
        assert_eq!(
            project_tasks(&app, tp.project_id).await[0].status_id,
            done_id
        );
        crate::task_update_concurrency_integration::change_category(
            &app,
            tp.project_id,
            todo_id,
            "done",
        )
        .await
        .expect("default becomes done");
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &event("open", "2026-08-06T00:00:00Z"),
        )
        .await
        .expect("apply reopened into done default");
        let moved = project_tasks(&app, tp.project_id).await.remove(0);
        assert_eq!(moved.status_id, todo_id);
        assert!(moved.completed_at.is_some(), "完了のまま移る");
        assert_eq!(
            completed().await,
            2,
            "既定が完了なら reopen でも担当者の完了を消さない"
        );

        app.cleanup_user(other.id).await;
        app.cleanup_user(owner.id).await;
    }

    // 4c. Issue の reopen による担当者の完了の巻き戻しは、担当者の削除（タスク行 → 担当者行の順）と
    // 重なってもデッドロックしない。削除側に見立てたトランザクションでタスク行を握ったまま
    // reopen を始め、同じトランザクションで担当者行を消す。reopen が先に担当者行を更新する順序だと、
    // 互いに相手の行を待ってデッドロックになる
    {
        use sea_orm::{ConnectionTrait, TransactionTrait};
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let (_, done_id) = seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");
        let task = project_tasks(&app, tp.project_id).await.remove(0);
        let mut active: tasks::ActiveModel = task.clone().into();
        active.require_all_assignees_done = Set(true);
        active.update(&app.state.db).await.expect("set rule");
        let other = app.insert_user(false, false).await;
        for user_id in [owner.id, other.id] {
            task_assignees::ActiveModel {
                id: Set(Uuid::new_v4()),
                task_id: Set(task.id),
                user_id: Set(user_id),
                role: Set("assignee".into()),
                assigned_at: Set(chrono::Utc::now().into()),
                completed_at: Set(Some(chrono::Utc::now().into())),
            }
            .insert(&app.state.db)
            .await
            .expect("insert assignee");
        }
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "closed",
                "issue": issue_json(1, "ログインできない", Some("再現手順"), "closed", T_EVENT),
            }),
        )
        .await
        .expect("apply closed event");
        assert_eq!(
            project_tasks(&app, tp.project_id).await[0].status_id,
            done_id
        );

        let txn = app.state.db.begin().await.expect("begin");
        txn.execute_unprepared(&format!(
            "SELECT id FROM tasks WHERE id = '{}' FOR NO KEY UPDATE",
            task.id
        ))
        .await
        .expect("lock task row");
        let reopened_event = serde_json::json!({
            "action": "reopened",
            "issue": issue_json(1, "ログインできない", Some("再現手順"), "open", T_ECHO),
        });
        let reopen = apply_issue_event(&app.state.db, tp.project_id, &reopened_event);
        tokio::pin!(reopen);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(500), &mut reopen)
                .await
                .is_err(),
            "タスク行のロックが解けるまで reopen は進まない"
        );
        txn.execute_unprepared(&format!(
            "DELETE FROM task_assignees WHERE task_id = '{}' AND user_id = '{}'",
            task.id, other.id
        ))
        .await
        .expect("担当者の削除がデッドロックで失敗した");
        txn.commit().await.expect("commit");
        reopen.await.expect("reopen はデッドロックせず終わる");
        let rows = task_assignees::Entity::find()
            .filter(task_assignees::Column::TaskId.eq(task.id))
            .all(&app.state.db)
            .await
            .expect("query assignees");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].completed_at.is_none(), "reopen で完了を消す");

        app.cleanup_user(other.id).await;
        app.cleanup_user(owner.id).await;
    }

    // 5. 書き戻し — タスク側の変更を PATCH し、同じ内容の再送・跳ね返りでは書かない
    // 1 つの async fn が大きく、debug ビルドでスタックが溢れるので別の future にする
    Box::pin(async {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let (_, done_id) = seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");

        let task = project_tasks(&app, tp.project_id).await.remove(0);
        let before_patches = patch_count(&mock_server).await;

        // 変更が無ければ書き戻さない
        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task.id,
        )
        .await
        .expect("push unchanged");
        assert_eq!(
            patch_count(&mock_server).await,
            before_patches,
            "内容が同じなら GitHub を叩かない"
        );

        // タスク側でタイトルと状態を変える → 1 回だけ PATCH
        let mut active: tasks::ActiveModel = task.clone().into();
        active.title = Set("ログインできない（調査中）".into());
        active.status_id = Set(done_id);
        active.update(&app.state.db).await.expect("update task");

        // 書き戻し要求はハンドラーがタスク更新と同一トランザクションで pending_push に永続化する
        let updated_at_before = link_for_number(&app, tp.project_id, 1).await.updated_at;
        let marked = mark_pending_push(&app.state.db, task.id)
            .await
            .expect("mark pending");
        assert!(marked, "リンク済みタスクは pending_push が立つ");
        let marked_link = link_for_number(&app, tp.project_id, 1).await;
        assert!(marked_link.pending_push);
        // push_task の条件付き更新は updated_at を版として見る。ここが進まないと
        // 「読み取った後に立った要求」を消してしまう。
        assert!(
            marked_link.updated_at > updated_at_before,
            "pending_push を立てたら updated_at も進む"
        );

        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task.id,
        )
        .await
        .expect("push changed");
        assert_eq!(
            patch_count(&mock_server).await,
            before_patches + 1,
            "変更は 1 回書き戻す"
        );
        assert!(
            !link_for_number(&app, tp.project_id, 1).await.pending_push,
            "書き戻し後は pending_push が消える"
        );

        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task.id,
        )
        .await
        .expect("push again");
        assert_eq!(
            patch_count(&mock_server).await,
            before_patches + 1,
            "同じ内容を二度書き戻さない"
        );

        // 書き戻した内容が webhook で返ってくる（GitHub → タスクのループ）
        let link = link_for_number(&app, tp.project_id, 1).await;
        let synced_before = link.synced_hash.clone();
        let updated_before = project_tasks(&app, tp.project_id)
            .await
            .remove(0)
            .updated_at;

        // 自分の PATCH の跳ね返りは updated_at が T_PUSH ちょうどで届く。ウォーターマークが
        // すでに T_PUSH なので、ハッシュ比較より前に時刻のガード（<=）で捨てられる。
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "edited",
                "issue": issue_json(1, "ログインできない（調査中）", Some("再現手順"), "closed", T_PUSH),
            }),
        )
        .await
        .expect("apply patch echo");
        assert_eq!(
            link_for_number(&app, tp.project_id, 1).await.updated_at,
            link.updated_at,
            "書き戻しと同じ時刻のイベントは何も書かずに捨てる"
        );

        let applied = apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "edited",
                "issue": issue_json(1, "ログインできない（調査中）", Some("再現手順"), "closed", T_ECHO),
            }),
        )
        .await
        .expect("apply echo event");
        assert!(applied, "イベントは処理される");
        assert_eq!(
            project_tasks(&app, tp.project_id)
                .await
                .remove(0)
                .updated_at,
            updated_before,
            "自分が書き戻した内容の跳ね返りではタスクを更新しない"
        );
        let after_echo = link_for_number(&app, tp.project_id, 1).await;
        assert_eq!(after_echo.synced_hash, synced_before);
        // 時刻のガードで捨てられたのではなく、ハッシュ一致の経路を通ったことを確かめる
        // （捨てられていれば T_PUSH のまま止まる）。
        assert_eq!(
            after_echo.github_updated_at.with_timezone(&chrono::Utc),
            T_ECHO
                .parse::<chrono::DateTime<chrono::Utc>>()
                .expect("parse T_ECHO"),
            "内容が同じイベントでも、より新しい時刻ならウォーターマークは進む"
        );
        // ここで版を進めないと、書き戻し中に同じ内容のイベントが入ったとき
        // push_task の条件付き更新が空振りせず、ウォーターマークを後退させる。
        assert!(
            after_echo.updated_at > link.updated_at,
            "ウォーターマークだけ進めるときも版を進める"
        );
        assert_issue_activities(&app, tp.project_id, 1, &["github_issue_imported"]).await;

        app.cleanup_user(owner.id).await;
    })
    .await;

    // 6. 遅延・再送された古いイベントは新しい内容を巻き戻さない
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");

        // Issue が open のままタイトルだけ編集されても、タスク固有のワークフロー状態は保持する。
        let in_progress_id = Uuid::new_v4();
        crate::common::insert_status(
            &app.state.db,
            in_progress_id,
            tp.project_id,
            "In Progress",
            "#888888",
            1,
            project_statuses::StatusCategory::Todo,
            false,
            false,
        )
        .await
        .expect("insert in-progress status");
        let task = project_tasks(&app, tp.project_id).await.remove(0);
        let mut task_active: tasks::ActiveModel = task.into();
        task_active.status_id = Set(in_progress_id);
        task_active
            .update(&app.state.db)
            .await
            .expect("set in-progress");

        // 新しいイベントでタイトルが変わる
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "edited",
                "issue": issue_json(1, "新しいタイトル", Some("再現手順"), "open", T_EVENT),
            }),
        )
        .await
        .expect("apply new event");
        assert_eq!(
            project_tasks(&app, tp.project_id).await[0].title,
            "新しいタイトル"
        );
        assert_eq!(
            project_tasks(&app, tp.project_id).await[0].status_id,
            in_progress_id,
            "open Issue の編集ではタスクのワークフロー状態を保持する"
        );

        // その後に届いた古いイベント（インポート時点より前の内容）は捨てられる
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "edited",
                "issue": issue_json(1, "古いタイトル", Some("昔の本文"), "open", T_STALE),
            }),
        )
        .await
        .expect("apply stale event");
        assert_eq!(
            project_tasks(&app, tp.project_id).await[0].title,
            "新しいタイトル",
            "古いイベントで巻き戻らない"
        );
        assert_issue_activities(
            &app,
            tp.project_id,
            1,
            &["github_issue_imported", "github_issue_synced"],
        )
        .await;

        app.cleanup_user(owner.id).await;
    }

    // 7. 連携解除（integration 削除）でリンクがカスケード削除され、別リポジトリへの再連携後に
    //    残った書き戻しジョブが走っても Issue を触らない
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        seed_statuses(&app, tp.project_id).await;
        let integration = insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");
        let task = project_tasks(&app, tp.project_id).await.remove(0);

        forge_integrations::Entity::delete_by_id(integration.id)
            .exec(&app.state.db)
            .await
            .expect("delete integration");

        let remaining = github_issue_links::Entity::find()
            .filter(github_issue_links::Column::ProjectId.eq(tp.project_id))
            .all(&app.state.db)
            .await
            .expect("query links");
        assert!(remaining.is_empty(), "連携解除でリンクも消える");

        // リンクが消えているので、残っていた書き戻しジョブが走っても GitHub を叩かない
        let before_patches = patch_count(&mock_server).await;
        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task.id,
        )
        .await
        .expect("push after unlink");
        assert_eq!(
            patch_count(&mock_server).await,
            before_patches,
            "解除後の書き戻しは no-op"
        );

        app.cleanup_user(owner.id).await;
    }

    // 8. 書き戻しより前に GitHub 側で起きた編集が、書き戻しの後に届いても巻き戻さない
    {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");

        // ローカルの変更を書き戻す。GitHub 側の updated_at は PATCH で T_PUSH まで進む
        let task = project_tasks(&app, tp.project_id).await.remove(0);
        let mut active: tasks::ActiveModel = task.clone().into();
        active.title = Set("ローカルで直した".into());
        active.update(&app.state.db).await.expect("update task");
        mark_pending_push(&app.state.db, task.id)
            .await
            .expect("mark pending");
        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task.id,
        )
        .await
        .expect("push");

        // 書き戻しより前（T_EVENT）に GitHub 側で起きていた編集の webhook が、遅れて届く
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "edited",
                "issue": issue_json(1, "GitHub 側の古い編集", Some("昔の本文"), "open", T_EVENT),
            }),
        )
        .await
        .expect("apply delayed event");

        assert_eq!(
            project_tasks(&app, tp.project_id).await[0].title,
            "ローカルで直した",
            "書き戻し前の編集が遅れて届いてもローカルの変更を巻き戻さない"
        );
        assert_eq!(
            link_for_number(&app, tp.project_id, 1)
                .await
                .github_updated_at
                .with_timezone(&chrono::Utc),
            T_PUSH
                .parse::<chrono::DateTime<chrono::Utc>>()
                .expect("parse T_PUSH"),
            "遅れて届いた古いイベントでウォーターマークを巻き戻さない"
        );

        app.cleanup_user(owner.id).await;
    }

    // 9. GET /tasks/{id}/forge の issue — 取り込み元と同期した開閉状態を返し、リンクが無ければ null
    // 1 つの async fn が大きく、debug ビルドでスタックが溢れるので別の future にする
    Box::pin(async {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let (todo_id, _) = seed_statuses(&app, tp.project_id).await;
        let integration = insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");
        let rows = project_tasks(&app, tp.project_id).await;
        let (open_task, closed_task) = (&rows[0], &rows[1]);

        app.login_session(&owner.email, &owner.password).await;
        let get_issue = |task_id: Uuid| {
            let path = format!(
                "/v1/tenants/{}/projects/{}/tasks/{task_id}/forge",
                tp.tenant_id, tp.project_id
            );
            let app = &app;
            async move {
                let response = app.get_with_session(&path).await;
                assert_eq!(response.status(), StatusCode::OK);
                let body: serde_json::Value = response.json().await.expect("forge response");
                body["issue"].clone()
            }
        };

        let issue = get_issue(open_task.id).await;
        assert_eq!(issue["host"], "github");
        assert_eq!(issue["repo_owner"], REPO_OWNER);
        assert_eq!(issue["repo_name"], REPO_NAME);
        assert_eq!(issue["number"], 1);
        assert_eq!(
            issue["html_url"],
            "https://github.com/acme/backend/issues/1"
        );
        assert_eq!(issue["state"], "open");
        assert_eq!(issue["pending_push"], false);
        let synced_at = |issue: &serde_json::Value| {
            issue["last_synced_at"]
                .as_str()
                .expect("last_synced_at")
                .parse::<chrono::DateTime<chrono::Utc>>()
                .expect("rfc3339")
        };
        let imported_at = synced_at(&issue);
        assert_eq!(
            get_issue(closed_task.id).await["state"],
            "closed",
            "closed で取り込んだ Issue は closed"
        );

        // Issue のクローズを webhook で同期すると closed になる
        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "closed",
                "issue": issue_json(1, "ログインできない", Some("再現手順"), "closed", T_EVENT),
            }),
        )
        .await
        .expect("apply closed event");
        let issue = get_issue(open_task.id).await;
        assert_eq!(issue["state"], "closed");
        let applied_at = synced_at(&issue);
        assert!(applied_at > imported_at, "webhook の適用で最終同期が進む");

        // タスク側で開き直すと反映待ちになり、書き戻した後は open になる
        // （書き戻しの跳ね返りはウォーターマークで捨てられるので、書き戻し側で控える）
        let task = project_tasks(&app, tp.project_id).await.remove(0);
        let mut active: tasks::ActiveModel = task.clone().into();
        active.status_id = Set(todo_id);
        active.update(&app.state.db).await.expect("reopen task");
        mark_pending_push(&app.state.db, task.id)
            .await
            .expect("mark pending");
        let issue = get_issue(task.id).await;
        assert_eq!(issue["pending_push"], true);
        assert_eq!(
            synced_at(&issue),
            applied_at,
            "タスクの編集で反映待ちが立っても、同期していないので最終同期は進まない"
        );
        assert_eq!(
            issue["state"], "closed",
            "書き戻すまでは GitHub 側の状態のまま"
        );
        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task.id,
        )
        .await
        .expect("push reopened");
        let issue = get_issue(task.id).await;
        assert_eq!(issue["pending_push"], false);
        assert_eq!(issue["state"], "open");
        assert!(synced_at(&issue) > applied_at, "書き戻しで最終同期が進む");

        // 連携を解除するとリンクごと消え、取り込んでいないタスクと同じく null
        forge_integrations::Entity::delete_by_id(integration.id)
            .exec(&app.state.db)
            .await
            .expect("delete integration");
        assert!(get_issue(task.id).await.is_null());

        app.reset_session_client();
        app.cleanup_user(owner.id).await;
    })
    .await;

    // Issue の本文の取り込みで説明文が上書きされたら、取り込み前の本文を版から戻せる
    // 1 つの async fn が大きく、debug ビルドでスタックが溢れるので別の future にする
    Box::pin(async {
        use entity::task_description_revisions;

        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        seed_statuses(&app, tp.project_id).await;
        insert_integration(&app, tp.project_id, owner.id).await;
        import_project(
            &app.state.db,
            &app.state.http_client,
            &github,
            tp.project_id,
        )
        .await
        .expect("import");
        let task_id = link_for_number(&app, tp.project_id, 1).await.task_id;

        apply_issue_event(
            &app.state.db,
            tp.project_id,
            &serde_json::json!({
                "action": "edited",
                "issue": issue_json(1, "ログインできない", Some("書き換えた本文"), "open", T_EVENT),
            }),
        )
        .await
        .expect("apply edited");

        let revisions = task_description_revisions::Entity::find()
            .filter(task_description_revisions::Column::TaskId.eq(task_id))
            .order_by_desc(task_description_revisions::Column::CreatedAt)
            .all(&app.state.db)
            .await
            .expect("query revisions");
        let bodies: Vec<(&str, Option<Uuid>)> = revisions
            .iter()
            .map(|r| (r.body.as_str(), r.editor_id))
            .collect();
        assert_eq!(bodies, [("書き換えた本文", None), ("再現手順", None)]);

        // 取り込みの途中で利用者が説明を書き換えて元の版を消しても、取り込みが古い本文を
        // 版に補完し直さない（取り込みはタスク行をロックしてから説明文を読む）
        // 1 つの future が大きくなるとスタックが溢れるので、ここも別の future にする
        let deleted_id = revisions[0].id;
        Box::pin(async {
            use sea_orm::{QuerySelect, TransactionTrait, sea_query::LockType};
            let user_txn = app.state.db.begin().await.expect("begin user txn");
            let locked = tasks::Entity::find_by_id(task_id)
                .lock(LockType::Update)
                .one(&user_txn)
                .await
                .expect("lock task")
                .expect("task");
            let db = app.state.db.clone();
            let project_id = tp.project_id;
            let sync = tokio::spawn(async move {
                apply_issue_event(
                    &db,
                    project_id,
                    &serde_json::json!({
                        "action": "edited",
                        "issue": issue_json(1, "ログインできない", Some("取り込みの本文"), "open", T_PUSH),
                    }),
                )
                .await
            });
            // 取り込みがタスク行のロック待ちに入るまで待つ
            let mut waiting = false;
            for _ in 0..100 {
                let row = app
                    .state
                    .db
                    .query_one_raw(Statement::from_string(
                        DatabaseBackend::Postgres,
                        "SELECT count(*) AS n FROM pg_stat_activity WHERE wait_event_type = 'Lock'",
                    ))
                    .await
                    .expect("pg_stat_activity")
                    .expect("row");
                if row.try_get::<i64>("", "n").expect("n") > 0 {
                    waiting = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            assert!(waiting, "取り込みがタスク行のロックを待つ");
            let before_at = locked.updated_at;
            let mut active: tasks::ActiveModel = locked.into();
            active.description = Set(Some("利用者の本文".into()));
            active.updated_at = Set(chrono::Utc::now().into());
            active.update(&user_txn).await.expect("user edit");
            backend::utils::task_description_revisions::record(
                &user_txn,
                task_id,
                Some("書き換えた本文"),
                before_at,
                Some("利用者の本文"),
                Some(owner.id),
            )
            .await
            .expect("record user edit");
            backend::utils::task_description_revisions::delete(&user_txn, task_id, deleted_id)
                .await
                .expect("delete revision");
            user_txn.commit().await.expect("commit user txn");
            sync.await.expect("join").expect("apply during edit");

            let bodies: Vec<String> = task_description_revisions::Entity::find()
                .filter(task_description_revisions::Column::TaskId.eq(task_id))
                .order_by_desc(task_description_revisions::Column::CreatedAt)
                .all(&app.state.db)
                .await
                .expect("query revisions")
                .into_iter()
                .map(|r| r.body)
                .collect();
            assert_eq!(
                bodies,
                ["取り込みの本文", "利用者の本文", "再現手順"],
                "消した版の本文が取り込みで戻らない"
            );
        })
        .await;

        app.cleanup_user(owner.id).await;
    })
    .await;

    // 10. 書き戻しと解除の直列化（suite の future が大きくなりすぎるので別の関数にする）
    Box::pin(push_and_disconnect_are_serialized(
        &app,
        &mock_server,
        &github,
    ))
    .await;

    // 11. ステータスの分類の変更で完了が変わったタスクは、Issue の開閉も書き戻す
    Box::pin(status_category_change_pushes_issue_state(
        &app,
        &mock_server,
        &github,
    ))
    .await;

    // 12. 閉じた Issue の反映と取り込みは、既定の完了の分類の変更と重なっても付け替わった先へ入る
    Box::pin(closed_issue_follows_the_reassigned_default_done_status(
        &app,
    ))
    .await;

    // 13. 直らない失敗では書き戻しの要求を下ろし、一時的な失敗では残す
    Box::pin(permanent_push_failures_drop_the_request(
        &app,
        &mock_server,
        &github,
    ))
    .await;
}

/// 再試行しても直らない応答では要求を下ろし（残すとスイープが 5 分ごとに積み直し続ける）、
/// レート制限と相手の障害では残す（TASK-874）
async fn permanent_push_failures_drop_the_request(
    app: &TestApp,
    mock_server: &MockServer,
    github: &common::settings::GithubAppSettings,
) {
    let message = |status: u16, message: &str| {
        ResponseTemplate::new(status).set_body_json(serde_json::json!({ "message": message }))
    };
    let archived = "Repository was archived so is read-only.";
    // （場合の名、応答、要求が下りるか）
    let cases = [
        ("404", message(404, "Not Found"), true),
        ("410", message(410, "This issue was deleted"), true),
        (
            "422",
            ResponseTemplate::new(422).set_body_json(serde_json::json!({
                "message": "Validation Failed",
                "errors": [{
                    "resource": "Issue",
                    "code": "custom",
                    "field": "body",
                    "message": "body is too long (maximum is 65536 characters)"
                }]
            })),
            true,
        ),
        (
            "422 + 連続した書き込みの制限",
            ResponseTemplate::new(422).set_body_json(serde_json::json!({
                "message": "Validation Failed",
                "errors": [{
                    "resource": "Issue",
                    "code": "custom",
                    "field": "body",
                    "message": "was submitted too quickly"
                }]
            })),
            false,
        ),
        (
            "403 + retry-after",
            message(403, "Forbidden").insert_header("retry-after", "60"),
            false,
        ),
        (
            "403 + 一次制限の使い切り",
            message(403, "Forbidden")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", "1893456000"),
            false,
        ),
        (
            "403 + 二次制限の本文",
            message(
                403,
                "You have exceeded a secondary rate limit. Please wait a few minutes before you try again.",
            ),
            false,
        ),
        ("429", message(429, "Too Many Requests"), false),
        ("503", message(503, "Service Unavailable"), false),
        // 最後に置く。下りた後の保存し直しをこのタスクで確かめる
        ("403", message(403, archived), true),
    ];

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    seed_statuses(app, tp.project_id).await;
    insert_integration(app, tp.project_id, owner.id).await;
    import_project(&app.state.db, &app.state.http_client, github, tp.project_id)
        .await
        .expect("import");
    let imported = link_for_number(app, tp.project_id, 1).await;
    let task_id = imported.task_id;
    let save_title = |title: String| async move {
        let task = tasks::Entity::find_by_id(task_id)
            .one(&app.state.db)
            .await
            .expect("query task")
            .expect("task");
        let mut active: tasks::ActiveModel = task.into();
        active.title = Set(title);
        active.update(&app.state.db).await.expect("update task");
        assert!(
            mark_pending_push(&app.state.db, task_id)
                .await
                .expect("mark pending")
        );
    };
    let push = || {
        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task_id,
        )
    };

    for (name, response, dropped) in cases {
        save_title(format!("書き戻せない変更（{name}）")).await;
        Mock::given(method("PATCH"))
            .and(path_regex(r"^/repos/acme/backend/issues/\d+$"))
            .respond_with(response)
            .up_to_n_times(1)
            .with_priority(1)
            .mount(mock_server)
            .await;
        let before_patches = patch_count(mock_server).await;

        let pushed = push().await;
        assert_eq!(pushed.is_ok(), dropped, "{name}: {pushed:?}");
        assert_eq!(
            patch_count(mock_server).await,
            before_patches + 1,
            "{name}: PATCH は 1 回"
        );
        let link = link_for_number(app, tp.project_id, 1).await;
        assert_eq!(link.pending_push, !dropped, "{name}");
        assert_eq!(
            link.synced_hash, imported.synced_hash,
            "{name}: 書けていないので同期済みにしない"
        );
        let swept = service::github::sync::find_pending_push_tasks(&app.state.db)
            .await
            .expect("find pending");
        assert_eq!(swept.contains(&task_id), !dropped, "{name}: スイープの対象");
        if dropped {
            // 同じ保存で積まれていた後のジョブは、下りた要求を PATCH し直さない
            let before_patches = patch_count(mock_server).await;
            push().await.expect("a later job after a dropped request");
            assert_eq!(
                patch_count(mock_server).await,
                before_patches,
                "{name}: 下りた要求は送り直さない"
            );
        }
    }

    // 下りた後でも、保存し直せば書き戻す
    save_title("保存し直した題".into()).await;
    let before_patches = patch_count(mock_server).await;
    push().await.expect("push after a dropped request");
    assert_eq!(patch_count(mock_server).await, before_patches + 1);
    let link = link_for_number(app, tp.project_id, 1).await;
    assert!(!link.pending_push);
    assert_ne!(link.synced_hash, imported.synced_hash);

    app.cleanup_user(owner.id).await;
}

/// 閉じた Issue の反映と取り込みを、既定の完了を未完了に変える操作と重ねると、付け替わった先の
/// 完了ステータスへ入る（TASK-780）
async fn closed_issue_follows_the_reassigned_default_done_status(app: &TestApp) {
    for import in [false, true] {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let (_, done_id) = seed_statuses(app, tp.project_id).await;
        let done_b = crate::common::insert_status(
            &app.state.db,
            Uuid::new_v4(),
            tp.project_id,
            "Done B",
            "#888888",
            2,
            project_statuses::StatusCategory::Done,
            false,
            false,
        )
        .await
        .expect("insert status")
        .id;
        insert_integration(app, tp.project_id, owner.id).await;
        let event = |action: &str, number: i32, state: &str, at: &str| {
            serde_json::json!({
                "action": action,
                "issue": issue_json(number, "Issue", None, state, at),
            })
        };
        // 既定の完了に居る別のタスク。分類の変更はこの行を取るところで止まる
        assert!(
            apply_issue_event(
                &app.state.db,
                tp.project_id,
                &event("closed", 2, "closed", T_EVENT)
            )
            .await
            .expect("apply held")
        );
        let held = link_for_number(app, tp.project_id, 2).await.task_id;
        if !import {
            assert!(
                apply_issue_event(
                    &app.state.db,
                    tp.project_id,
                    &event("opened", 1, "open", T_EVENT)
                )
                .await
                .expect("apply opened")
            );
        }
        // 開いたときより新しい内容にする（同じ時刻の再送は捨てられる）
        let closed = event("closed", 1, "closed", T_PUSH);
        let (changed, applied) = crate::task_update_concurrency_integration::overlap(
            app,
            held,
            || {
                crate::task_update_concurrency_integration::change_category(
                    app,
                    tp.project_id,
                    done_id,
                    "todo",
                )
            },
            || apply_issue_event(&app.state.db, tp.project_id, &closed),
        )
        .await;
        changed.expect("category change");
        assert!(applied.expect("apply closed"), "import={import}");
        let task_id = link_for_number(app, tp.project_id, 1).await.task_id;
        let task = tasks::Entity::find_by_id(task_id)
            .one(&app.state.db)
            .await
            .expect("query task")
            .expect("task");
        assert_eq!(task.status_id, done_b, "import={import}");
        assert!(task.completed_at.is_some(), "import={import}");
        assert_eq!(
            crate::task_update_concurrency_integration::mismatched_completion(app, tp.project_id)
                .await,
            0,
            "import={import}"
        );
        app.cleanup_user(owner.id).await;
    }
}

/// 分類の変更の後に書き戻すと、PATCH の `state` が完了に合わせて変わる
async fn status_category_change_pushes_issue_state(
    app: &TestApp,
    mock_server: &MockServer,
    github: &common::settings::GithubAppSettings,
) {
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let (todo_id, _done_id) = seed_statuses(app, tp.project_id).await;
    insert_integration(app, tp.project_id, owner.id).await;
    import_project(&app.state.db, &app.state.http_client, github, tp.project_id)
        .await
        .expect("import");
    let task_id = link_for_number(app, tp.project_id, 1).await.task_id;

    for (category, state) in [("done", "closed"), ("todo", "open")] {
        // payload クレートに依存しないよう、API と同じ JSON から作る
        let request = serde_json::from_value(serde_json::json!({ "category": category }))
            .expect("update status request");
        let (_, _, pushed) =
            service::statuses::update_status(&app.state.db, tp.project_id, todo_id, request)
                .await
                .expect("change category");
        assert_eq!(pushed, vec![task_id]);
        assert!(link_for_number(app, tp.project_id, 1).await.pending_push);
        let before_patches = patch_count(mock_server).await;
        push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task_id,
        )
        .await
        .expect("push");
        assert_eq!(patch_count(mock_server).await, before_patches + 1);
        let patch = mock_server
            .received_requests()
            .await
            .expect("received requests")
            .into_iter()
            .rev()
            .find(|r| r.method == wiremock::http::Method::PATCH)
            .expect("patch");
        let body: serde_json::Value = serde_json::from_slice(&patch.body).expect("patch body");
        assert_eq!(body["state"], state, "{body}");
        assert!(!link_for_number(app, tp.project_id, 1).await.pending_push);
    }

    app.cleanup_user(owner.id).await;
}

/// 解除が先に確定したら PATCH せず、書き戻しが先なら解除が待つ。
async fn push_and_disconnect_are_serialized(
    app: &TestApp,
    mock_server: &MockServer,
    github: &common::settings::GithubAppSettings,
) {
    for disconnect_first in [true, false] {
        use sea_orm::TransactionTrait;
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        seed_statuses(app, tp.project_id).await;
        let integration = insert_integration(app, tp.project_id, owner.id).await;
        import_project(&app.state.db, &app.state.http_client, github, tp.project_id)
            .await
            .expect("import");
        let task_id = link_for_number(app, tp.project_id, 1).await.task_id;
        let task = tasks::Entity::find_by_id(task_id)
            .one(&app.state.db)
            .await
            .expect("query task")
            .expect("task");
        let mut active: tasks::ActiveModel = task.into();
        active.title = Set("解除と競る書き戻し".into());
        active.update(&app.state.db).await.expect("update task");
        mark_pending_push(&app.state.db, task_id)
            .await
            .expect("mark pending");
        let before_patches = patch_count(mock_server).await;
        let push = push_task(
            &app.state.db,
            &app.state.http_client,
            &app.state.settings,
            task_id,
        );

        if disconnect_first {
            let txn = app.state.db.begin().await.expect("begin");
            forge_integrations::Entity::delete_by_id(integration.id)
                .exec(&txn)
                .await
                .expect("delete integration");
            let (pushed, ()) = tokio::join!(push, async {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                txn.commit().await.expect("commit disconnect");
            });
            pushed.expect("push");
            assert_eq!(
                patch_count(mock_server).await,
                before_patches,
                "解除した旧リポジトリへ書かない"
            );
        } else {
            Mock::given(method("PATCH"))
                .and(path_regex(r"^/repos/acme/backend/issues/\d+$"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(issue_json(1, "書き戻し後", None, "open", T_PUSH))
                        .set_delay(std::time::Duration::from_millis(1500)),
                )
                .up_to_n_times(1)
                .with_priority(1)
                .mount(mock_server)
                .await;
            let db = app.state.db.clone();
            let (pushed, waited) = tokio::join!(push, async {
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                let started = std::time::Instant::now();
                forge_integrations::Entity::delete_by_id(integration.id)
                    .exec(&db)
                    .await
                    .expect("delete integration");
                started.elapsed()
            });
            pushed.expect("push");
            assert!(
                waited >= std::time::Duration::from_millis(900),
                "解除は書き戻しの完了を待つ（{waited:?}）"
            );
            assert_eq!(patch_count(mock_server).await, before_patches + 1);
        }

        app.cleanup_user(owner.id).await;
    }
}
