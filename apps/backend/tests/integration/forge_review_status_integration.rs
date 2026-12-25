//! TASK-611: レビュー可能な PR は実装対象のみを前方へ移す。古いイベント・再送・完了・言及は移さない。
use crate::common::TestApp;
use crate::forge_branches_commit_sync_integration::{api_commits, mount_page};
use crate::forge_commit_links_integration::{
    insert_project, insert_status, insert_task, job_state, setup,
};
use crate::forge_pull_request_links_integration::{
    deliver, github_mock, links, mount_github_defaults, pr_payload, pr_row,
};
use entity::{forge_pull_request_roles, project_statuses, task_activities, tasks};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait,
    PaginatorTrait, QueryFilter, Statement,
};
use uuid::Uuid;

async fn review_status(
    app: &TestApp,
    project_id: Uuid,
    name: &str,
    position: i16,
    done: bool,
) -> Uuid {
    crate::common::insert_status(
        &app.state.db,
        Uuid::new_v4(),
        project_id,
        name,
        "#a855f7",
        position,
        if done {
            project_statuses::StatusCategory::Done
        } else if name == "Review" {
            project_statuses::StatusCategory::Review
        } else if name == "Progress" {
            project_statuses::StatusCategory::InProgress
        } else {
            project_statuses::StatusCategory::Todo
        },
        false,
        done,
    )
    .await
    .unwrap()
    .id
}
async fn status(app: &TestApp, task_id: Uuid) -> Uuid {
    tasks::Entity::find_by_id(task_id)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .status_id
}
fn clear_mock() {
    // SAFETY: このファイルの全テストは serial で実行する。
    unsafe {
        std::env::remove_var("GITHUB_API_BASE_URL");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn ready_for_review_moves_implementations_and_not_mentions_or_finished_tasks() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let qa = review_status(&app, fx.tp.project_id, "QA", 3, false).await;
    let done = review_status(&app, fx.tp.project_id, "Done", 4, true).await;
    let mut ids = Vec::new();
    for seq in 1..=7 {
        let initial = match seq {
            4 => qa,
            5 => done,
            6 => review,
            _ => fx.status_id,
        };
        ids.push(insert_task(&app, fx.tp.project_id, initial, fx.owner_id, seq).await);
    }
    let body = format!(
        "Closes {0}-1\n{0}-2\nCloses {0}-3\nCloses {0}-4\nCloses {0}-5\nCloses {0}-6\n{0}-7",
        fx.key
    );
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        611,
        "draft",
        Some(&body),
        "2026-12-01T10:00:00Z",
    );
    event["pull_request"]["draft"] = true.into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, ids[0]).await, fx.status_id);
    let pr = pr_row(&app, fx.tp.project_id, 611).await;
    for (index, role) in [
        (2, forge_pull_request_roles::PullRequestRole::Mention),
        (6, forge_pull_request_roles::PullRequestRole::Implementation),
    ] {
        forge_pull_request_roles::ActiveModel {
            pull_request_id: Set(pr.id),
            task_id: Set(ids[index]),
            role: Set(role),
            set_by: Set(Some(fx.owner_id)),
            created_at: Set(chrono::Utc::now().into()),
            updated_at: Set(chrono::Utc::now().into()),
        }
        .insert(&app.state.db)
        .await
        .unwrap();
    }
    event["action"] = "ready_for_review".into();
    event["pull_request"]["draft"] = false.into();
    event["pull_request"]["updated_at"] = "2026-12-01T10:00:01Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    for (index, expected) in [review, fx.status_id, fx.status_id, qa, done, review, review]
        .into_iter()
        .enumerate()
    {
        assert_eq!(status(&app, ids[index]).await, expected, "task {index}");
    }
    let activities = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.is_in(ids.clone()))
        .filter(task_activities::Column::EventType.eq("status_changed"))
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(activities.len(), 2);
    assert!(activities.iter().all(|activity| activity.user_id.is_none()));
    // 別配信で同じイベントを再送しても、既にレビュー待ちなので履歴は増えない。
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{method, path},
    };
    Mock::given(method("GET"))
        .and(path("/repos/acme/backend/pulls/611"))
        .respond_with(ResponseTemplate::new(200).set_body_json(event["pull_request"].clone()))
        .mount(&_mock)
        .await;
    deliver(&app, &fx, &event).await.unwrap();
    let repeated = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.is_in(ids))
        .filter(task_activities::Column::EventType.eq("status_changed"))
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(repeated.len(), 2);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

#[tokio::test]
#[serial_test::serial]
async fn review_opened_uses_each_tasks_project_and_skips_missing_review_and_old_events() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let other_project = insert_project(&app, fx.tp.tenant_id, "REV").await;
    let other_todo = insert_status(&app, other_project).await;
    let other_task = insert_task(&app, other_project, other_todo, fx.owner_id, 1).await;
    let body = format!("Closes {}-1\nCloses REV-1", fx.key);
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        612,
        "ready",
        Some(&body),
        "2026-12-01T11:00:00Z",
    );
    event["pull_request"]["draft"] = false.into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, review);
    assert_eq!(status(&app, other_task).await, other_todo);
    let other_review = review_status(&app, other_project, "Review", 2, false).await;
    event["action"] = "converted_to_draft".into();
    event["pull_request"]["draft"] = true.into();
    event["pull_request"]["updated_at"] = "2026-12-01T11:00:00.500Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    event["pull_request"]["draft"] = false.into();
    event["action"] = "ready_for_review".into();
    event["pull_request"]["updated_at"] = "2026-12-01T11:00:01Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, other_task).await, other_review);
    // 後続イベントの後に届いた古いレビュー依頼は、手で戻したタスクを動かさない。
    event["action"] = "edited".into();
    event["pull_request"]["updated_at"] = "2026-12-01T11:00:03Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    let mut active: tasks::ActiveModel = tasks::Entity::find_by_id(task)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    active.status_id = Set(fx.status_id);
    active.update(&app.state.db).await.unwrap();
    event["action"] = "ready_for_review".into();
    event["pull_request"]["updated_at"] = "2026-12-01T11:00:02Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, fx.status_id);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

