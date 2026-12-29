//! 種別の列を enum にした後の、DB の CHECK・ホストの値の取り込み・値の外の要求（TASK-704）。
//!
//! - ホストが `open`・`closed` 以外の状態を送っても取り込みは落ちず、`unknown` で保存する
//! - `forge_pull_requests.state` へ値の外の文字列を書くと DB が拒む
//! - ビューの `view_type` が値の外なら 400（行を作らない・変えない）
//! - 応答の値の綴りは今までの文字列のまま
//! - entity が enum で読む列は全部、値の一致する CHECK を持つ（TASK-849）

use std::collections::BTreeSet;

use axum::http::StatusCode;
use entity::forge_pull_requests::PullRequestState;
use entity::{
    audit_logs, drive_files, drive_folder_shares, forge_pull_request_links,
    forge_pull_request_roles, github_issue_links, oauth_tokens, project_custom_fields,
    project_members, project_statuses, project_task_views, reactions, review_findings,
    scopes::Scope, sprints, task_attachments, tasks, tenant_members, users, webhooks,
};
use sea_orm::{ActiveEnum, ConnectionTrait, DatabaseBackend, EntityTrait, Statement};
use uuid::Uuid;

use crate::common::TestApp;
use crate::forge_commit_links_integration::{insert_task, setup};
use crate::forge_pull_request_links_integration::{
    deliver, get_forge, github_mock, merged, pr_payload, pr_row,
};

fn forget_github_mock() {
    // SAFETY: serial アトリビュートにより他テストとの並列実行を防いでいる。
    unsafe {
        std::env::remove_var("GITHUB_API_BASE_URL");
    }
}

#[serial_test::serial]
#[tokio::test]
async fn host_state_outside_the_set_is_stored_as_unknown() {
    let _mock_server = github_mock().await;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    let key = &fx.key;
    let task = insert_task(&app, fx.tp.project_id, fx.status_id, fx.owner_id, 1).await;
    let token = app
        .insert_pat(fx.owner_id, fx.tp.tenant_id, vec![Scope::ReadTask], None)
        .await;
    let title = format!("feat: x ({key}-1)");

    let mut locked = pr_payload(
        fx.installation_id,
        "opened",
        51,
        &title,
        None,
        "2026-10-01T00:00:00Z",
    );
    locked["pull_request"]["state"] = "locked".into();
    deliver(&app, &fx, &locked).await.expect("locked");
    // 対照: open と、merged_at つき
    deliver(
        &app,
        &fx,
        &pr_payload(
            fx.installation_id,
            "opened",
            52,
            &title,
            None,
            "2026-10-01T00:00:00Z",
        ),
    )
    .await
    .expect("open");
    deliver(
        &app,
        &fx,
        &merged(
            pr_payload(
                fx.installation_id,
                "closed",
                53,
                &title,
                None,
                "2026-10-01T00:00:00Z",
            ),
            "2026-10-01T00:00:00Z",
        ),
    )
    .await
    .expect("merged");

    assert_eq!(
        pr_row(&app, fx.tp.project_id, 51).await.state,
        PullRequestState::Unknown
    );
    assert_eq!(
        pr_row(&app, fx.tp.project_id, 52).await.state,
        PullRequestState::Open
    );
    assert_eq!(
        pr_row(&app, fx.tp.project_id, 53).await.state,
        PullRequestState::Merged
    );

    let (status, forge) = get_forge(&app, fx.tp.tenant_id, fx.tp.project_id, task, &token).await;
    assert_eq!(status, 200, "{forge}");
    let by_number = |number: i32| {
        forge["pull_requests"]
            .as_array()
            .expect("pull_requests")
            .iter()
            .find(|pr| pr["number"] == number)
            .unwrap_or_else(|| panic!("#{number}: {forge}"))
            .clone()
    };
    let (pr51, pr52, pr53) = (by_number(51), by_number(52), by_number(53));
    assert_eq!(pr51["state"], "unknown");
    assert_eq!(pr52["state"], "open");
    assert_eq!(pr53["state"], "merged");
    // 応答の綴りは今までの文字列のまま
    assert_eq!(pr52["sources"], serde_json::json!(["title"]));
    assert_eq!(pr52["role"], "implementation");

    forget_github_mock();
}

