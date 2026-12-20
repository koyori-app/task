//! 読んでから作る処理が、同時の作成に負けても 409 にならないこと（TASK-801）。
//! 先に別のトランザクションで同じキーの行を入れて確定させずにおくと、要求は行を読めずに
//! INSERT し、一意インデックスで待つ。確定した後に、要求が成功することを確かめる。

use std::time::Duration;

use crate::common::{TestApp, TestTenantProject};
use axum::http::StatusCode;
use entity::{labels, notification_settings};
use reqwest::Response;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseTransaction, TransactionTrait};
use serde_json::{Value, json};
use uuid::Uuid;

async fn setup() -> (TestApp, TestTenantProject, Uuid) {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    (app, tp, user.id)
}

/// `holding` が確定していない間は要求が待つことを確かめてから確定し、要求の応答を返す。
async fn send_while_holding(
    holding: DatabaseTransaction,
    request: impl Future<Output = reqwest::Result<Response>> + Send + 'static,
) -> Response {
    let request = tokio::spawn(request);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !request.is_finished(),
        "the request must wait for the uncommitted row"
    );
    holding.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), request)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn first_notification_settings_save_racing_another_save_succeeds() {
    let (app, tp, user_id) = setup().await;
    let holding = app.state.db.begin().await.unwrap();
    notification_settings::ActiveModel {
        user_id: Set(user_id),
        project_id: Set(tp.project_id),
        email_events: Set(vec![]),
        in_app_events: Set(vec![]),
        // 既定値（true）と違う値にして、送らなければ残すことを見分ける
        discord_mention: Set(false),
    }
    .insert(&holding)
    .await
    .unwrap();

    let url = format!(
        "{}/v1/users/me/notification-settings/{}",
        app.base_url(),
        tp.project_id
    );
    let saving = app
        .session_client()
        .put(url)
        .json(&json!({ "email_events": ["assigned"], "in_app_events": ["mentioned"] }))
        .send();
    let response = send_while_holding(holding, saving).await;

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["email_events"], json!(["assigned"]));
    assert_eq!(body["in_app_events"], json!(["mentioned"]));
    // discord_mention を送らなければ、先に保存された値を残す
    assert_eq!(body["discord_mention"], false);
}

async fn hold_label(app: &TestApp, tp: &TestTenantProject, name: &str) -> DatabaseTransaction {
    let holding = app.state.db.begin().await.unwrap();
    labels::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set(name.into()),
        description: Set("先に作った".into()),
        color: Set("#111111".into()),
        icon_url: Set(None),
        project_id: Set(Some(tp.project_id)),
        icon_emoji: Set(Some("🐞".into())),
    }
    .insert(&holding)
    .await
    .unwrap();
    holding
}

fn import(
    app: &TestApp,
    tp: &TestTenantProject,
    body: Value,
) -> impl Future<Output = reqwest::Result<Response>> + Send + 'static {
    let url = format!(
        "{}/v1/tenants/{}/projects/{}/labels/import",
        app.base_url(),
        tp.tenant_id,
        tp.project_id
    );
    app.session_client().post(url).json(&body).send()
}

fn label<'a>(list: &'a Value, name: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|l| l["name"] == name)
        .unwrap_or_else(|| panic!("label {name} in {list}"))
}

#[tokio::test]
async fn label_import_racing_another_create_skips_the_existing_label() {
    let (app, tp, _) = setup().await;
    let holding = hold_label(&app, &tp, "bug").await;
    let body = json!({
        "version": 1,
        "labels": [
            { "name": "bug", "color": "#222222", "description": "取り込んだ" },
            { "name": "新規", "color": "#333333", "description": "" },
        ],
    });
    let response = send_while_holding(holding, import(&app, &tp, body)).await;

    assert_eq!(response.status(), StatusCode::OK);
    let list: Value = response.json().await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 2);
    assert_eq!(label(&list, "bug")["color"], "#111111");
    assert_eq!(label(&list, "新規")["color"], "#333333");
}