#[tokio::test]
#[serial_test::serial]
async fn review_rechecks_current_draft_and_ignores_closed_deleted_and_archived() {
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{method, path},
    };
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let archived = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;
    let deleted = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 3).await;
    for (id, is_archived) in [(archived, true), (deleted, false)] {
        let mut active: tasks::ActiveModel = tasks::Entity::find_by_id(id)
            .one(&app.state.db)
            .await
            .unwrap()
            .unwrap()
            .into();
        if is_archived {
            active.is_archived = Set(true);
        } else {
            active.deleted_at = Set(Some(chrono::Utc::now().into()));
        }
        active.update(&app.state.db).await.unwrap();
    }
    let body = format!("Closes {0}-1\nCloses {0}-2\nCloses {0}-3", fx.key);
    let mut event = pr_payload(
        fx.installation_id,
        "closed",
        613,
        "ready",
        Some(&body),
        "2026-12-01T12:00:00Z",
    );
    event["pull_request"]["draft"] = false.into();
    deliver(&app, &fx, &event).await.unwrap();
    // 同じ秒のレビュー依頼でも、API の現在状態がドラフトなら移さない。
    let mut current = event["pull_request"].clone();
    current["state"] = "open".into();
    current["draft"] = true.into();
    Mock::given(method("GET"))
        .and(path("/repos/acme/backend/pulls/613"))
        .respond_with(ResponseTemplate::new(200).set_body_json(current))
        .mount(&mock)
        .await;
    event["action"] = "ready_for_review".into();
    event["pull_request"]["state"] = "open".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, fx.status_id);
    event["pull_request"]["updated_at"] = "2026-12-01T12:00:01Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, review);
    assert_eq!(status(&app, archived).await, fx.status_id);
    assert_eq!(status(&app, deleted).await, fx.status_id);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

#[tokio::test]
#[serial_test::serial]
async fn newer_snapshot_observes_draft_release_before_delayed_ready_event() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let title = format!("Implementation ({}-1)", fx.key);
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        614,
        &title,
        None,
        "2026-12-01T13:00:00Z",
    );
    event["pull_request"]["draft"] = true.into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, fx.status_id);
    // ready_for_review より後の更新が先に届いても、draft の変化をここで拾う。
    event["action"] = "synchronize".into();
    event["pull_request"]["draft"] = false.into();
    event["pull_request"]["updated_at"] = "2026-12-01T13:00:02Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, review);
    let mut active: tasks::ActiveModel = tasks::Entity::find_by_id(task)
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    active.status_id = Set(fx.status_id);
    active.update(&app.state.db).await.unwrap();
    event["action"] = "ready_for_review".into();
    event["pull_request"]["updated_at"] = "2026-12-01T13:00:01Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, fx.status_id);
    event["action"] = "edited".into();
    event["pull_request"]["updated_at"] = "2026-12-01T13:00:03Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, fx.status_id);
    // 旧データの draft=NULL は通常の更新ではタスクを移さない。
    let legacy = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;
    let legacy_title = format!("Implementation ({}-2)", fx.key);
    let mut old = pr_payload(
        fx.installation_id,
        "edited",
        615,
        &legacy_title,
        None,
        "2026-12-01T14:00:00Z",
    );
    deliver(&app, &fx, &old).await.unwrap();
    old["pull_request"]["draft"] = false.into();
    old["pull_request"]["updated_at"] = "2026-12-01T14:00:01Z".into();
    // NULL から false になる最初の通常更新では動かない。
    deliver(&app, &fx, &old).await.unwrap();
    assert_eq!(status(&app, legacy).await, fx.status_id);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

#[tokio::test]
#[serial_test::serial]
async fn draft_creation_advances_only_implementations_and_never_moves_tasks_back() {
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{method, path},
    };
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let progress = review_status(&app, fx.tp.project_id, "Progress", 1, false).await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let done = review_status(&app, fx.tp.project_id, "Done", 3, true).await;
    let mut ids = Vec::new();
    for (index, initial) in [fx.status_id, fx.status_id, review, done]
        .into_iter()
        .enumerate()
    {
        ids.push(
            insert_task(
                &app,
                fx.tp.project_id,
                initial,
                fx.owner_id,
                (index + 1) as i32,
            )
            .await,
        );
    }
    let body = format!("Closes {0}-1\n{0}-2\nCloses {0}-3\nCloses {0}-4", fx.key);
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        616,
        "draft",
        Some(&body),
        "2026-12-01T15:00:00Z",
    );
    // 古いジョブに相当する、ドラフト状態不明の初回観測では動かさない。
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, ids[0]).await, fx.status_id);
    event["pull_request"]["draft"] = true.into();
    event["pull_request"]["updated_at"] = "2026-12-01T15:00:01Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    for (id, expected) in ids.iter().zip([progress, fx.status_id, review, done]) {
        assert_eq!(status(&app, *id).await, expected);
    }
    Mock::given(method("GET"))
        .and(path("/repos/acme/backend/pulls/616"))
        .respond_with(ResponseTemplate::new(200).set_body_json(event["pull_request"].clone()))
        .mount(&mock)
        .await;
    deliver(&app, &fx, &event).await.unwrap();
    let activities = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(ids[0]))
        .filter(task_activities::Column::EventType.eq("status_changed"))
        .all(&app.state.db)
        .await
        .unwrap();
    assert_eq!(activities.len(), 1);
    event["action"] = "ready_for_review".into();
    event["pull_request"]["draft"] = false.into();
    event["pull_request"]["updated_at"] = "2026-12-01T15:00:02Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, ids[0]).await, review);
    let mut active: tasks::ActiveModel = tasks::Entity::find_by_id(ids[0])
        .one(&app.state.db)
        .await
        .unwrap()
        .unwrap()
        .into();
    active.status_id = Set(fx.status_id);
    active.update(&app.state.db).await.unwrap();
    event["action"] = "converted_to_draft".into();
    event["pull_request"]["draft"] = true.into();
    event["pull_request"]["updated_at"] = "2026-12-01T15:00:03Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, ids[0]).await, fx.status_id);
    assert_eq!(status(&app, ids[2]).await, review);
    // 先にレビュー依頼を処理した後、古いドラフト作成が届いても後退しない。
    event["action"] = "opened".into();
    event["pull_request"]["updated_at"] = "2026-12-01T15:00:01Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, ids[0]).await, fx.status_id);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 同じ区分のステータスが複数あるときは、区分の中で並び順が最初のステータスへ動かす（TASK-703）。