#[serial_test::serial]
#[tokio::test]
async fn pull_request_state_check_rejects_values_outside_the_set() {
    let _mock_server = github_mock().await;
    let app = TestApp::new_with_github().await;
    let fx = setup(&app).await;
    deliver(
        &app,
        &fx,
        &pr_payload(
            fx.installation_id,
            "opened",
            61,
            "feat: y",
            None,
            "2026-10-01T00:00:00Z",
        ),
    )
    .await
    .expect("opened");
    let id = pr_row(&app, fx.tp.project_id, 61).await.id;

    let err = app
        .state
        .db
        .execute_unprepared(&format!(
            "UPDATE forge_pull_requests SET state = 'draft' WHERE id = '{id}'"
        ))
        .await
        .expect_err("draft is outside the set");
    assert!(
        err.to_string().contains("forge_pull_requests_state_check"),
        "{err}"
    );
    // 対照: 値の中は通る
    app.state
        .db
        .execute_unprepared(&format!(
            "UPDATE forge_pull_requests SET state = 'closed' WHERE id = '{id}'"
        ))
        .await
        .expect("closed is in the set");
    assert_eq!(
        pr_row(&app, fx.tp.project_id, 61).await.state,
        PullRequestState::Closed
    );

    forget_github_mock();
}

#[tokio::test]
async fn view_type_outside_the_set_is_rejected_before_writing() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;
    let base = format!(
        "/v1/tenants/{}/projects/{}/task-views",
        tp.tenant_id, tp.project_id
    );
    let views = |app: &TestApp| {
        let db = app.state.db.clone();
        async move {
            project_task_views::Entity::find()
                .all(&db)
                .await
                .expect("load views")
        }
    };
    let before = views(&app).await.len();

    let res = app
        .post_json_with_session(
            &base,
            serde_json::json!({"name": "v", "view_type": "kanban"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        views(&app).await.len(),
        before,
        "拒否した作成は行を作らない"
    );

    // 対照: board と、省いたときの list
    let res = app
        .post_json_with_session(
            &base,
            serde_json::json!({"name": "b", "view_type": "board"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let board: serde_json::Value = res.json().await.expect("json");
    assert_eq!(board["view_type"], "board");
    let res = app
        .post_json_with_session(&base, serde_json::json!({"name": "l"}))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let list: serde_json::Value = res.json().await.expect("json");
    assert_eq!(list["view_type"], "list");

    let board_id: Uuid = board["id"].as_str().expect("id").parse().expect("uuid");
    let res = app
        .patch_json_with_session(
            &format!("{base}/{board_id}"),
            serde_json::json!({"view_type": "kanban"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let row = project_task_views::Entity::find_by_id(board_id)
        .one(&app.state.db)
        .await
        .expect("load view")
        .expect("view");
    assert_eq!(
        row.view_type,
        project_task_views::ViewType::Board,
        "拒否した更新は行を変えない"
    );
    let res = app
        .patch_json_with_session(
            &format!("{base}/{board_id}"),
            serde_json::json!({"view_type": "table"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let updated: serde_json::Value = res.json().await.expect("json");
    assert_eq!(updated["view_type"], "table");

    // 利用者の種別の綴りも今までどおり
    let res = app.get_with_session("/v1/auth/me").await;
    assert_eq!(res.status(), StatusCode::OK);
    let me: serde_json::Value = res.json().await.expect("json");
    assert_eq!(me["account_kind"], "human");
}

/// enum の値の文字列の集合
fn values_of<E: ActiveEnum<Value = String>>() -> BTreeSet<String> {
    E::values().into_iter().collect()
}

/// entity が enum で読む列には、enum の値と同じ集合の CHECK がある。
/// enum に値を足して CHECK を直し忘れると、その値の書き込みが制約違反になる。
#[tokio::test]
async fn every_enum_column_has_a_check_matching_its_values() {
    // 制約の名前は `<表>_<列>_check`（webhooks.format だけ下で読み替える）
    let columns: Vec<(&str, &str, BTreeSet<String>)> = vec![
        (
            "audit_logs",
            "actor_type",
            values_of::<audit_logs::ActorType>(),
        ),
        (
            "drive_files",
            "storage_type",
            values_of::<drive_files::StorageType>(),
        ),
        (
            "drive_folder_shares",
            "permission",
            values_of::<drive_folder_shares::SharePermission>(),
        ),
        (
            "forge_pull_request_links",
            "source",
            values_of::<forge_pull_request_links::LinkSource>(),
        ),
        (
            "forge_pull_request_roles",
            "role",
            values_of::<forge_pull_request_roles::PullRequestRole>(),
        ),
        (
            "forge_pull_requests",
            "state",
            values_of::<PullRequestState>(),
        ),
        (
            "github_issue_links",
            "github_state",
            values_of::<github_issue_links::IssueState>(),
        ),
        (
            "oauth_tokens",
            "kind",
            values_of::<oauth_tokens::TokenKind>(),
        ),
        (
            "project_custom_fields",
            "field_type",
            values_of::<project_custom_fields::CustomFieldType>(),
        ),
        (
            "project_members",
            "role",
            values_of::<project_members::ProjectRole>(),
        ),
        (
            "project_statuses",
            "category",
            values_of::<project_statuses::StatusCategory>(),
        ),
        (
            "project_task_views",
            "view_type",
            values_of::<project_task_views::ViewType>(),
        ),
        (
            "reactions",
            "target_type",
            values_of::<reactions::TargetType>(),
        ),
        (
            "review_finding_transitions",
            "from_state",
            values_of::<review_findings::FindingState>(),
        ),
        (
            "review_finding_transitions",
            "to_state",
            values_of::<review_findings::FindingState>(),
        ),
        (
            "review_findings",
            "severity",
            values_of::<review_findings::FindingSeverity>(),
        ),
        (
            "review_findings",
            "state",
            values_of::<review_findings::FindingState>(),
        ),
        ("sprints", "status", values_of::<sprints::SprintStatus>()),
        (
            "task_attachments",
            "source",
            values_of::<task_attachments::AttachmentSource>(),
        ),
        ("tasks", "priority", values_of::<tasks::TaskPriority>()),
        ("tasks", "created_via", values_of::<tasks::TaskCreatedVia>()),
        (
            "tenant_invitations",
            "role",
            values_of::<tenant_members::TenantRole>(),
        ),
        (
            "tenant_members",
            "role",
            values_of::<tenant_members::TenantRole>(),
        ),
        ("users", "account_kind", values_of::<users::AccountKind>()),
        ("webhooks", "format", values_of::<webhooks::WebhookFormat>()),
    ];

    // 漏れの検出: 生成された entity で enum の型を持つ列が、上の表に全部ある
    let generated =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/entity/src/_generated");
    let mut in_entities = BTreeSet::new();
    for entry in std::fs::read_dir(&generated).expect("read _generated") {
        let path = entry.expect("entry").path();
        let table = path.file_stem().unwrap().to_str().unwrap().to_owned();
        for line in std::fs::read_to_string(&path).expect("read entity").lines() {
            let Some((column, ty)) = line
                .trim()
                .strip_prefix("pub ")
                .and_then(|rest| rest.split_once(": "))
            else {
                continue;
            };
            if ty
                .trim_start_matches("Option<")
                .starts_with("super::super::")
            {
                in_entities.insert((table.clone(), column.to_owned()));
            }
        }
    }
    // スコープの配列で、enum の列ではない
    assert!(in_entities.remove(&("personal_tokens".to_owned(), "scopes".to_owned())));
    let listed: BTreeSet<_> = columns
        .iter()
        .map(|(table, column, _)| (table.to_string(), column.to_string()))
        .collect();
    assert_eq!(
        in_entities, listed,
        "enum の列を足したら、この表と CHECK も足す"
    );

    let app = TestApp::new().await;
    let mut mismatches = Vec::new();
    for (table, column, mut expected) in columns {
        let name = match (table, column) {
            ("webhooks", "format") => "chk_webhooks_format".to_owned(),
            _ => format!("{table}_{column}_check"),
        };
        if table == "tenant_invitations" {
            // 招待でオーナーにはできない
            assert!(expected.remove("Owner"));
        }
        let def = app
            .state
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT pg_get_constraintdef(oid) AS def FROM pg_constraint \
                 WHERE conname = $1 AND conrelid = to_regclass($2)",
                [name.clone().into(), table.into()],
            ))
            .await
            .expect("query constraint")
            .map(|row| row.try_get::<String>("", "def").expect("def"));
        let Some(def) = def else {
            mismatches.push(format!("{name}: 制約が無い"));
            continue;
        };
        let actual: BTreeSet<String> = def.split('\'').skip(1).step_by(2).map(Into::into).collect();
        let matches = if table == "users" {
            // 他の列も含む複合の式なので、値を全部含むことだけを見る
            expected.is_subset(&actual)
        } else {
            expected == actual
        };
        if !matches {
            mismatches.push(format!("{name}: enum は {expected:?}、DB は {def}"));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}