#[tokio::test]
async fn label_import_racing_another_create_overwrites_the_existing_label() {
    let (app, tp, _) = setup().await;
    let holding = hold_label(&app, &tp, "bug").await;
    let body = json!({
        "version": 1,
        "on_conflict": "overwrite",
        "labels": [{ "name": "bug", "color": "#222222", "description": "取り込んだ" }],
    });
    let response = send_while_holding(holding, import(&app, &tp, body)).await;

    assert_eq!(response.status(), StatusCode::OK);
    let list: Value = response.json().await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    let bug = label(&list, "bug");
    assert_eq!(bug["color"], "#222222");
    assert_eq!(bug["description"], "取り込んだ");
    // icon_emoji を送らなければ、既存の絵文字を残す
    assert_eq!(bug["icon_emoji"], "🐞");
}

/// 飛ばすインポートは今ある名前に書き込まない。名前の変更が確定していない行を待つと、
/// 変更の側も新しい名前の作成を待ってデッドロックするため
#[tokio::test]
async fn label_import_that_skips_does_not_wait_for_a_rename_in_progress() {
    let (app, tp, _) = setup().await;
    let z = labels::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("z".into()),
        description: Set(String::new()),
        color: Set("#111111".into()),
        icon_url: Set(None),
        project_id: Set(Some(tp.project_id)),
        icon_emoji: Set(None),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    // 別の要求が z の名前を変えている途中（確定していない）
    let renaming = app.state.db.begin().await.unwrap();
    labels::ActiveModel {
        id: Set(z.id),
        name: Set("y".into()),
        ..Default::default()
    }
    .update(&renaming)
    .await
    .unwrap();

    let body = json!({
        "version": 1,
        "labels": [
            { "name": "a", "color": "#222222", "description": "" },
            { "name": "z", "color": "#333333", "description": "" },
        ],
    });
    let response = tokio::time::timeout(Duration::from_secs(5), import(&app, &tp, body))
        .await
        .expect("the import must not wait for the rename")
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let list: Value = response.json().await.unwrap();
    assert_eq!(label(&list, "a")["color"], "#222222");
    assert_eq!(label(&list, "z")["color"], "#111111");
    renaming.commit().await.unwrap();
}

/// 上書きのインポートが a を作った後に、名前の変更が z を a に変え始めても、デッドロックしない（TASK-806）。
/// インポートを m の確定していない作成で止め、その間に名前の変更を送ってから m を確定させる
#[tokio::test]
async fn label_overwrite_import_racing_a_rename_into_its_new_name_does_not_deadlock() {
    let (app, tp, _) = setup().await;
    let z = labels::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("z".into()),
        description: Set(String::new()),
        color: Set("#111111".into()),
        icon_url: Set(None),
        project_id: Set(Some(tp.project_id)),
        icon_emoji: Set(None),
    }
    .insert(&app.state.db)
    .await
    .unwrap();
    let holding = hold_label(&app, &tp, "m").await;

    // インポートは a を作り、m の確定を待つ
    let body = json!({
        "version": 1,
        "on_conflict": "overwrite",
        "labels": [
            { "name": "a", "color": "#222222", "description": "" },
            { "name": "m", "color": "#333333", "description": "" },
            { "name": "z", "color": "#444444", "description": "" },
        ],
    });
    let importing = tokio::spawn(import(&app, &tp, body));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!importing.is_finished(), "the import must wait for m");

    // 名前の変更が z を a に変え始める
    let url = format!(
        "{}/v1/tenants/{}/projects/{}/labels/{}",
        app.base_url(),
        tp.tenant_id,
        tp.project_id,
        z.id
    );
    let renaming = tokio::spawn(
        app.session_client()
            .put(url)
            .json(&json!({ "name": "a" }))
            .send(),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !renaming.is_finished(),
        "the rename must wait for the import"
    );

    holding.commit().await.unwrap();
    let wait = |task: tokio::task::JoinHandle<reqwest::Result<Response>>| async move {
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    };
    let imported = wait(importing).await;
    let renamed = wait(renaming).await;

    assert_eq!(imported.status(), StatusCode::OK);
    // インポートが先に a を作ったので、名前の変更は一意制約に当たる
    assert_eq!(renamed.status(), StatusCode::CONFLICT);
    let list: Value = imported.json().await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 3);
    assert_eq!(label(&list, "a")["color"], "#222222");
    assert_eq!(label(&list, "m")["color"], "#333333");
    assert_eq!(label(&list, "z")["color"], "#444444");
}