/// 修正前は作業中・レビュー待ちをプロジェクトに 1 つしか持てなかった。
#[tokio::test]
#[serial_test::serial]
async fn several_statuses_of_a_category_move_tasks_to_the_first_by_position() {
    use project_statuses::StatusCategory::{InProgress, Review};
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    let mut by_name = std::collections::HashMap::new();
    // 並び順が先の方を後から入れる。作成順や id ではなく position で選ぶことを見る
    for (name, position, category) in [
        ("Coding", 2, InProgress),
        ("Started", 1, InProgress),
        ("QA", 4, Review),
        ("Review", 3, Review),
    ] {
        let id = Uuid::new_v4();
        crate::common::insert_status(
            &app.state.db,
            id,
            fx.tp.project_id,
            name,
            "#a855f7",
            position,
            category,
            false,
            false,
        )
        .await
        .unwrap();
        by_name.insert(name, id);
    }
    let fresh = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    // 対照: 移動先より後ろに居るタスクは、同じ区分でも引き戻さない
    let in_qa = insert_task(&app, fx.tp.project_id, by_name["QA"], fx.owner_id, 2).await;
    let body = format!("Closes {0}-1\nCloses {0}-2", fx.key);
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        703,
        "draft",
        Some(&body),
        "2026-12-01T10:00:00Z",
    );
    event["pull_request"]["draft"] = true.into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, fresh).await, by_name["Started"]);
    assert_eq!(status(&app, in_qa).await, by_name["QA"]);

    event["action"] = "ready_for_review".into();
    event["pull_request"]["draft"] = false.into();
    event["pull_request"]["updated_at"] = "2026-12-01T10:00:01Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, fresh).await, by_name["Review"]);
    assert_eq!(status(&app, in_qa).await, by_name["QA"]);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// レビュー待ちの先頭のステータスを完了に変える操作と重ねると、そこへは移らず、変更後の
/// レビュー待ちの先頭へ移る（TASK-780）
#[tokio::test]
#[serial_test::serial]
async fn ready_for_review_overlapping_a_category_change_skips_the_status_that_became_done() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let qa = crate::common::insert_status(
        &app.state.db,
        Uuid::new_v4(),
        fx.tp.project_id,
        "QA",
        "#a855f7",
        3,
        project_statuses::StatusCategory::Review,
        false,
        false,
    )
    .await
    .unwrap()
    .id;
    review_status(&app, fx.tp.project_id, "Done", 4, true).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let held = insert_task(&app, fx.tp.project_id, review, fx.owner_id, 2).await;
    let body = format!("Closes {}-1", fx.key);
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        704,
        "draft",
        Some(&body),
        "2026-12-01T10:00:00Z",
    );
    event["pull_request"]["draft"] = true.into();
    deliver(&app, &fx, &event).await.unwrap();
    event["action"] = "ready_for_review".into();
    event["pull_request"]["draft"] = false.into();
    event["pull_request"]["updated_at"] = "2026-12-01T10:00:01Z".into();

    let (changed, delivered) = crate::task_update_concurrency_integration::overlap(
        &app,
        held,
        || {
            crate::task_update_concurrency_integration::change_category(
                &app,
                fx.tp.project_id,
                review,
                "done",
            )
        },
        || deliver(&app, &fx, &event),
    )
    .await;
    changed.expect("category change");
    delivered.unwrap();
    assert_eq!(status(&app, task).await, qa);
    assert_eq!(
        crate::task_update_concurrency_integration::mismatched_completion(&app, fx.tp.project_id)
            .await,
        0
    );
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// レビュー待ちへの移動はタスク行を `FOR NO KEY UPDATE` で取る。大きい ID の行で止めた間、先に取った
/// 小さい ID の行も外部キーの検査（`KEY SHARE`）は待たずに取れ、書き込みは待つ（修正前は検査も待たされた）
#[tokio::test]
#[serial_test::serial]
async fn ready_for_review_holding_task_rows_does_not_block_foreign_key_checks() {
    use crate::sprints_integration::{hold, task_row_lockable};

    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    review_status(&app, fx.tp.project_id, "Done", 4, true).await;
    let first = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let second = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 2).await;
    let (low, high) = if first < second {
        (first, second)
    } else {
        (second, first)
    };
    let body = format!("Closes {0}-1\nCloses {0}-2", fx.key);
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        782,
        "draft",
        Some(&body),
        "2026-12-01T10:00:00Z",
    );
    event["pull_request"]["draft"] = true.into();
    deliver(&app, &fx, &event).await.unwrap();
    event["action"] = "ready_for_review".into();
    event["pull_request"]["draft"] = false.into();
    event["pull_request"]["updated_at"] = "2026-12-01T10:00:01Z".into();

    let (holder, pid) = hold(&app, "SELECT id FROM tasks WHERE id = $1 FOR UPDATE", high).await;
    let (delivered, (key_share, no_key_update)) = tokio::time::timeout(
        crate::task_update_concurrency_integration::FINISH_TIMEOUT,
        async {
            tokio::join!(deliver(&app, &fx, &event), async {
                crate::task_update_concurrency_integration::wait_blocked(&app, pid, 1).await;
                let probes = (
                    task_row_lockable(&app, low, "FOR KEY SHARE").await,
                    task_row_lockable(&app, low, "FOR NO KEY UPDATE").await,
                );
                holder.commit().await.expect("release");
                probes
            })
        },
    )
    .await
    .expect("delivery finishes");
    assert!(
        key_share,
        "外部キーの検査はレビュー待ちへの移動が持つ行を待たない"
    );
    assert!(!no_key_update, "書き込みどうしは直列のまま");
    delivered.unwrap();
    assert_eq!(status(&app, low).await, review);
    assert_eq!(status(&app, high).await, review);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// フォークの PR と head のリポジトリが分からない PR は、リンクだけを付けてステータスを動かさない（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn fork_pull_request_links_but_does_not_move_tasks() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    review_status(&app, fx.tp.project_id, "Progress", 1, false).await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let body = format!("Closes {}-1", fx.key);
    let fork = serde_json::json!({ "name": "backend", "owner": { "login": "outsider" } });
    let mut linked = 0;
    for (number, head_repo, draft) in [
        (875, fork.clone(), false),
        (876, fork, true),
        // フォークが消えた PR
        (877, serde_json::Value::Null, false),
        (878, serde_json::Value::Null, true),
    ] {
        let mut event = pr_payload(
            fx.installation_id,
            "opened",
            number,
            "from a fork",
            Some(&body),
            "2026-12-01T10:00:00Z",
        );
        event["pull_request"]["head"]["repo"] = head_repo;
        event["pull_request"]["draft"] = draft.into();
        deliver(&app, &fx, &event).await.unwrap();
        linked += 1;
        assert_eq!(
            links(&app, task).await,
            vec![("body".to_owned(), true); linked],
            "#{number} のリンクは付く"
        );
        assert_eq!(status(&app, task).await, fx.status_id, "#{number} opened");
        event["action"] = "ready_for_review".into();
        event["pull_request"]["draft"] = false.into();
        event["pull_request"]["updated_at"] = "2026-12-01T10:00:01Z".into();
        deliver(&app, &fx, &event).await.unwrap();
        assert_eq!(
            status(&app, task).await,
            fx.status_id,
            "#{number} ready_for_review"
        );
    }
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 作者の権限の API の応答を差し替える（既定の `write` より優先する）。`login` は符号化した形で渡す
async fn mount_permission(
    server: &wiremock::MockServer,
    login: &str,
    response: wiremock::ResponseTemplate,
) {
    use wiremock::matchers::{method, path};
    wiremock::Mock::given(method("GET"))
        .and(path(format!(
            "/repos/acme/backend/collaborators/{login}/permission"
        )))
        .respond_with(response)
        .mount(server)
        .await;
}

async fn permission_requests(server: &wiremock::MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .map(|request| request.url.path().to_owned())
        .filter(|path| path.ends_with("/permission"))
        .collect()
}

/// 同じリポジトリの PR でも、作者に write 権限が無い・聞けないときは、リンクだけを付けて動かさない（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn author_without_write_permission_links_but_does_not_move_tasks() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let progress = review_status(&app, fx.tp.project_id, "Progress", 1, false).await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let body = format!("Closes {}-1", fx.key);
    let read = ResponseTemplate::new(200)
        .set_body_json(serde_json::json!({ "permission": "read", "role_name": "triage" }));
    mount_permission(&mock, "reader", read).await;
    mount_permission(&mock, "dependabot%5Bbot%5D", ResponseTemplate::new(404)).await;
    mount_permission(&mock, "hidden", ResponseTemplate::new(403)).await;
    let mut asked = Vec::new();
    for (number, login, encoded) in [
        (880, "reader", "reader"),
        (881, "dependabot[bot]", "dependabot%5Bbot%5D"),
        (882, "hidden", "hidden"),
    ] {
        let mut event = pr_payload(
            fx.installation_id,
            "opened",
            number,
            "existing branches",
            Some(&body),
            "2026-12-01T10:00:00Z",
        );
        event["pull_request"]["draft"] = false.into();
        event["pull_request"]["user"]["login"] = login.into();
        deliver(&app, &fx, &event).await.unwrap();
        asked.push(format!(
            "/repos/acme/backend/collaborators/{encoded}/permission"
        ));
        assert_eq!(links(&app, task).await.len(), asked.len(), "{login}");
        assert_eq!(status(&app, task).await, fx.status_id, "{login}");
        assert_eq!(permission_requests(&mock).await, asked, "{login}");
    }
    // 動かす場面でないイベントと、フォークの PR では権限を聞かない
    let mut edited = pr_payload(
        fx.installation_id,
        "edited",
        880,
        "existing branches",
        Some(&body),
        "2026-12-01T10:00:01Z",
    );
    edited["pull_request"]["draft"] = false.into();
    deliver(&app, &fx, &edited).await.unwrap();
    let mut fork = pr_payload(
        fx.installation_id,
        "opened",
        883,
        "from a fork",
        Some(&body),
        "2026-12-01T10:00:00Z",
    );
    fork["pull_request"]["draft"] = false.into();
    fork["pull_request"]["head"]["repo"]["owner"]["login"] = "outsider".into();
    deliver(&app, &fx, &fork).await.unwrap();
    assert_eq!(permission_requests(&mock).await, asked);
    assert_eq!(status(&app, task).await, fx.status_id);
    // 対照: write の作者の PR は動かす
    let mut trusted = pr_payload(
        fx.installation_id,
        "opened",
        884,
        "trusted",
        Some(&body),
        "2026-12-01T10:00:00Z",
    );
    trusted["pull_request"]["draft"] = true.into();
    deliver(&app, &fx, &trusted).await.unwrap();
    assert_eq!(status(&app, task).await, progress);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// この PR の webhook のジョブ（ペイロード, 実行までの秒数）。積み直した回数の昇順。
/// 欄の有無も見るので、型にせず JSON のまま返す。
async fn queued(app: &TestApp, project_id: Uuid, number: i32) -> Vec<(serde_json::Value, f64)> {
    let mut jobs: Vec<(serde_json::Value, f64)> = app
        .state
        .db
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "SELECT convert_from(job, 'UTF8') AS job, \
                    EXTRACT(EPOCH FROM run_at - now())::float8 AS wait \
             FROM apalis.jobs WHERE job_type = $1 AND convert_from(job, 'UTF8') LIKE $2",
            [
                job::github_webhook::QUEUE_NAME.into(),
                format!("%{project_id}%").into(),
            ],
        ))
        .await
        .unwrap()
        .iter()
        .map(|row| {
            let job: String = row.try_get("", "job").unwrap();
            (
                serde_json::from_str(&job).unwrap(),
                row.try_get("", "wait").unwrap(),
            )
        })
        .filter(|(job, _): &(serde_json::Value, f64)| job["forge_event"]["number"] == number)
        .collect();
    jobs.sort_by_key(|(job, _)| job["host_retry"].as_u64());
    jobs
}

/// ジョブをワーカーと同じ関数で処理する。
async fn process(
    app: &TestApp,
    job: &serde_json::Value,
) -> Result<(), apalis::prelude::BoxDynError> {
    job::github_webhook::process(
        serde_json::from_value(job.clone()).unwrap(),
        apalis::prelude::Data::new(job_state(app)),
    )
    .await
}

async fn pull_request_count(app: &TestApp, project_id: Uuid, number: i32) -> u64 {
    entity::forge_pull_requests::Entity::find()
        .filter(entity::forge_pull_requests::Column::ProjectId.eq(project_id))
        .filter(entity::forge_pull_requests::Column::Number.eq(number))
        .count(&app.state.db)
        .await
        .unwrap()
}

/// `KEY-1` をクローズする、ドラフトでない PR の `opened`
fn ready_pull_request(
    fx: &crate::forge_commit_links_integration::Fixture,
    number: i32,
) -> serde_json::Value {
    let mut event = pr_payload(
        fx.installation_id,
        "opened",
        number,
        "feat",
        Some(&format!("Closes {}-1", fx.key)),
        "2026-12-01T10:00:00Z",
    );
    event["pull_request"]["draft"] = false.into();
    event
}

/// 権限の API が一時的に答えないときは、何も書かずに同じジョブを遅らせて積み直し、
/// 答えが取れたときに最初の観測として動かす（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn temporary_permission_failure_keeps_the_first_observation_for_the_retry() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let limited = ResponseTemplate::new(403).insert_header("x-ratelimit-remaining", "0");
    // 二次レート制限は、ヘッダーに印を付けず本文だけで知らせることがある
    let secondary = ResponseTemplate::new(403)
        .insert_header("x-ratelimit-remaining", "4000")
        .set_body_json(serde_json::json!({
            "message": "You have exceeded a secondary rate limit. Please wait a few minutes before you try again."
        }));
    let retry_after = ResponseTemplate::new(403).insert_header("retry-after", "600");
    for (seq, failure, wait) in [
        (1, ResponseTemplate::new(503), 60.0),
        (2, limited, 60.0),
        (3, secondary, 60.0),
        (4, retry_after, 600.0),
    ] {
        let number = 884 + seq;
        let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, seq).await;
        let mut event = ready_pull_request(&fx, number);
        event["pull_request"]["body"] = format!("Closes {}-{seq}", fx.key).into();
        mount_permission(&mock, "yupix", failure).await;
        deliver(&app, &fx, &event)
            .await
            .unwrap_or_else(|e| panic!("#{number}: {e}"));
        assert_eq!(
            pull_request_count(&app, fx.tp.project_id, number).await,
            0,
            "#{number} は PR 行を残さない"
        );
        assert!(links(&app, task).await.is_empty());
        assert_eq!(status(&app, task).await, fx.status_id);

        // 積んだ後に落ちて同じ試行が 2 度走っても、続きは 1 つで、待つ時刻より早くホストに聞かない
        let original = queued(&app, fx.tp.project_id, number).await[0].0.clone();
        let asked = mock.received_requests().await.unwrap().len();
        process(&app, &original).await.unwrap();
        assert_eq!(
            mock.received_requests().await.unwrap().len(),
            asked,
            "#{number}"
        );
        let jobs = queued(&app, fx.tp.project_id, number).await;
        assert_eq!(jobs.len(), 2, "#{number}");
        let (deferred, waits) = &jobs[1];
        assert_eq!(deferred["host_retry"], 1);
        assert!(
            (wait - 30.0..wait + 5.0).contains(waits),
            "#{number}: {waits}"
        );

        mock.reset().await;
        crate::forge_pull_request_links_integration::mount_github_defaults(&mock).await;
        process(&app, deferred).await.unwrap();
        assert_eq!(status(&app, task).await, review, "#{number}");
    }
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 積み直しは 6 回まで。使い切ったら、PR 行とリンクを確定して動かさない。
/// 配信 ID の無いジョブも積み直す（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn exhausted_permission_retries_link_without_moving_tasks() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    mount_permission(&mock, "yupix", wiremock::ResponseTemplate::new(503)).await;
    deliver(&app, &fx, &ready_pull_request(&fx, 890))
        .await
        .unwrap();
    let mut job = queued(&app, fx.tp.project_id, 890).await[0].0.clone();
    assert_eq!(queued(&app, fx.tp.project_id, 890).await.len(), 2);

    job["host_retry"] = 5.into();
    process(&app, &job).await.unwrap();
    let jobs = queued(&app, fx.tp.project_id, 890).await;
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[2].0["host_retry"], 6);
    assert!((1890.0..1925.0).contains(&jobs[2].1), "{}", jobs[2].1);
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 890).await, 0);

    process(&app, &jobs[2].0).await.unwrap();
    assert_eq!(queued(&app, fx.tp.project_id, 890).await.len(), 3);
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 890).await, 1);
    assert_eq!(links(&app, task).await, [("body".to_owned(), true)]);
    assert_eq!(status(&app, task).await, fx.status_id);

    job["host_retry"] = 0.into();
    job["delivery_id"] = serde_json::Value::Null;
    job["forge_event"]["number"] = 891.into();
    process(&app, &job).await.unwrap();
    let jobs = queued(&app, fx.tp.project_id, 891).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].0["host_retry"], 1);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 権限を聞く前の設定の失敗はホストの失敗ではないので、積み直しも、使い切りの確定もしない（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_settings_failure_is_neither_deferred_nor_settled() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    mount_permission(&mock, "yupix", wiremock::ResponseTemplate::new(503)).await;
    deliver(&app, &fx, &ready_pull_request(&fx, 894))
        .await
        .unwrap();
    let mut job = queued(&app, fx.tp.project_id, 894).await[1].0.clone();
    mock.reset().await;
    crate::forge_pull_request_links_integration::mount_github_defaults(&mock).await;

    for host_retry in [1, 6] {
        job["host_retry"] = host_retry.into();
        let mut state = job_state(&app);
        state
            .settings
            .github_app
            .as_mut()
            .unwrap()
            .github_app_private_key = "broken".into();
        job::github_webhook::process(
            serde_json::from_value(job.clone()).unwrap(),
            apalis::prelude::Data::new(state),
        )
        .await
        .expect_err("the queue retries the job");
        assert_eq!(queued(&app, fx.tp.project_id, 894).await.len(), 2);
        assert_eq!(pull_request_count(&app, fx.tp.project_id, 894).await, 0);
    }
    // 設定が直れば、最初の観測として動かす
    process(&app, &job).await.unwrap();
    assert_eq!(status(&app, task).await, review);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 待っている間に次のイベントが先に動かしたら、遅れて走る元のジョブは二度動かさない（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_later_event_moves_the_task_once_while_the_first_one_waits() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    mount_permission(&mock, "yupix", wiremock::ResponseTemplate::new(503)).await;
    let mut event = ready_pull_request(&fx, 892);
    deliver(&app, &fx, &event).await.unwrap();
    let deferred = queued(&app, fx.tp.project_id, 892).await[1].0.clone();

    mock.reset().await;
    crate::forge_pull_request_links_integration::mount_github_defaults(&mock).await;
    event["action"] = "synchronize".into();
    event["pull_request"]["updated_at"] = "2026-12-01T10:00:30Z".into();
    deliver(&app, &fx, &event).await.unwrap();
    assert_eq!(status(&app, task).await, review);
    process(&app, &deferred).await.unwrap();
    assert_eq!(status(&app, task).await, review);
    let moves = task_activities::Entity::find()
        .filter(task_activities::Column::TaskId.eq(task))
        .filter(task_activities::Column::EventType.eq("status_changed"))
        .count(&app.state.db)
        .await
        .unwrap();
    assert_eq!(moves, 1);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 連携先を選び直す（設定画面の接続と同じ処理）。
async fn connect_repository(
    app: &TestApp,
    fx: &crate::forge_commit_links_integration::Fixture,
    repo_name: &str,
) {
    service::github::connection::upsert(
        &app.state.db,
        &app.state.http_client,
        app.state.settings.github_app.as_ref().unwrap(),
        fx.tp.project_id,
        fx.owner_id,
        fx.installation_id,
        "acme",
        repo_name,
    )
    .await
    .unwrap()
    .unwrap();
}

/// 待っている間に連携先のリポジトリを切り替えたか、連携を解除して繋ぎ直したら、何も書かない。
/// 切り替えて元のリポジトリへ戻しても同じ（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_deferred_job_of_a_replaced_github_integration_writes_nothing() {
    use service::forge::integration::find_github_for_project;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    mount_permission(&mock, "yupix", wiremock::ResponseTemplate::new(503)).await;
    deliver(&app, &fx, &ready_pull_request(&fx, 893))
        .await
        .unwrap();
    let deferred = queued(&app, fx.tp.project_id, 893).await[1].0.clone();
    mock.reset().await;
    crate::forge_pull_request_links_integration::mount_github_defaults(&mock).await;

    let writes_nothing = async |after: &str| {
        process(&app, &deferred).await.unwrap();
        assert_eq!(
            pull_request_count(&app, fx.tp.project_id, 893).await,
            0,
            "{after}"
        );
        assert!(links(&app, task).await.is_empty(), "{after}");
        assert_eq!(status(&app, task).await, fx.status_id, "{after}");
    };
    connect_repository(&app, &fx, "another").await;
    writes_nothing("A→B").await;
    connect_repository(&app, &fx, "backend").await;
    writes_nothing("A→B→A").await;

    let db = &app.state.db;
    let row = find_github_for_project(db, fx.tp.project_id)
        .await
        .unwrap()
        .unwrap();
    service::forge::integration::delete(db, row.id)
        .await
        .unwrap();
    writes_nothing("解除").await;
    connect_repository(&app, &fx, "backend").await;
    writes_nothing("繋ぎ直し").await;

    // 対照: 今の連携行のジョブなら書く
    let again = find_github_for_project(db, fx.tp.project_id)
        .await
        .unwrap()
        .unwrap();
    let mut current = deferred.clone();
    current["integration_id"] = again.id.to_string().into();
    process(&app, &current).await.unwrap();
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 893).await, 1);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 積み直していない PR のジョブも、積まれた後に連携先が切り替わっていれば、元のリポジトリへ
/// 戻した後でも何も書かない（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_queued_job_of_a_switched_github_integration_writes_nothing() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    // 受信口を通して積むだけで、まだ処理しない
    let delivery = Uuid::new_v4().to_string();
    let event = ready_pull_request(&fx, 895);
    assert_eq!(
        crate::forge_pull_request_links_integration::post_event(&app, &delivery, &event).await,
        200
    );
    let job = queued(&app, fx.tp.project_id, 895).await[0].0.clone();
    assert!(job["host_retry"].as_u64().unwrap_or(0) == 0);

    connect_repository(&app, &fx, "another").await;
    connect_repository(&app, &fx, "backend").await;
    process(&app, &job).await.unwrap();
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 895).await, 0);
    assert!(links(&app, task).await.is_empty());
    assert_eq!(status(&app, task).await, fx.status_id);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 切り替えで行の `id` を変えなかった旧版で連携先が変わっていても、前のリポジトリの PR のジョブは
/// 何も書かない。受信口が積む今のリポジトリのジョブは書く（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_queued_job_of_a_github_integration_rewritten_in_place_writes_nothing() {
    use service::forge::integration::{find_github_for_project, update_github};
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let _mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let event = ready_pull_request(&fx, 897);
    let post = async |event: &serde_json::Value| {
        let delivery = Uuid::new_v4().to_string();
        assert_eq!(
            crate::forge_pull_request_links_integration::post_event(&app, &delivery, event).await,
            200
        );
    };
    post(&event).await;
    let job = queued(&app, fx.tp.project_id, 897).await[0].0.clone();

    // 旧版の切り替えと同じく、id を保ったまま行を書き換える
    let row = find_github_for_project(&app.state.db, fx.tp.project_id)
        .await
        .unwrap()
        .unwrap();
    let rewrite = async |owner: &str, name: &str| {
        update_github(
            &app.state.db,
            row.id,
            row.project_id,
            row.installation_id,
            owner,
            name,
            row.access_token_enc.clone(),
            row.token_expires_at,
        )
        .await
        .unwrap();
    };
    // name だけ・owner だけの違いも見分ける
    for (owner, name) in [("acme", "another"), ("other", "backend")] {
        rewrite(owner, name).await;
        process(&app, &job).await.unwrap();
        assert_eq!(pull_request_count(&app, fx.tp.project_id, 897).await, 0);
        assert!(links(&app, task).await.is_empty());
        assert_eq!(status(&app, task).await, fx.status_id);
    }

    // 対照: 受信口を通った今のリポジトリのジョブは落ちない
    rewrite("acme", "backend").await;
    post(&ready_pull_request(&fx, 898)).await;
    let job = queued(&app, fx.tp.project_id, 898).await[0].0.clone();
    assert_eq!(job["integration_id"], row.id.to_string());
    process(&app, &job).await.unwrap();
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 898).await, 1);
    assert_eq!(status(&app, task).await, review);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 対照: 待っている間に同じリポジトリを選び直しただけなら、続きのジョブは書いて動かす（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_deferred_job_survives_reselecting_the_same_repository() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    mount_permission(&mock, "yupix", wiremock::ResponseTemplate::new(503)).await;
    deliver(&app, &fx, &ready_pull_request(&fx, 896))
        .await
        .unwrap();
    let deferred = queued(&app, fx.tp.project_id, 896).await[1].0.clone();
    mock.reset().await;
    crate::forge_pull_request_links_integration::mount_github_defaults(&mock).await;

    connect_repository(&app, &fx, "backend").await;
    process(&app, &deferred).await.unwrap();
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 896).await, 1);
    assert_eq!(status(&app, task).await, review);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// インストールのトークンの取得の応答を差し替える（既定より優先する）。
async fn mount_token_failure(server: &wiremock::MockServer, response: wiremock::ResponseTemplate) {
    use wiremock::matchers::{method, path_regex};
    wiremock::Mock::given(method("POST"))
        .and(path_regex(r"^/app/installations/\d+/access_tokens$"))
        .respond_with(response)
        .with_priority(1)
        .mount(server)
        .await;
}

/// トークンの取得が一時的に答えないときも、GitHub が示した時間まで聞き直さない（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_token_failure_defers_the_job_for_the_wait_github_asked_for() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let secondary = ResponseTemplate::new(403).set_body_json(serde_json::json!({
        "message": "You have exceeded a secondary rate limit."
    }));
    let limited = |secs: &str| ResponseTemplate::new(429).insert_header("retry-after", secs);
    for (number, failure, wait) in [
        (900, limited("600"), 601.0),
        // 表の 60 秒の方が長い
        (901, limited("59"), 61.0),
        (902, secondary, 61.0),
        (903, ResponseTemplate::new(503), 61.0),
    ] {
        mock.reset().await;
        crate::forge_pull_request_links_integration::mount_github_defaults(&mock).await;
        mount_token_failure(&mock, failure).await;
        deliver(&app, &fx, &ready_pull_request(&fx, number))
            .await
            .unwrap_or_else(|e| panic!("#{number}: {e}"));
        let jobs = queued(&app, fx.tp.project_id, number).await;
        assert_eq!(jobs.len(), 2, "#{number}");
        assert!(
            (wait - 30.0..wait + 5.0).contains(&jobs[1].1),
            "#{number}: {}",
            jobs[1].1
        );
        assert_eq!(
            pull_request_count(&app, fx.tp.project_id, number).await,
            0,
            "#{number}"
        );
    }
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// インストールが無い・止められているなら、待たずにリンクだけを付けて確定する（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn a_missing_installation_links_without_waiting_or_moving_tasks() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    for (seq, code) in [404, 410, 403].into_iter().enumerate() {
        let number = 910 + seq as i32;
        mock.reset().await;
        mount_token_failure(&mock, ResponseTemplate::new(code)).await;
        // `opened` は続けてコミット一覧を引き、そこでもトークンが要る。ここでは権限の扱いだけを見る
        let mut event = ready_pull_request(&fx, number);
        event["action"] = "ready_for_review".into();
        deliver(&app, &fx, &event)
            .await
            .unwrap_or_else(|e| panic!("{code}: {e}"));
        assert_eq!(
            queued(&app, fx.tp.project_id, number).await.len(),
            1,
            "{code}"
        );
        assert_eq!(links(&app, task).await.len(), seq + 1, "{code}");
        assert_eq!(status(&app, task).await, fx.status_id, "{code}");
    }

    // `opened` は PR 行とリンクを確定した後、コミット一覧のトークンも取れずに失敗する。
    // キューが同じジョブをもう一度走らせても、結果は変わらない
    mock.reset().await;
    mount_token_failure(&mock, ResponseTemplate::new(404)).await;
    deliver(&app, &fx, &ready_pull_request(&fx, 913))
        .await
        .expect_err("the commit list needs the token too");
    let job = queued(&app, fx.tp.project_id, 913).await[0].0.clone();
    process(&app, &job)
        .await
        .expect_err("the retry needs the token too");
    assert_eq!(queued(&app, fx.tp.project_id, 913).await.len(), 1);
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 913).await, 1);
    assert_eq!(links(&app, task).await.len(), 4);
    assert_eq!(status(&app, task).await, fx.status_id);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// App の ID や鍵の食い違い（401）は設定の失敗なので、積み直しも確定もしない（TASK-875）。
#[tokio::test]
#[serial_test::serial]
async fn an_unauthorized_app_is_neither_deferred_nor_settled() {
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    mount_token_failure(&mock, wiremock::ResponseTemplate::new(401)).await;
    deliver(&app, &fx, &ready_pull_request(&fx, 920))
        .await
        .expect_err("the queue retries the job");
    assert_eq!(queued(&app, fx.tp.project_id, 920).await.len(), 1);
    assert_eq!(pull_request_count(&app, fx.tp.project_id, 920).await, 0);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// PR 取得 API（同じ更新時刻のときの取り直し）の応答を置く。
async fn mount_pull_request(
    server: &wiremock::MockServer,
    number: i32,
    response: wiremock::ResponseTemplate,
) {
    use wiremock::matchers::{method, path};
    wiremock::Mock::given(method("GET"))
        .and(path(format!("/repos/acme/backend/pulls/{number}")))
        .respond_with(response)
        .mount(server)
        .await;
}

/// コミット一覧が制限に当たったら、PR 行と読めた分を確定してから、示された時間だけ遅らせて
/// 積み直す（TASK-881）。
#[tokio::test]
#[serial_test::serial]
async fn a_limited_commit_list_defers_the_job_after_the_row_is_written() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let commits = api_commits('a', 0..130);
    let list = |commits: &[serde_json::Value]| ResponseTemplate::new(200).set_body_json(commits);
    // 1 ページ目で当たる形と、1 ページ目を読めて 2 ページ目で当たる形
    for (seq, failed_page) in [(1, 1), (2, 2)] {
        let number = 929 + seq;
        let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, seq).await;
        let mut event = ready_pull_request(&fx, number);
        event["pull_request"]["body"] = format!("Closes {}-{seq}", fx.key).into();
        if failed_page == 2 {
            mount_page(&mock, number, 1, list(&commits[..100])).await;
        }
        let limited = ResponseTemplate::new(429).insert_header("retry-after", "600");
        mount_page(&mock, number, failed_page, limited).await;
        deliver(&app, &fx, &event)
            .await
            .unwrap_or_else(|e| panic!("#{number}: {e}"));
        let read = || async {
            let row = pr_row(&app, fx.tp.project_id, number).await;
            let stored = entity::forge_pull_request_commits::Entity::find()
                .filter(entity::forge_pull_request_commits::Column::PullRequestId.eq(row.id))
                .count(&app.state.db)
                .await
                .unwrap();
            (row.commits_complete, stored)
        };
        assert_eq!(
            read().await,
            (false, if failed_page == 2 { 100 } else { 0 }),
            "#{number}"
        );
        assert_eq!(status(&app, task).await, review, "#{number}");

        // 積んだ後に落ちて同じ試行が 2 度走っても、続きは 1 つで、待つ時刻より早くホストに聞かない
        let original = queued(&app, fx.tp.project_id, number).await[0].0.clone();
        let asked = mock.received_requests().await.unwrap().len();
        process(&app, &original).await.unwrap();
        assert_eq!(mock.received_requests().await.unwrap().len(), asked);
        let jobs = queued(&app, fx.tp.project_id, number).await;
        assert_eq!(jobs.len(), 2, "#{number}");
        assert_eq!(jobs[1].0["host_retry"], 1);
        assert!((570.0..605.0).contains(&jobs[1].1), "{}", jobs[1].1);

        mock.reset().await;
        mount_github_defaults(&mock).await;
        // 同じ更新時刻なので、続きは PR も取り直す
        mount_pull_request(
            &mock,
            number,
            ResponseTemplate::new(200).set_body_json(&event["pull_request"]),
        )
        .await;
        mount_page(&mock, number, 1, list(&commits[..100])).await;
        mount_page(&mock, number, 2, list(&commits[100..])).await;
        process(&app, &jobs[1].0).await.unwrap();
        assert_eq!(read().await, (true, 130), "#{number}");
        assert_eq!(status(&app, task).await, review, "#{number}");
        assert_eq!(queued(&app, fx.tp.project_id, number).await.len(), 2);
    }
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 権限の待ちが明けた直後にコミット一覧が制限に当たっても、回数を進めてもう一度待つ（TASK-881）。
#[tokio::test]
#[serial_test::serial]
async fn a_commit_list_limited_right_after_the_permission_wait_is_deferred_again() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    let review = review_status(&app, fx.tp.project_id, "Review", 2, false).await;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let event = ready_pull_request(&fx, 932);
    mount_permission(&mock, "yupix", ResponseTemplate::new(503)).await;
    deliver(&app, &fx, &event).await.unwrap();
    let first = queued(&app, fx.tp.project_id, 932).await[1].0.clone();

    mock.reset().await;
    mount_github_defaults(&mock).await;
    let limited = ResponseTemplate::new(403).insert_header("x-ratelimit-remaining", "0");
    mount_page(&mock, 932, 1, limited).await;
    process(&app, &first).await.unwrap();
    assert!(!pr_row(&app, fx.tp.project_id, 932).await.commits_complete);
    assert_eq!(links(&app, task).await, [("body".to_owned(), true)]);
    assert_eq!(status(&app, task).await, review);
    let jobs = queued(&app, fx.tp.project_id, 932).await;
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[2].0["host_retry"], 2);
    assert!((90.0..125.0).contains(&jobs[2].1), "{}", jobs[2].1);

    mock.reset().await;
    mount_github_defaults(&mock).await;
    mount_pull_request(
        &mock,
        932,
        ResponseTemplate::new(200).set_body_json(&event["pull_request"]),
    )
    .await;
    process(&app, &jobs[2].0).await.unwrap();
    assert!(pr_row(&app, fx.tp.project_id, 932).await.commits_complete);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 同じ更新時刻の取り直しにホストが答えなければ、何も書かずに積み直す（TASK-881）。
#[tokio::test]
#[serial_test::serial]
async fn a_same_second_refetch_failure_defers_without_writing() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    deliver(&app, &fx, &ready_pull_request(&fx, 933))
        .await
        .unwrap();
    let mut edited = ready_pull_request(&fx, 933);
    edited["action"] = "edited".into();
    edited["pull_request"]["title"] = "payload title".into();
    mount_pull_request(&mock, 933, ResponseTemplate::new(503)).await;
    deliver(&app, &fx, &edited).await.unwrap();
    assert_eq!(pr_row(&app, fx.tp.project_id, 933).await.title, "feat");
    let jobs = queued(&app, fx.tp.project_id, 933).await;
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[2].0["host_retry"], 1);
    assert!((30.0..65.0).contains(&jobs[2].1), "{}", jobs[2].1);

    mock.reset().await;
    mount_github_defaults(&mock).await;
    edited["pull_request"]["title"] = "api title".into();
    mount_pull_request(
        &mock,
        933,
        ResponseTemplate::new(200).set_body_json(&edited["pull_request"]),
    )
    .await;
    process(&app, &jobs[2].0).await.unwrap();
    assert_eq!(pr_row(&app, fx.tp.project_id, 933).await.title, "api title");
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}

/// 取り直しとコミット一覧は、積み直しを使い切っても（`host_retry = 6`）、直らない応答（404）でも、
/// 積み直さずにジョブを失敗にする（TASK-881）。
#[tokio::test]
#[serial_test::serial]
async fn exhausted_or_lasting_host_failures_fail_the_job() {
    use wiremock::ResponseTemplate;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let mock = github_mock().await;
    for (number, host_retry, code) in [(934, 6, 503), (935, 0, 404)] {
        mock.reset().await;
        mount_github_defaults(&mock).await;
        // 受信口を通して積むだけで、まだ処理しない
        let post = async |event: &serde_json::Value| {
            let delivery = Uuid::new_v4().to_string();
            let status =
                crate::forge_pull_request_links_integration::post_event(&app, &delivery, event)
                    .await;
            assert_eq!(status, 200);
            let jobs = queued(&app, fx.tp.project_id, number).await;
            let mut job = jobs
                .into_iter()
                .find(|(job, _)| job["delivery_id"] == delivery)
                .unwrap()
                .0;
            job["host_retry"] = host_retry.into();
            job
        };
        let opened = post(&ready_pull_request(&fx, number)).await;
        mount_page(&mock, number, 1, ResponseTemplate::new(code)).await;
        process(&app, &opened)
            .await
            .expect_err("the commit list failure fails the job");
        assert!(
            !pr_row(&app, fx.tp.project_id, number)
                .await
                .commits_complete,
            "#{number}"
        );

        let mut edited = ready_pull_request(&fx, number);
        edited["action"] = "edited".into();
        edited["pull_request"]["title"] = "payload title".into();
        let edited = post(&edited).await;
        mount_pull_request(&mock, number, ResponseTemplate::new(code)).await;
        process(&app, &edited)
            .await
            .expect_err("the refetch failure fails the job");
        assert_eq!(pr_row(&app, fx.tp.project_id, number).await.title, "feat");
        assert_eq!(
            queued(&app, fx.tp.project_id, number).await.len(),
            2,
            "#{number} は続きを積まない"
        );
    }

    // トークンの応答が読み切れて型に合わないのも、待っても直らない（権限を聞かない `edited` で見る）
    let mut edited = ready_pull_request(&fx, 935);
    edited["action"] = "edited".into();
    let delivery = Uuid::new_v4().to_string();
    crate::forge_pull_request_links_integration::post_event(&app, &delivery, &edited).await;
    let job = queued(&app, fx.tp.project_id, 935)
        .await
        .into_iter()
        .find(|(job, _)| job["delivery_id"] == delivery)
        .unwrap()
        .0;
    mock.reset().await;
    wiremock::Mock::given(wiremock::matchers::path_regex(
        r"^/app/installations/\d+/access_tokens$",
    ))
    .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({ "token": "t" })))
    .mount(&mock)
    .await;
    process(&app, &job)
        .await
        .expect_err("the malformed token fails the job");
    assert_eq!(queued(&app, fx.tp.project_id, 935).await.len(), 3);
    clear_mock();
    app.cleanup_user(fx.owner_id).await;
}
