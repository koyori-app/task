// テストケースの一覧（docs/dev/features/drive/index.md から移した）
// - 作成・移動・削除のプロジェクト境界、配下同期、ルート保護、ロック待ち後の再認可
// - 配下の読みの数が木の深さと幅に依らないこと、配下を集める処理が循環で止まること（TASK-630）
// - 移動先の祖先の読みの数が移動先の深さに依らないこと、自身・子孫への移動を断ること、祖先の循環で止まること（TASK-739）
//
// Drive の行を作るテストは、backfill のテスト（`drive_project_id_backfill_integration`）が
// 実行前に `TRUNCATE drive_files, drive_folders CASCADE` を流すのと同じ鍵で直列化する。
// backfill の SQL はテナントを跨いで全行を見るので、あちらは Drive を空にしてからでないと
// 他のファイルの残骸で落ちる。鍵を共有しないと、その TRUNCATE がこちらの実行中の行を
// 巻き添えにする（CASCADE は drive_folder_shares と task_attachments にも及ぶ）。

use crate::common::{TestApp, insert_extra_project};
use axum::http::StatusCode;
use entity::{drive_files, drive_folder_shares, drive_folders, project_members};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter, TransactionTrait,
};
use uuid::Uuid;

/// プロジェクト作成時に自動生成されるのと同じ形（`project_id` 付き・親なし）のルートフォルダ。
async fn insert_project_root_folder(
    app: &TestApp,
    tenant_id: Uuid,
    project_id: Uuid,
    created_by: Uuid,
) -> Uuid {
    let folder_id = Uuid::new_v4();
    drive_folders::ActiveModel {
        id: Set(folder_id),
        name: Set("project-root".into()),
        parent_id: Set(None),
        tenant_id: Set(tenant_id),
        project_id: Set(Some(project_id)),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project root folder");
    folder_id
}

async fn insert_plain_folder(app: &TestApp, tenant_id: Uuid, created_by: Uuid) -> Uuid {
    let folder_id = Uuid::new_v4();
    drive_folders::ActiveModel {
        id: Set(folder_id),
        name: Set("plain".into()),
        parent_id: Set(None),
        tenant_id: Set(tenant_id),
        project_id: Set(None),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert plain folder");
    folder_id
}

async fn insert_file(app: &TestApp, tenant_id: Uuid, folder_id: Uuid, uploader: Uuid) -> Uuid {
    let now = chrono::Utc::now();
    let folder = drive_folders::Entity::find_by_id(folder_id)
        .one(&app.state.db)
        .await
        .expect("load folder")
        .expect("folder exists");
    let file_id = Uuid::new_v4();
    drive_files::ActiveModel {
        id: Set(file_id),
        name: Set("note.txt".into()),
        size: Set(5),
        mime_type: Set("text/plain".into()),
        storage_type: Set(drive_files::StorageType::Local),
        storage_key: Set(Uuid::new_v4().to_string()),
        tenant_id: Set(tenant_id),
        project_id: Set(folder.project_id),
        uploader_id: Set(uploader),
        folder_id: Set(Some(folder_id)),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        content_hash: Set(None),
    }
    .insert(&app.state.db)
    .await
    .expect("insert file");
    file_id
}

async fn add_member(app: &TestApp, project_id: Uuid, user_id: Uuid) {
    crate::common::ensure_tenant_member_for_project(&app.state.db, project_id, user_id).await;
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(project_members::ProjectRole::Member),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project member");
    // TASK-501 より前と同じく、載せた人だけが入れる形にする
    crate::common::stop_inheriting(&app.state.db, project_id).await;
}

async fn folder_project_id(app: &TestApp, folder_id: Uuid) -> Option<Uuid> {
    drive_folders::Entity::find_by_id(folder_id)
        .one(&app.state.db)
        .await
        .expect("load folder")
        .expect("folder exists")
        .project_id
}

async fn file_project_id(app: &TestApp, file_id: Uuid) -> Option<Uuid> {
    drive_files::Entity::find_by_id(file_id)
        .one(&app.state.db)
        .await
        .expect("load file")
        .expect("file exists")
        .project_id
}

fn folders_url(app: &TestApp, tenant_id: Uuid) -> String {
    format!("{}/v1/tenants/{tenant_id}/drive/folders", app.base_url())
}

/// プロジェクトフォルダの下に作った子フォルダは `project_id` を継承する。
#[tokio::test]
#[serial_test::serial(drive)]
async fn a_child_of_a_project_folder_inherits_the_project() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    let response = app
        .client()
        .post(folders_url(&app, tp.tenant_id))
        .json(&serde_json::json!({ "name": "child", "parent_id": root }))
        .send()
        .await
        .expect("create folder");
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: serde_json::Value = response.json().await.expect("json");
    let child_id: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");

    assert_eq!(
        folder_project_id(&app, child_id).await,
        Some(tp.project_id),
        "継承しないと、この中のファイルが一般ファイル扱いになり非メンバーへ漏れる"
    );

    // 対照: 親なしで作ったフォルダは一般フォルダのまま
    let response = app
        .client()
        .post(folders_url(&app, tp.tenant_id))
        .json(&serde_json::json!({ "name": "top" }))
        .send()
        .await
        .expect("create folder");
    let body: serde_json::Value = response.json().await.expect("json");
    let top_id: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");
    assert_eq!(folder_project_id(&app, top_id).await, None);
}

/// 入れないプロジェクトのフォルダ配下には子フォルダを作れない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn creating_a_child_under_a_foreign_project_folder_is_forbidden() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let project_b = insert_extra_project(&app, tp.tenant_id).await;
    let root_b = insert_project_root_folder(&app, tp.tenant_id, project_b, owner.id).await;

    // B をメンバー指定して絞り込み状態にする（#568: 未指定はテナント全体に開放）
    let member = app.insert_user(false, false).await;
    add_member(&app, project_b, member.id).await;

    let attacker = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, attacker.id).await;

    app.reset_session_client();
    app.login_session_no_content(&attacker.email, &attacker.password)
        .await;
    let forbidden = app
        .client()
        .post(folders_url(&app, tp.tenant_id))
        .json(&serde_json::json!({ "name": "child", "parent_id": root_b }))
        .send()
        .await
        .expect("create folder");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    // 対照: B のメンバーは作れる（過剰拒否でない）
    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    let created = app
        .client()
        .post(folders_url(&app, tp.tenant_id))
        .json(&serde_json::json!({ "name": "child", "parent_id": root_b }))
        .send()
        .await
        .expect("create folder");
    assert_eq!(created.status(), StatusCode::CREATED);
}

/// フォルダの作成と削除はテナント単位で直列化する。
///
/// 作成: 移動をトランザクションへ入れるだけでは足りない。ACL と親の `project_id` を
/// 読んでから書くまでの間に別のリクエストが割り込めるので、一般フォルダをプロジェクト
/// 配下へ移動している最中にそのフォルダへ子を作ると、子は移動前の `project_id = NULL`
/// を継承したまま残り、直したはずの ACL 漏れが再発する。
///
/// 削除: 子の有無を読んでから消すまでの間に子を作られると、`parent_id` の
/// ON DELETE SET NULL でその子が `parent_id = NULL` かつ `project_id = Some` のまま
/// ドライブ直下へ出る。これは自動生成のプロジェクトルートと同じ形なので、以後は更新も
/// 削除も 409 で拒まれ、API から片付けられなくなる（`drive_files` と違い、この表には
/// 受け止める CHECK が無い）。
///
/// ここではテスト側が同じ鍵でロックを握り、握っているあいだ処理が進まないこと・
/// 離した後に完了することを見る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn creating_and_deleting_a_folder_wait_for_the_tenant_drive_lock() {
    for deleting in [false, true] {
        let mut app = TestApp::new().await;

        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;
        let plain = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

        app.reset_session_client();
        app.login_session_no_content(&owner.email, &owner.password)
            .await;

        // 同じ鍵をテスト側のトランザクションで握る
        let blocker = app.state.db.begin().await.expect("begin blocker");
        crate::common::execute_advisory_lock(
            &blocker,
            service::drive::tenant_drive_lock_key(tp.tenant_id),
        )
        .await;

        let url = folders_url(&app, tp.tenant_id);
        let client = app.client().clone();
        let pending = tokio::spawn(async move {
            if deleting {
                client
                    .delete(format!("{url}/{plain}"))
                    .send()
                    .await
                    .expect("delete folder")
            } else {
                client
                    .post(url)
                    .json(&serde_json::json!({ "name": "child", "parent_id": root }))
                    .send()
                    .await
                    .expect("create folder")
            }
        });

        // 握っているあいだは進まない（ロックが無いと即座に応答が返る）
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !pending.is_finished(),
            "テナントの Drive ロックを待たずに通っている（deleting={deleting}）"
        );

        blocker.rollback().await.expect("release blocker");

        let response = tokio::time::timeout(std::time::Duration::from_secs(10), pending)
            .await
            .expect("ロック解放後に完了する")
            .expect("join");
        if deleting {
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        } else {
            assert_eq!(response.status(), StatusCode::CREATED);
            let body: serde_json::Value = response.json().await.expect("json");
            assert_eq!(
                body["project_id"].as_str().map(str::to_string),
                Some(tp.project_id.to_string()),
                "ロック取得後に読んだ親の project_id を継承する"
            );
        }
    }
}

/// フォルダ移動で配下のフォルダ・ファイルの `project_id` が揃う。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_a_folder_syncs_the_project_of_everything_underneath() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;
    let plain = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    // 一般フォルダの下に 2 段の階層とファイルを作る
    let mut ids = Vec::new();
    let mut parent = plain;
    for name in ["mid", "leaf"] {
        let response = app
            .client()
            .post(folders_url(&app, tp.tenant_id))
            .json(&serde_json::json!({ "name": name, "parent_id": parent }))
            .send()
            .await
            .expect("create folder");
        let body: serde_json::Value = response.json().await.expect("json");
        parent = body["id"].as_str().expect("id").parse().expect("uuid");
        ids.push(parent);
    }
    let leaf_file = insert_file(&app, tp.tenant_id, parent, owner.id).await;
    assert_eq!(file_project_id(&app, leaf_file).await, None);

    // 一般フォルダをプロジェクトフォルダの下へ移す
    let moved = app
        .client()
        .patch(format!("{}/{plain}", folders_url(&app, tp.tenant_id)))
        .json(&serde_json::json!({ "parent_id": root }))
        .send()
        .await
        .expect("move folder");
    assert_eq!(moved.status(), StatusCode::OK);
    let body: serde_json::Value = moved.json().await.expect("json");
    assert_eq!(
        body["project_id"].as_str().map(str::to_string),
        Some(tp.project_id.to_string()),
        "レスポンスも同期後の project_id を返す"
    );

    assert_eq!(folder_project_id(&app, plain).await, Some(tp.project_id));
    for id in &ids {
        assert_eq!(
            folder_project_id(&app, *id).await,
            Some(tp.project_id),
            "配下フォルダが取り残されると階層と認可が食い違う"
        );
    }
    assert_eq!(file_project_id(&app, leaf_file).await, Some(tp.project_id));

    // 戻すと一般ファイルへ戻る（片道だけ同期していないこと）
    let moved_back = app
        .client()
        .patch(format!("{}/{plain}", folders_url(&app, tp.tenant_id)))
        .json(&serde_json::json!({ "parent_id": serde_json::Value::Null }))
        .send()
        .await
        .expect("move folder back");
    assert_eq!(moved_back.status(), StatusCode::OK);
    assert_eq!(folder_project_id(&app, plain).await, None);
    assert_eq!(file_project_id(&app, leaf_file).await, None);
}

/// 入れないプロジェクトへフォルダを送り込めない／そこから持ち出せない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_across_a_project_boundary_is_forbidden() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let project_b = insert_extra_project(&app, tp.tenant_id).await;
    let root_b = insert_project_root_folder(&app, tp.tenant_id, project_b, owner.id).await;
    let member = app.insert_user(false, false).await;
    add_member(&app, project_b, member.id).await;

    let attacker = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, attacker.id).await;

    app.reset_session_client();
    app.login_session_no_content(&attacker.email, &attacker.password)
        .await;

    // 自分の一般フォルダを B のフォルダ配下へ送り込む
    let response = app
        .client()
        .post(folders_url(&app, tp.tenant_id))
        .json(&serde_json::json!({ "name": "mine" }))
        .send()
        .await
        .expect("create folder");
    let body: serde_json::Value = response.json().await.expect("json");
    let mine: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");

    let into_b = app
        .client()
        .patch(format!("{}/{mine}", folders_url(&app, tp.tenant_id)))
        .json(&serde_json::json!({ "parent_id": root_b }))
        .send()
        .await
        .expect("move into b");
    assert_eq!(
        into_b.status(),
        StatusCode::FORBIDDEN,
        "移動先の ACL を見ないと他人のプロジェクトへ置ける"
    );

    // B 配下のフォルダを持ち出す（移動元の ACL）
    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    let response = app
        .client()
        .post(folders_url(&app, tp.tenant_id))
        .json(&serde_json::json!({ "name": "inside-b", "parent_id": root_b }))
        .send()
        .await
        .expect("create folder");
    let body: serde_json::Value = response.json().await.expect("json");
    let inside_b: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");

    app.reset_session_client();
    app.login_session_no_content(&attacker.email, &attacker.password)
        .await;
    let out_of_b = app
        .client()
        .patch(format!("{}/{inside_b}", folders_url(&app, tp.tenant_id)))
        .json(&serde_json::json!({ "parent_id": serde_json::Value::Null }))
        .send()
        .await
        .expect("move out of b");
    assert_eq!(
        out_of_b.status(),
        StatusCode::FORBIDDEN,
        "移動元の ACL を見ないと他人のプロジェクトから持ち出せる"
    );
}

/// 入れないプロジェクトのフォルダへファイルを送り込めない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_a_file_into_a_foreign_project_folder_is_forbidden() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let project_b = insert_extra_project(&app, tp.tenant_id).await;
    let root_b = insert_project_root_folder(&app, tp.tenant_id, project_b, owner.id).await;
    let member = app.insert_user(false, false).await;
    add_member(&app, project_b, member.id).await;

    let attacker = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, attacker.id).await;
    let plain = insert_plain_folder(&app, tp.tenant_id, attacker.id).await;
    let file = insert_file(&app, tp.tenant_id, plain, attacker.id).await;

    app.reset_session_client();
    app.login_session_no_content(&attacker.email, &attacker.password)
        .await;
    let forbidden = app
        .client()
        .patch(format!(
            "{}/v1/tenants/{}/drive/files/{file}",
            app.base_url(),
            tp.tenant_id
        ))
        .json(&serde_json::json!({ "folder_id": root_b }))
        .send()
        .await
        .expect("move file");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    // 対照: B のメンバーなら同じ移動ができる
    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    let allowed = app
        .client()
        .patch(format!(
            "{}/v1/tenants/{}/drive/files/{file}",
            app.base_url(),
            tp.tenant_id
        ))
        .json(&serde_json::json!({ "folder_id": root_b }))
        .send()
        .await
        .expect("move file");
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(file_project_id(&app, file).await, Some(project_b));
}

/// 自動生成のプロジェクトルートフォルダは、空でも削除・移動できない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn the_project_root_folder_cannot_be_deleted_or_moved() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;
    let plain = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    // 中身が無くても消せない（プロジェクト削除の CASCADE に任せる）
    let deleted = app
        .client()
        .delete(format!("{}/{root}", folders_url(&app, tp.tenant_id)))
        .send()
        .await
        .expect("delete root");
    assert_eq!(deleted.status(), StatusCode::CONFLICT);

    let moved = app
        .client()
        .patch(format!("{}/{root}", folders_url(&app, tp.tenant_id)))
        .json(&serde_json::json!({ "parent_id": plain }))
        .send()
        .await
        .expect("move root");
    assert_eq!(moved.status(), StatusCode::CONFLICT);

    // 対照: 名前の変更は通る（ルートを全面凍結していない）
    let renamed = app
        .client()
        .patch(format!("{}/{root}", folders_url(&app, tp.tenant_id)))
        .json(&serde_json::json!({ "name": "renamed" }))
        .send()
        .await
        .expect("rename root");
    assert_eq!(renamed.status(), StatusCode::OK);

    // 対照: 普通のフォルダは空なら消せる
    let deleted_plain = app
        .client()
        .delete(format!("{}/{plain}", folders_url(&app, tp.tenant_id)))
        .send()
        .await
        .expect("delete plain");
    assert_eq!(deleted_plain.status(), StatusCode::NO_CONTENT);
}

/// 「書き手が入れないプロジェクトへ移されうるファイル」の前提を組む。
///
/// 戻り値は (テナント, 移動先のプロジェクト, ファイル, そのファイルの URL)。書き手でログイン済み。
async fn setup_file_that_can_be_moved_away(app: &mut TestApp) -> (Uuid, Uuid, Uuid, String) {
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    // 書き手はプロジェクト A のメンバー。B には入れない
    let writer = app.insert_user(false, false).await;
    add_member(app, tp.project_id, writer.id).await;
    let project_b = insert_extra_project(app, tp.tenant_id).await;
    // メンバーが 1 人も居ないプロジェクトはテナント全体へ開くので（access::tenant_member_can_enter）、
    // 別の利用者を入れて閉じた状態にする。そうしないと writer も入れてしまう
    let stranger = app.insert_user(false, false).await;
    add_member(app, project_b, stranger.id).await;

    let root_a = insert_project_root_folder(app, tp.tenant_id, tp.project_id, owner.id).await;
    let file = insert_file(app, tp.tenant_id, root_a, owner.id).await;

    app.reset_session_client();
    app.login_session_no_content(&writer.email, &writer.password)
        .await;

    let file_url = format!(
        "{}/v1/tenants/{}/drive/files/{file}",
        app.base_url(),
        tp.tenant_id
    );
    (tp.tenant_id, project_b, file, file_url)
}

/// 対象の行を `FOR UPDATE` で握る。握っているあいだ、行ロックを取る経路は進まない。
async fn lock_file_row<C: sea_orm::ConnectionTrait>(conn: &C, file: Uuid) {
    crate::common::execute_sql(
        conn,
        "SELECT id FROM drive_files WHERE id = $1 FOR UPDATE",
        vec![file.into()],
    )
    .await;
}

/// ロックを握ったまま、そのファイルを別プロジェクトへ移して確定させる。
async fn move_file_to_project(blocker: sea_orm::DatabaseTransaction, file: Uuid, project: Uuid) {
    crate::common::execute_sql(
        &blocker,
        "UPDATE drive_files SET project_id = $1 WHERE id = $2",
        vec![project.into(), file.into()],
    )
    .await;
    blocker.commit().await.expect("commit blocker");
}

/// ロックを待っているあいだにファイルが別プロジェクトへ移ったら、更新は拒む。
///
/// 取得と認可をロックの外で済ませると、ロックを待っているあいだに別のリクエストが
/// そのファイルを自分の入れないプロジェクトへ移していても、古いモデルと古い認可結果の
/// まま名前を変えたりルートへ持ち出したりできる。ここではテスト側が同じ鍵でロックを
/// 握り、握っているあいだに移動を確定させてから離す。
#[tokio::test]
#[serial_test::serial(drive)]
async fn updating_a_file_re_authorizes_after_waiting_for_the_lock() {
    let mut app = TestApp::new().await;
    let (tenant_id, project_b, file, file_url) = setup_file_that_can_be_moved_away(&mut app).await;

    // 対照: 移動していなければ同じ要求が通る（過剰拒否になっていないこと）
    let allowed = app
        .client()
        .patch(&file_url)
        .json(&serde_json::json!({ "name": "before.txt" }))
        .send()
        .await
        .expect("rename file");
    assert_eq!(allowed.status(), StatusCode::OK);

    // 同じ鍵をテスト側のトランザクションで握る
    let blocker = app.state.db.begin().await.expect("begin blocker");
    crate::common::execute_advisory_lock(
        &blocker,
        service::drive::tenant_drive_lock_key(tenant_id),
    )
    .await;

    let client = app.client().clone();
    let pending_url = file_url.clone();
    let pending = tokio::spawn(async move {
        client
            .patch(pending_url)
            .json(&serde_json::json!({ "name": "renamed-after-move.txt" }))
            .send()
            .await
            .expect("rename file")
    });

    // 握っているあいだは進まない（ロックが無いと即座に 200 が返る）
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !pending.is_finished(),
        "テナントの Drive ロックを待たずに更新が通っている"
    );

    // ロックを握ったまま、書き手が入れないプロジェクトへ移して確定させる
    move_file_to_project(blocker, file, project_b).await;

    let response = tokio::time::timeout(std::time::Duration::from_secs(10), pending)
        .await
        .expect("ロック解放後に完了する")
        .expect("join");
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "ロック待ちのあいだに移ったファイルを、古い認可結果のまま更新できている"
    );

    // 名前も変わっていない（ロックの内側で弾けている）
    let after = drive_files::Entity::find_by_id(file)
        .one(&app.state.db)
        .await
        .expect("load file")
        .expect("file exists");
    assert_eq!(after.name, "before.txt");
    assert_eq!(after.project_id, Some(project_b));
}

/// アップロードを待っているあいだにファイルが別プロジェクトへ移ったら、本文更新は拒む。
///
/// `update_file_content` は行を `FOR UPDATE` で読み直しているのに、認可だけがロックの外に
/// 残っていた。しかもこの経路の窓はロック待ちではなく**アップロードの完走ぶん**なので、
/// `update_file` より長い。ここではテスト側が対象行を握り、握っているあいだに移動を
/// 確定させてから離す。
#[tokio::test]
#[serial_test::serial(drive)]
async fn updating_file_content_re_authorizes_after_taking_the_row_lock() {
    let mut app = TestApp::new().await;
    let (_tenant_id, project_b, file, file_url) = setup_file_that_can_be_moved_away(&mut app).await;
    let content_url = format!("{file_url}/content");

    // 対照: 移動していなければ本文を書き換えられる（過剰拒否になっていないこと）
    let allowed = app
        .client()
        .put(&content_url)
        .json(&serde_json::json!({ "content": "before" }))
        .send()
        .await
        .expect("update content");
    assert_eq!(allowed.status(), StatusCode::OK);

    let blocker = app.state.db.begin().await.expect("begin blocker");
    lock_file_row(&blocker, file).await;

    let client = app.client().clone();
    let pending_url = content_url.clone();
    let pending = tokio::spawn(async move {
        client
            .put(pending_url)
            .json(&serde_json::json!({ "content": "after-move" }))
            .send()
            .await
            .expect("update content")
    });

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !pending.is_finished(),
        "対象行のロックを待たずに本文更新が通っている"
    );

    move_file_to_project(blocker, file, project_b).await;

    let response = tokio::time::timeout(std::time::Duration::from_secs(10), pending)
        .await
        .expect("ロック解放後に完了する")
        .expect("join");
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "移動後のファイルの本文を、古い認可結果のまま差し替えられている"
    );

    // 差し替わっていない（ロックの内側で弾けている）
    let after = drive_files::Entity::find_by_id(file)
        .one(&app.state.db)
        .await
        .expect("load file")
        .expect("file exists");
    assert_eq!(after.size, "before".len() as i64);
    assert_eq!(after.project_id, Some(project_b));
}

/// 読んでから消すまでのあいだにファイルが別プロジェクトへ移ったら、削除も拒む。
///
/// `delete_file` はトランザクションすら張らず、別々の接続で読んでから消していた。
#[tokio::test]
#[serial_test::serial(drive)]
async fn deleting_a_file_re_authorizes_after_taking_the_row_lock() {
    let mut app = TestApp::new().await;
    let (_tenant_id, project_b, file, file_url) = setup_file_that_can_be_moved_away(&mut app).await;

    let blocker = app.state.db.begin().await.expect("begin blocker");
    lock_file_row(&blocker, file).await;

    let client = app.client().clone();
    let pending_url = file_url.clone();
    let pending = tokio::spawn(async move {
        client
            .delete(pending_url)
            .send()
            .await
            .expect("delete file")
    });

    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !pending.is_finished(),
        "対象行のロックを待たずに削除が通っている"
    );

    move_file_to_project(blocker, file, project_b).await;

    let response = tokio::time::timeout(std::time::Duration::from_secs(10), pending)
        .await
        .expect("ロック解放後に完了する")
        .expect("join");
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "移動後のファイルを、古い認可結果のまま消せている"
    );

    // 行が残っている
    assert!(
        drive_files::Entity::find_by_id(file)
            .one(&app.state.db)
            .await
            .expect("load file")
            .is_some(),
        "拒否されたのに行が消えている"
    );
}

/// 一覧の各絞り込みが返すフォルダの id を、並びに依存しない形で取る。
async fn list_folder_ids(app: &TestApp, tenant_id: Uuid, query: &str) -> Vec<Uuid> {
    let response = app
        .client()
        .get(format!("{}?{query}", folders_url(app, tenant_id)))
        .send()
        .await
        .expect("list folders");
    assert_eq!(response.status(), StatusCode::OK, "query: {query}");
    let body: Vec<serde_json::Value> = response.json().await.expect("json");
    sorted(
        body.iter()
            .map(|f| f["id"].as_str().expect("id").parse().expect("uuid"))
            .collect(),
    )
}

async fn create_child_folder(app: &TestApp, tenant_id: Uuid, parent: Uuid, name: &str) -> Uuid {
    let response = app
        .client()
        .post(folders_url(app, tenant_id))
        .json(&serde_json::json!({ "name": name, "parent_id": parent }))
        .send()
        .await
        .expect("create folder");
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: serde_json::Value = response.json().await.expect("json");
    body["id"].as_str().expect("id").parse().expect("uuid")
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort();
    ids
}

/// `project_id + root_only` でプロジェクトのルートがちょうど 1 件返る。
/// `parent_id` は直下だけ（孫は含まない）、省略時は従来どおり全階層・全プロジェクト。
#[tokio::test]
#[serial_test::serial(drive)]
async fn listing_folders_filters_by_project_parent_and_root() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let project_b = insert_extra_project(&app, tp.tenant_id).await;
    let root_a = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;
    let root_b = insert_project_root_folder(&app, tp.tenant_id, project_b, owner.id).await;
    let plain = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let child = create_child_folder(&app, tp.tenant_id, root_a, "docs").await;
    let grandchild = create_child_folder(&app, tp.tenant_id, child, "deep").await;

    assert_eq!(
        list_folder_ids(
            &app,
            tp.tenant_id,
            &format!("project_id={}&root_only=true", tp.project_id)
        )
        .await,
        vec![root_a],
        "プロジェクトのルートだけが 1 件返る"
    );
    assert_eq!(
        list_folder_ids(&app, tp.tenant_id, &format!("project_id={}", tp.project_id)).await,
        sorted(vec![root_a, child, grandchild]),
        "project_id だけなら配下の全階層"
    );
    assert_eq!(
        list_folder_ids(&app, tp.tenant_id, &format!("parent_id={root_a}")).await,
        vec![child],
        "parent_id は直下だけで孫を含まない"
    );
    assert_eq!(
        list_folder_ids(&app, tp.tenant_id, "root_only=true").await,
        sorted(vec![root_a, root_b, plain]),
        "root_only だけならテナントの全ルート"
    );
    assert_eq!(
        list_folder_ids(&app, tp.tenant_id, "").await,
        sorted(vec![root_a, root_b, plain, child, grandchild]),
        "省略時は従来どおり全件"
    );

    let both = app
        .client()
        .get(format!(
            "{}?parent_id={root_a}&root_only=true",
            folders_url(&app, tp.tenant_id)
        ))
        .send()
        .await
        .expect("list folders");
    assert_eq!(
        both.status(),
        StatusCode::BAD_REQUEST,
        "parent_id と root_only の同時指定は 400"
    );
}

/// `project_id` を指定した一覧は、そのプロジェクトに入れない人には 403。
#[tokio::test]
#[serial_test::serial(drive)]
async fn listing_folders_of_a_foreign_project_is_forbidden() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let project_b = insert_extra_project(&app, tp.tenant_id).await;
    let root_b = insert_project_root_folder(&app, tp.tenant_id, project_b, owner.id).await;

    // B をメンバー指定して絞り込み状態にする（#568: 未指定はテナント全体に開放）
    let member = app.insert_user(false, false).await;
    add_member(&app, project_b, member.id).await;

    let outsider = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, outsider.id).await;

    let query = format!("project_id={project_b}&root_only=true");

    app.reset_session_client();
    app.login_session_no_content(&outsider.email, &outsider.password)
        .await;
    let forbidden = app
        .client()
        .get(format!("{}?{query}", folders_url(&app, tp.tenant_id)))
        .send()
        .await
        .expect("list folders");
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    // 対照: B のメンバーはルートを取れる（過剰拒否でない）
    app.reset_session_client();
    app.login_session_no_content(&member.email, &member.password)
        .await;
    assert_eq!(
        list_folder_ids(&app, tp.tenant_id, &query).await,
        vec![root_b]
    );
}

fn shares_url(app: &TestApp, tenant_id: Uuid, folder_id: Uuid) -> String {
    format!("{}/{folder_id}/shares", folders_url(app, tenant_id))
}

/// プロジェクトから外れたフォルダ作成者は、そのフォルダの共有を一覧・作成・削除できない。
/// 共有を作れると、公開リンクや自分宛て共有で外されたプロジェクトのファイルを読み直せる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn a_creator_removed_from_the_project_cannot_manage_its_folder_shares() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;

    // メンバー指定で絞り込み、作成者 U を後から外しても P が閉じたままになるようにする
    let member = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, member.id).await;
    let creator = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, creator.id).await;

    app.reset_session_client();
    app.login_session_no_content(&creator.email, &creator.password)
        .await;
    let folder = create_child_folder(&app, tp.tenant_id, root, "mine").await;

    // 対照: プロジェクトに入れる作成者は共有を作れる（過剰拒否でない）
    let response = app
        .client()
        .post(shares_url(&app, tp.tenant_id, folder))
        .json(&serde_json::json!({ "type": "public_link", "permission": "viewer" }))
        .send()
        .await
        .expect("create share");
    assert_eq!(response.status(), StatusCode::CREATED);
    let body: serde_json::Value = response.json().await.expect("json");
    let share_id: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");

    project_members::Entity::delete_many()
        .filter(project_members::Column::ProjectId.eq(tp.project_id))
        .filter(project_members::Column::UserId.eq(creator.id))
        .exec(&app.state.db)
        .await
        .expect("remove creator from project");

    for body in [
        serde_json::json!({ "type": "public_link", "permission": "viewer" }),
        serde_json::json!({ "type": "user", "user_id": creator.id, "permission": "viewer" }),
    ] {
        let response = app
            .client()
            .post(shares_url(&app, tp.tenant_id, folder))
            .json(&body)
            .send()
            .await
            .expect("create share");
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "外された作成者が共有を作れると、プロジェクトのファイルを読み直せる: {body}"
        );
    }
    let listed = app
        .client()
        .get(shares_url(&app, tp.tenant_id, folder))
        .send()
        .await
        .expect("list shares");
    assert_eq!(listed.status(), StatusCode::FORBIDDEN);
    let deleted = app
        .client()
        .delete(format!(
            "{}/{share_id}",
            shares_url(&app, tp.tenant_id, folder)
        ))
        .send()
        .await
        .expect("delete share");
    assert_eq!(deleted.status(), StatusCode::FORBIDDEN);

    // 対照: テナントオーナーは作成者でなくても共有を作れる
    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let response = app
        .client()
        .post(shares_url(&app, tp.tenant_id, folder))
        .json(&serde_json::json!({ "type": "public_link", "permission": "viewer" }))
        .send()
        .await
        .expect("create share");
    assert_eq!(response.status(), StatusCode::CREATED);
}

/// 親の下に一般フォルダを直に挿す（API を通さず、深い木を速く作る）。
async fn insert_child_folder(
    app: &TestApp,
    tenant_id: Uuid,
    parent: Uuid,
    created_by: Uuid,
) -> Uuid {
    let folder_id = Uuid::new_v4();
    drive_folders::ActiveModel {
        id: Set(folder_id),
        name: Set(format!("child-{folder_id}")),
        parent_id: Set(Some(parent)),
        tenant_id: Set(tenant_id),
        project_id: Set(None),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert child folder");
    folder_id
}

/// フォルダを `parent` の下（`None` ならルート）へ移し、その 1 要求で発行された SELECT を数える。
async fn move_folder_counting_selects(
    app: &TestApp,
    tenant_id: Uuid,
    folder: Uuid,
    parent: Option<Uuid>,
    label: &str,
) -> usize {
    app.clear_sql_log();
    let response = app
        .client()
        .patch(format!("{}/{folder}", folders_url(app, tenant_id)))
        .json(&serde_json::json!({ "parent_id": parent }))
        .send()
        .await
        .expect("move folder");
    assert_eq!(response.status(), StatusCode::OK, "{label}");
    let selects = app
        .sql_since_clear()
        .iter()
        .filter(|sql| {
            let head = sql.trim_start();
            head.starts_with("SELECT") || head.starts_with("WITH")
        })
        .count();
    eprintln!("TASK-630 move {label}: selects={selects}");
    selects
}

/// 配下の `project_id` を揃える読みは、木の深さと幅に依らない数の SELECT で済む。
///
/// 配下が空・深さ 100 の鎖・幅の広い 3 段（5 → 25 → 125）を同じプロジェクトへ移し、
/// SELECT の数が揃うことと、配下のフォルダとファイルがすべて揃うことを見る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_a_folder_reads_its_descendants_in_a_fixed_number_of_selects() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;

    let empty = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

    let chain_top = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    let mut chain = Vec::new();
    let mut parent = chain_top;
    for _ in 0..100 {
        parent = insert_child_folder(&app, tp.tenant_id, parent, owner.id).await;
        chain.push(parent);
    }
    let chain_files = vec![
        insert_file(&app, tp.tenant_id, chain[49], owner.id).await,
        insert_file(&app, tp.tenant_id, chain[99], owner.id).await,
    ];

    let wide_top = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    let mut wide = Vec::new();
    let mut level = vec![wide_top];
    for _ in 0..3 {
        let mut next = Vec::new();
        for folder in &level {
            for _ in 0..5 {
                next.push(insert_child_folder(&app, tp.tenant_id, *folder, owner.id).await);
            }
        }
        wide.extend(next.iter().copied());
        level = next;
    }
    assert_eq!(wide.len(), 5 + 25 + 125);
    let wide_files = vec![
        insert_file(&app, tp.tenant_id, wide[0], owner.id).await,
        insert_file(&app, tp.tenant_id, wide[154], owner.id).await,
    ];

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    let empty_in =
        move_folder_counting_selects(&app, tp.tenant_id, empty, Some(root), "empty in").await;
    let chain_in =
        move_folder_counting_selects(&app, tp.tenant_id, chain_top, Some(root), "chain100 in")
            .await;
    let wide_in =
        move_folder_counting_selects(&app, tp.tenant_id, wide_top, Some(root), "wide5x3 in").await;
    assert_eq!(
        chain_in, empty_in,
        "深さ 100 の鎖でも、配下の読みは段の数だけ増えない"
    );
    assert_eq!(
        wide_in, empty_in,
        "幅の広い木でも、配下の読みは段の数だけ増えない"
    );

    for folder in [empty, chain_top, wide_top]
        .iter()
        .chain(&chain)
        .chain(&wide)
    {
        assert_eq!(
            folder_project_id(&app, *folder).await,
            Some(tp.project_id),
            "配下フォルダが取り残されると階層と認可が食い違う"
        );
    }
    for file in chain_files.iter().chain(&wide_files) {
        assert_eq!(file_project_id(&app, *file).await, Some(tp.project_id));
    }

    // 戻すと一般へ戻る。戻しも深さに依らない数で、他の木には及ばない
    let empty_out =
        move_folder_counting_selects(&app, tp.tenant_id, empty, None, "empty out").await;
    let chain_out =
        move_folder_counting_selects(&app, tp.tenant_id, chain_top, None, "chain100 out").await;
    assert_eq!(chain_out, empty_out);
    for folder in [empty, chain_top].iter().chain(&chain) {
        assert_eq!(folder_project_id(&app, *folder).await, None);
    }
    for file in &chain_files {
        assert_eq!(file_project_id(&app, *file).await, None);
    }
    assert_eq!(
        folder_project_id(&app, wide[154]).await,
        Some(tp.project_id)
    );
    assert_eq!(
        file_project_id(&app, wide_files[1]).await,
        Some(tp.project_id)
    );
}

/// 配下を集める処理は、循環が混ざっても止まり、起点を含めない。配下が空なら空を返す。
///
/// 循環は `validate_parent_folder` が作らせないが、万一混ざった時に移動のトランザクションが
/// 戻らなくなるのを避ける。
#[tokio::test]
#[serial_test::serial(drive)]
async fn collecting_descendants_stops_on_a_cycle_and_leaves_out_the_start() {
    let app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    // a → b → c → a の循環と、b の下の枝 d
    let a = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    let b = insert_child_folder(&app, tp.tenant_id, a, owner.id).await;
    let c = insert_child_folder(&app, tp.tenant_id, b, owner.id).await;
    let d = insert_child_folder(&app, tp.tenant_id, b, owner.id).await;
    drive_folders::ActiveModel {
        id: Set(a),
        parent_id: Set(Some(c)),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("close the cycle");

    // 止まらない時に試験が固まらないための見張り。速さは見ない
    let found = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        service::drive::descendant_folder_ids(&app.state.db, a),
    )
    .await
    .expect("循環で止まらない")
    .expect("collect descendants");
    assert_eq!(sorted(found), sorted(vec![b, c, d]));

    let leaf = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    let none = service::drive::descendant_folder_ids(&app.state.db, leaf)
        .await
        .expect("collect descendants");
    assert!(none.is_empty(), "{none:?}");

    // 循環を残さない（他の試験が Drive を辿る）
    drive_folders::ActiveModel {
        id: Set(a),
        parent_id: Set(None),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("open the cycle");
}

/// フォルダを `parent` の下へ移し、応答の状態を返す。循環で戻らない時に固まらないよう見張る（速さは見ない）。
async fn move_folder_status(
    app: &TestApp,
    tenant_id: Uuid,
    folder: Uuid,
    parent: Uuid,
) -> StatusCode {
    let request = app
        .client()
        .patch(format!("{}/{folder}", folders_url(app, tenant_id)))
        .json(&serde_json::json!({ "parent_id": parent }))
        .send();
    tokio::time::timeout(std::time::Duration::from_secs(60), request)
        .await
        .expect("移動の要求が戻らない")
        .expect("move folder")
        .status()
}

async fn folder_parent_id(app: &TestApp, folder_id: Uuid) -> Option<Uuid> {
    drive_folders::Entity::find_by_id(folder_id)
        .one(&app.state.db)
        .await
        .expect("load folder")
        .expect("folder exists")
        .parent_id
}

/// 親の付け替えを直に書く（循環を作る・解く）。
async fn set_folder_parent(app: &TestApp, folder_id: Uuid, parent: Option<Uuid>) {
    drive_folders::ActiveModel {
        id: Set(folder_id),
        parent_id: Set(parent),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("set folder parent");
}

/// 移動先が自身や子孫でないことの検めは、移動先の深さに依らない数の SELECT で済む。
///
/// 親の無い移動先・深さ 100 の鎖の底・3 段の木（3 → 9 → 27）の底へ、配下の無いフォルダを
/// それぞれ移し、SELECT の数が揃うことを見る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_into_a_deep_parent_checks_its_ancestors_in_a_fixed_number_of_selects() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let top = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

    let mut chain_bottom = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    for _ in 0..100 {
        chain_bottom = insert_child_folder(&app, tp.tenant_id, chain_bottom, owner.id).await;
    }

    let mut level = vec![insert_plain_folder(&app, tp.tenant_id, owner.id).await];
    for _ in 0..3 {
        let mut next = Vec::new();
        for folder in &level {
            for _ in 0..3 {
                next.push(insert_child_folder(&app, tp.tenant_id, *folder, owner.id).await);
            }
        }
        level = next;
    }
    assert_eq!(level.len(), 27);
    let wide_bottom = level[26];

    let movers = [
        insert_plain_folder(&app, tp.tenant_id, owner.id).await,
        insert_plain_folder(&app, tp.tenant_id, owner.id).await,
        insert_plain_folder(&app, tp.tenant_id, owner.id).await,
    ];

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    let into_top =
        move_folder_counting_selects(&app, tp.tenant_id, movers[0], Some(top), "into top").await;
    let into_chain = move_folder_counting_selects(
        &app,
        tp.tenant_id,
        movers[1],
        Some(chain_bottom),
        "into chain100 bottom",
    )
    .await;
    let into_wide = move_folder_counting_selects(
        &app,
        tp.tenant_id,
        movers[2],
        Some(wide_bottom),
        "into wide3x3 bottom",
    )
    .await;
    assert_eq!(
        into_chain, into_top,
        "深さ 100 の移動先でも、祖先の読みは段の数だけ増えない"
    );
    assert_eq!(
        into_wide, into_top,
        "3 段の木の底でも、祖先の読みは段の数だけ増えない"
    );

    assert_eq!(folder_parent_id(&app, movers[0]).await, Some(top));
    assert_eq!(folder_parent_id(&app, movers[1]).await, Some(chain_bottom));
    assert_eq!(folder_parent_id(&app, movers[2]).await, Some(wide_bottom));
}

/// 自身や子孫（深い子孫も）の下へは移せず、無関係のフォルダの下へは移せる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_a_folder_into_itself_or_a_descendant_is_rejected() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let folder = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    let mut descendants = Vec::new();
    let mut parent = folder;
    for _ in 0..100 {
        parent = insert_child_folder(&app, tp.tenant_id, parent, owner.id).await;
        descendants.push(parent);
    }
    let unrelated = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    assert_eq!(
        move_folder_status(&app, tp.tenant_id, folder, folder).await,
        StatusCode::BAD_REQUEST,
        "自身の下"
    );
    assert_eq!(
        move_folder_status(&app, tp.tenant_id, folder, descendants[0]).await,
        StatusCode::BAD_REQUEST,
        "子の下"
    );
    assert_eq!(
        move_folder_status(&app, tp.tenant_id, folder, descendants[99]).await,
        StatusCode::BAD_REQUEST,
        "100 段下の子孫の下"
    );
    assert_eq!(
        folder_parent_id(&app, folder).await,
        None,
        "断った移動は書かれない"
    );

    assert_eq!(
        move_folder_status(&app, tp.tenant_id, folder, unrelated).await,
        StatusCode::OK,
        "無関係のフォルダの下"
    );
    assert_eq!(folder_parent_id(&app, folder).await, Some(unrelated));
}

/// 移動先の祖先に、移すフォルダ自身を含む循環（a → b → c → a）が混ざっていても止まり、断る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn checking_ancestors_stops_on_a_cycle_through_the_moved_folder() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let a = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    let b = insert_child_folder(&app, tp.tenant_id, a, owner.id).await;
    let c = insert_child_folder(&app, tp.tenant_id, b, owner.id).await;
    set_folder_parent(&app, a, Some(c)).await;

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    assert_eq!(
        move_folder_status(&app, tp.tenant_id, a, b).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        folder_parent_id(&app, a).await,
        Some(c),
        "断った移動は書かれない"
    );

    // 循環を残さない（他の試験が Drive を辿る）
    set_folder_parent(&app, a, None).await;
}

/// 移動先の祖先に、移すフォルダを含まない循環（p → q → r → p）が混ざっていても止まり、移せる。
///
/// 一段ずつ辿る作りでは、ここで戻らなかった（テナントの Drive のロックを握ったまま）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn checking_ancestors_stops_on_a_cycle_away_from_the_moved_folder() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;

    let p = insert_plain_folder(&app, tp.tenant_id, owner.id).await;
    let q = insert_child_folder(&app, tp.tenant_id, p, owner.id).await;
    let r = insert_child_folder(&app, tp.tenant_id, q, owner.id).await;
    set_folder_parent(&app, p, Some(r)).await;
    let folder = insert_plain_folder(&app, tp.tenant_id, owner.id).await;

    app.reset_session_client();
    app.login_session_no_content(&owner.email, &owner.password)
        .await;

    assert_eq!(
        move_folder_status(&app, tp.tenant_id, folder, r).await,
        StatusCode::OK
    );
    assert_eq!(folder_parent_id(&app, folder).await, Some(r));

    // 循環を残さない（他の試験が Drive を辿る）
    set_folder_parent(&app, p, None).await;
}

// --- 共有の読みの側の守り（TASK-867） ---

/// プロジェクトに属すフォルダを直に挿す（API を通さず、深い木を速く作る）。
async fn insert_project_child_folder(
    app: &TestApp,
    tenant_id: Uuid,
    parent: Uuid,
    project_id: Uuid,
    created_by: Uuid,
) -> Uuid {
    let folder_id = Uuid::new_v4();
    drive_folders::ActiveModel {
        id: Set(folder_id),
        name: Set(format!("child-{folder_id}")),
        parent_id: Set(Some(parent)),
        tenant_id: Set(tenant_id),
        project_id: Set(Some(project_id)),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert project child folder");
    folder_id
}

async fn login_as(app: &mut TestApp, user: &crate::common::TestUser) {
    app.reset_session_client();
    app.login_session_no_content(&user.email, &user.password)
        .await;
}

/// 共有を API で作り、返ってきた行（`share_token` を含む）を返す。
async fn create_share_via_api(
    app: &TestApp,
    tenant_id: Uuid,
    folder: Uuid,
    body: serde_json::Value,
) -> serde_json::Value {
    let response = app
        .client()
        .post(shares_url(app, tenant_id, folder))
        .json(&body)
        .send()
        .await
        .expect("create share");
    assert_eq!(response.status(), StatusCode::CREATED, "{body}");
    response.json().await.expect("share json")
}

/// 共有の受け手の読み口と、トークンの読み口の状態（上から、受け手の session で見る 3 つ・
/// 認証無しでトークンを持つ者が見る 3 つ）。
async fn share_read_statuses(
    app: &TestApp,
    tenant_id: Uuid,
    folder: Uuid,
    file: Uuid,
    token: &str,
) -> Vec<(&'static str, StatusCode)> {
    let base = app.base_url();
    let mut out = Vec::new();
    for (label, url) in [
        (
            "メタデータ",
            format!("{base}/v1/tenants/{tenant_id}/drive/files/{file}"),
        ),
        ("本体", format!("{base}/v1/drive/files/{file}/content")),
        (
            "フォルダの一覧",
            format!("{base}/v1/tenants/{tenant_id}/drive/files?folder_id={folder}"),
        ),
    ] {
        let status = app
            .client()
            .get(url)
            .send()
            .await
            .expect("recipient read")
            .status();
        out.push((label, status));
    }
    let anonymous = reqwest::Client::new();
    for (label, url) in [
        (
            "トークンの本体",
            format!("{base}/v1/drive/files/{file}/content?token={token}"),
        ),
        (
            "公開リンクのフォルダ",
            format!("{base}/v1/drive/share/{token}"),
        ),
        (
            "公開リンクの一覧",
            format!("{base}/v1/drive/share/{token}/files"),
        ),
    ] {
        let status = anonymous
            .get(url)
            .send()
            .await
            .expect("token read")
            .status();
        out.push((label, status));
    }
    out
}

/// 読めない（403 か 404）こと。
fn assert_all_denied(statuses: &[(&'static str, StatusCode)], why: &str) {
    for (label, status) in statuses {
        assert!(
            *status == StatusCode::FORBIDDEN || *status == StatusCode::NOT_FOUND,
            "{label}: {why}（{status}）"
        );
    }
}

/// 古い経路（共有の確認の無い移動）で、フォルダと配下を `project_id` つきでプロジェクトの下へ置く。
/// この修正より前に移されて、共有の行が残ったままのデータを作る。
async fn adopt_without_api(
    app: &TestApp,
    folders: &[Uuid],
    top: Uuid,
    parent: Uuid,
    project: Uuid,
) {
    for folder in folders {
        let mut active: drive_folders::ActiveModel = drive_folders::Entity::find_by_id(*folder)
            .one(&app.state.db)
            .await
            .expect("load folder")
            .expect("folder exists")
            .into();
        active.project_id = Set(Some(project));
        if *folder == top {
            active.parent_id = Set(Some(parent));
        }
        active.update(&app.state.db).await.expect("adopt folder");
    }
}

/// プロジェクトに入れない X が一般フォルダに作った共有は、フォルダが後からプロジェクトの下へ
/// 移されても、そのプロジェクトのファイルを渡さない（利用者指定も公開リンクも、子孫のフォルダも）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn shares_made_by_someone_outside_the_project_stop_working_once_the_folder_moves_in() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;

    // Y はプロジェクトに載るメンバー。X はテナントには居るがプロジェクトに入れない
    let member = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, member.id).await;
    let outsider = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, outsider.id)
        .await;

    // X が一般フォルダを作り、自分あての共有と公開リンクを作っておく（今の仕様で通る）
    let folder = insert_plain_folder(&app, tp.tenant_id, outsider.id).await;
    let child = insert_child_folder(&app, tp.tenant_id, folder, outsider.id).await;
    login_as(&mut app, &outsider).await;
    create_share_via_api(
        &app,
        tp.tenant_id,
        folder,
        serde_json::json!({ "type": "user", "user_id": outsider.id, "permission": "viewer" }),
    )
    .await;
    let link = create_share_via_api(
        &app,
        tp.tenant_id,
        folder,
        serde_json::json!({ "type": "public_link", "permission": "viewer" }),
    )
    .await;
    let token = link["share_token"].as_str().expect("token").to_string();

    // 共有の確認が無かった頃の移動で、F が P の下に入り、共有の行だけが残っている状態にする
    // （今の移動 API は、共有があれば 409 で断る）。F と子孫に P のファイルを置く
    adopt_without_api(&app, &[folder, child], folder, root, tp.project_id).await;
    login_as(&mut app, &member).await;
    assert_eq!(folder_project_id(&app, folder).await, Some(tp.project_id));
    let file = insert_file(&app, tp.tenant_id, folder, member.id).await;
    let nested = insert_file(&app, tp.tenant_id, child, member.id).await;
    assert_eq!(file_project_id(&app, file).await, Some(tp.project_id));
    assert_eq!(file_project_id(&app, nested).await, Some(tp.project_id));

    // 対照: プロジェクトに入れる Y は、共有と関わりなく読める（ファイルも経路も実在する）
    let own = app
        .client()
        .get(format!(
            "{}/v1/tenants/{}/drive/files/{file}",
            app.base_url(),
            tp.tenant_id
        ))
        .send()
        .await
        .expect("member read");
    assert_eq!(own.status(), StatusCode::OK);

    login_as(&mut app, &outsider).await;
    for (label, folder_id, file_id) in [("直下", folder, file), ("子孫", child, nested)] {
        let statuses = share_read_statuses(&app, tp.tenant_id, folder_id, file_id, &token).await;
        assert_all_denied(
            &statuses,
            &format!("{label}: プロジェクトに入れない人の共有で読めてはならない"),
        );
    }
}

/// 対照: プロジェクトに入れる人が作った共有は、これまでどおり効く。作成者がプロジェクトから
/// 外れた後は、同じ共有が効かなくなる（`require_share_admin` が作成を断るのと同じ条件）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn shares_made_by_a_project_member_work_until_the_creator_leaves_the_project() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;

    let member = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, member.id).await;
    let other = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, other.id).await;
    let recipient = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, recipient.id)
        .await;

    login_as(&mut app, &member).await;
    let folder = create_child_folder(&app, tp.tenant_id, root, "shared").await;
    let child = create_child_folder(&app, tp.tenant_id, folder, "inner").await;
    let file = insert_file(&app, tp.tenant_id, child, member.id).await;
    create_share_via_api(
        &app,
        tp.tenant_id,
        folder,
        serde_json::json!({ "type": "user", "user_id": recipient.id, "permission": "viewer" }),
    )
    .await;
    let link = create_share_via_api(
        &app,
        tp.tenant_id,
        folder,
        serde_json::json!({ "type": "public_link", "permission": "viewer" }),
    )
    .await;
    let token = link["share_token"].as_str().expect("token").to_string();

    // 作成者が今もプロジェクトに入れる間は、受け手にも匿名にも効く（子孫のフォルダ越しも）
    login_as(&mut app, &recipient).await;
    let statuses = share_read_statuses(&app, tp.tenant_id, child, file, &token).await;
    // 本体はこの試験が実体を置かないので、認可を通った先の保存の欠け（500）で返る。403・404 でないことを見る
    for (label, status) in &statuses {
        if ["本体", "トークンの本体"].contains(label) {
            assert!(
                *status != StatusCode::FORBIDDEN && *status != StatusCode::NOT_FOUND,
                "{label}: {status}"
            );
        } else if *label != "公開リンクのフォルダ" && *label != "公開リンクの一覧"
        {
            assert_eq!(*status, StatusCode::OK, "{label}");
        }
    }
    // 公開リンクのフォルダと一覧は、共有の付いたフォルダ自身を引く
    let direct = share_read_statuses(&app, tp.tenant_id, folder, file, &token).await;
    for (label, status) in &direct {
        if ["公開リンクのフォルダ", "公開リンクの一覧"].contains(label) {
            assert_eq!(*status, StatusCode::OK, "{label}");
        }
    }

    // 作成者がプロジェクトから外れると、同じ共有は効かなくなる。ほかのメンバーが居ても同じ
    project_members::Entity::delete_many()
        .filter(project_members::Column::ProjectId.eq(tp.project_id))
        .filter(project_members::Column::UserId.eq(member.id))
        .exec(&app.state.db)
        .await
        .expect("remove creator from project");
    let after = share_read_statuses(&app, tp.tenant_id, child, file, &token).await;
    assert_all_denied(&after, "外れた作成者の共有は効かない");
    let after_direct = share_read_statuses(&app, tp.tenant_id, folder, file, &token).await;
    assert_all_denied(&after_direct, "外れた作成者の共有は効かない");
}

/// 共有の判定が発行する SELECT の数は、木の深さに依らない（祖先を段ごとに読まない）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn checking_a_share_reads_the_ancestors_in_a_fixed_number_of_selects() {
    let mut app = TestApp::new().await;

    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;
    let member = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, member.id).await;
    let recipient = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, recipient.id)
        .await;

    let mut counts = Vec::new();
    for depth in [2usize, 60] {
        let top =
            insert_project_child_folder(&app, tp.tenant_id, root, tp.project_id, member.id).await;
        drive_folder_shares::ActiveModel {
            id: Set(Uuid::new_v4()),
            folder_id: Set(top),
            shared_with_user_id: Set(Some(recipient.id)),
            share_token: Set(None),
            permission: Set(drive_folder_shares::SharePermission::Viewer),
            created_by: Set(member.id),
            expires_at: Set(None),
            created_at: Set(chrono::Utc::now().into()),
        }
        .insert(&app.state.db)
        .await
        .expect("insert user share");
        let mut bottom = top;
        for _ in 0..depth {
            bottom =
                insert_project_child_folder(&app, tp.tenant_id, bottom, tp.project_id, member.id)
                    .await;
        }
        let file = insert_file(&app, tp.tenant_id, bottom, member.id).await;

        login_as(&mut app, &recipient).await;
        app.clear_sql_log();
        let response = app
            .client()
            .get(format!(
                "{}/v1/tenants/{}/drive/files/{file}",
                app.base_url(),
                tp.tenant_id
            ))
            .send()
            .await
            .expect("recipient read");
        assert_eq!(response.status(), StatusCode::OK, "深さ {depth}");
        let selects = app
            .sql_since_clear()
            .iter()
            .filter(|sql| {
                let head = sql.trim_start();
                head.starts_with("SELECT") || head.starts_with("WITH")
            })
            .count();
        eprintln!("TASK-867 share check depth={depth}: selects={selects}");
        counts.push(selects);
    }
    assert_eq!(
        counts[0], counts[1],
        "共有の判定の SELECT が深さで増えている: {counts:?}"
    );
}

// --- 共有のあるフォルダの移動（TASK-867） ---

async fn move_with_body(
    app: &TestApp,
    tenant_id: Uuid,
    folder: Uuid,
    body: serde_json::Value,
) -> reqwest::Response {
    app.client()
        .patch(format!("{}/{folder}", folders_url(app, tenant_id)))
        .json(&body)
        .send()
        .await
        .expect("move folder")
}

async fn share_rows_under(app: &TestApp, folders: &[Uuid]) -> usize {
    drive_folder_shares::Entity::find()
        .filter(drive_folder_shares::Column::FolderId.is_in(folders.to_vec()))
        .all(&app.state.db)
        .await
        .expect("load shares")
        .len()
}

struct SharedFolderSetup {
    tenant_id: Uuid,
    project_id: Uuid,
    root: Uuid,
    folder: Uuid,
    child: Uuid,
    file: Uuid,
    member: crate::common::TestUser,
    outsider: crate::common::TestUser,
    token: String,
}

/// プロジェクト P のメンバー Y と、入れない X。X が一般フォルダ F（と子）に、
/// 自分あての共有（F と子）と公開リンク（F）を作った状態。
async fn setup_shared_general_folder(app: &mut TestApp) -> SharedFolderSetup {
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(app, tp.tenant_id, tp.project_id, owner.id).await;
    let member = app.insert_user(false, false).await;
    add_member(app, tp.project_id, member.id).await;
    let outsider = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, outsider.id)
        .await;

    let folder = insert_plain_folder(app, tp.tenant_id, outsider.id).await;
    let child = insert_child_folder(app, tp.tenant_id, folder, outsider.id).await;
    let file = insert_file(app, tp.tenant_id, child, member.id).await;
    login_as(app, &outsider).await;
    for target in [folder, child] {
        create_share_via_api(
            app,
            tp.tenant_id,
            target,
            serde_json::json!({ "type": "user", "user_id": outsider.id, "permission": "viewer" }),
        )
        .await;
    }
    let link = create_share_via_api(
        app,
        tp.tenant_id,
        folder,
        serde_json::json!({ "type": "public_link", "permission": "viewer" }),
    )
    .await;
    let token = link["share_token"].as_str().expect("token").to_string();
    SharedFolderSetup {
        tenant_id: tp.tenant_id,
        project_id: tp.project_id,
        root,
        folder,
        child,
        file,
        member,
        outsider,
        token,
    }
}

/// 共有のあるフォルダを、プロジェクトが変わる形で移す要求は、既定で 409 で断る。
/// 本文に何がいくつあるかを載せ、フォルダも共有も動かさない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_a_shared_folder_into_another_project_is_refused_by_default() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_folder(&mut app).await;

    login_as(&mut app, &s.member).await;
    for body in [
        serde_json::json!({ "parent_id": s.root }),
        serde_json::json!({ "parent_id": s.root, "revoke_shares": false }),
    ] {
        let response = move_with_body(&app, s.tenant_id, s.folder, body.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT, "{body}");
        let json: serde_json::Value = response.json().await.expect("conflict json");
        assert_eq!(json["message"], "folder-has-shares");
        assert_eq!(json["kind"], "source_shares");
        assert!(json.get("destination_shares").is_none(), "{json}");
        assert_eq!(json["source_shares"]["user_count"], 2);
        assert_eq!(json["source_shares"]["public_link_count"], 1);
        let mut listed: Vec<(String, u64, u64)> = json["source_shares"]["folders"]
            .as_array()
            .expect("folders")
            .iter()
            .map(|f| {
                (
                    f["id"].as_str().expect("id").to_string(),
                    f["user_count"].as_u64().expect("user_count"),
                    f["public_link_count"].as_u64().expect("public_link_count"),
                )
            })
            .collect();
        listed.sort();
        let mut expected = vec![(s.folder.to_string(), 1, 1), (s.child.to_string(), 1, 0)];
        expected.sort();
        assert_eq!(listed, expected);
        assert!(
            !json.to_string().contains(&s.token),
            "リンクのトークンは本文に載せない"
        );
    }
    assert_eq!(
        folder_project_id(&app, s.folder).await,
        None,
        "動いていない"
    );
    assert_eq!(share_rows_under(&app, &[s.folder, s.child]).await, 3);
}

/// 同意の旗（`revoke_shares: true`）があれば、同じトランザクションで共有を消して移す。
/// 移した後は、前もって共有を作った人は読めない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_a_shared_folder_with_consent_removes_its_shares_and_moves_it() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_folder(&mut app).await;

    login_as(&mut app, &s.member).await;
    let response = move_with_body(
        &app,
        s.tenant_id,
        s.folder,
        serde_json::json!({ "parent_id": s.root, "revoke_shares": true }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(folder_project_id(&app, s.folder).await, Some(s.project_id));
    assert_eq!(folder_project_id(&app, s.child).await, Some(s.project_id));
    assert_eq!(file_project_id(&app, s.file).await, Some(s.project_id));
    assert_eq!(
        share_rows_under(&app, &[s.folder, s.child]).await,
        0,
        "フォルダと配下の共有が消える"
    );

    login_as(&mut app, &s.outsider).await;
    let statuses = share_read_statuses(&app, s.tenant_id, s.child, s.file, &s.token).await;
    assert_all_denied(&statuses, "共有は消えている");
}

/// 旗があっても、移す権限の無い人は断られ、共有は消えない（共有の有無も見せない）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn the_consent_flag_does_not_bypass_the_move_permission() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_folder(&mut app).await;

    // X は P に入れないので、P の下へは移せない（旗があっても 403。409 の本文で共有を覗かせない）
    login_as(&mut app, &s.outsider).await;
    let response = move_with_body(
        &app,
        s.tenant_id,
        s.folder,
        serde_json::json!({ "parent_id": s.root, "revoke_shares": true }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(folder_project_id(&app, s.folder).await, None);
    assert_eq!(share_rows_under(&app, &[s.folder, s.child]).await, 3);
    let response = move_with_body(
        &app,
        s.tenant_id,
        s.folder,
        serde_json::json!({ "parent_id": s.root }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN, "旗が無くても同じ");
}

/// 共有の無い移動、期限切れの共有だけの移動、プロジェクトが変わらない移動は、今までどおり通る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moves_without_live_shares_or_without_a_project_change_still_work() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(&app, tp.tenant_id, tp.project_id, owner.id).await;
    let member = app.insert_user(false, false).await;
    add_member(&app, tp.project_id, member.id).await;

    // 共有の無い一般フォルダ
    let plain = insert_plain_folder(&app, tp.tenant_id, member.id).await;
    // 期限切れの共有だけが付いた一般フォルダ
    let stale = insert_plain_folder(&app, tp.tenant_id, member.id).await;
    drive_folder_shares::ActiveModel {
        id: Set(Uuid::new_v4()),
        folder_id: Set(stale),
        shared_with_user_id: Set(None),
        share_token: Set(Some("expired-link-for-move".into())),
        permission: Set(drive_folder_shares::SharePermission::Viewer),
        created_by: Set(member.id),
        expires_at: Set(Some(
            (chrono::Utc::now() - chrono::Duration::hours(1)).into(),
        )),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(&app.state.db)
    .await
    .expect("insert expired share");

    login_as(&mut app, &member).await;
    for folder in [plain, stale] {
        let response = move_with_body(
            &app,
            tp.tenant_id,
            folder,
            serde_json::json!({ "parent_id": root }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{folder}");
        assert_eq!(folder_project_id(&app, folder).await, Some(tp.project_id));
    }

    // 同じプロジェクトの中での移動は、共有があっても断らず、共有も消さない
    let inside = create_child_folder(&app, tp.tenant_id, root, "inside").await;
    let target = create_child_folder(&app, tp.tenant_id, root, "target").await;
    create_share_via_api(
        &app,
        tp.tenant_id,
        inside,
        serde_json::json!({ "type": "public_link", "permission": "viewer" }),
    )
    .await;
    let response = move_with_body(
        &app,
        tp.tenant_id,
        inside,
        serde_json::json!({ "parent_id": target }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(share_rows_under(&app, &[inside]).await, 1);

    // 名前の変更だけの更新も、共有に触れない
    let response = move_with_body(
        &app,
        tp.tenant_id,
        inside,
        serde_json::json!({ "name": "renamed" }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(share_rows_under(&app, &[inside]).await, 1);
}

// --- 逆向き: 共有の付いた一般フォルダの下にプロジェクトの物が置かれる（TASK-867） ---

/// プロジェクトに入れない X が、一般フォルダ G に自分あての共有と公開リンクを作った状態。
struct SharedGeneralFolder {
    tenant_id: Uuid,
    project_id: Uuid,
    root: Uuid,
    general: Uuid,
    member: crate::common::TestUser,
    outsider: crate::common::TestUser,
    token: String,
}

async fn setup_shared_general_target(app: &mut TestApp) -> SharedGeneralFolder {
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let root = insert_project_root_folder(app, tp.tenant_id, tp.project_id, owner.id).await;
    let member = app.insert_user(false, false).await;
    add_member(app, tp.project_id, member.id).await;
    let outsider = app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(&app.state.db, tp.project_id, outsider.id)
        .await;
    let general = insert_plain_folder(app, tp.tenant_id, outsider.id).await;
    login_as(app, &outsider).await;
    create_share_via_api(
        app,
        tp.tenant_id,
        general,
        serde_json::json!({ "type": "user", "user_id": outsider.id, "permission": "viewer" }),
    )
    .await;
    let link = create_share_via_api(
        app,
        tp.tenant_id,
        general,
        serde_json::json!({ "type": "public_link", "permission": "viewer" }),
    )
    .await;
    let token = link["share_token"].as_str().expect("token").to_string();
    SharedGeneralFolder {
        tenant_id: tp.tenant_id,
        project_id: tp.project_id,
        root,
        general,
        member,
        outsider,
        token,
    }
}

/// 祖先に共有の付いた一般フォルダがあっても、`project_id` を持つ物（プロジェクトのフォルダと
/// ファイル）は、共有の作成者がそのプロジェクトに入れなければ読めない。守りの軸は共有の付いた
/// フォルダでなく、読まれる物の今の `project_id` である（向きが逆でも塞がる）。
/// 一般フォルダの中身を一般フォルダの共有で読むのは、これまでどおり。
#[tokio::test]
#[serial_test::serial(drive)]
async fn a_share_on_a_general_folder_does_not_reach_project_items_beneath_it() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_target(&mut app).await;

    // 一般フォルダ G の下に、project_id を持つフォルダ H とファイルがある不規則な行
    // （今の移動 API は配下の project_id を同期するので、直にこの形を作る）
    let nested =
        insert_project_child_folder(&app, s.tenant_id, s.general, s.project_id, s.member.id).await;
    let project_file = insert_file(&app, s.tenant_id, nested, s.member.id).await;
    assert_eq!(
        file_project_id(&app, project_file).await,
        Some(s.project_id)
    );
    // 対照: G 直下の一般ファイルは、G の共有で読める
    let general_file = insert_file(&app, s.tenant_id, s.general, s.outsider.id).await;
    assert_eq!(file_project_id(&app, general_file).await, None);

    login_as(&mut app, &s.outsider).await;
    let statuses = share_read_statuses(&app, s.tenant_id, nested, project_file, &s.token).await;
    for (label, status) in &statuses {
        if label.starts_with("公開リンク") {
            // 公開リンクのフォルダと一覧は、共有の付いた一般フォルダ G 自身を引く
            assert_eq!(*status, StatusCode::OK, "{label}");
        } else {
            assert!(
                *status == StatusCode::FORBIDDEN || *status == StatusCode::NOT_FOUND,
                "{label}: プロジェクトの物が一般フォルダの共有で読めてはならない（{status}）"
            );
        }
    }
    let general_read =
        share_read_statuses(&app, s.tenant_id, s.general, general_file, &s.token).await;
    for (label, status) in &general_read {
        if *label == "本体" || *label == "トークンの本体" {
            // 実体を置かぬ試験なので、認可を通った先の保存の欠け（500）で返る
            assert!(
                *status != StatusCode::FORBIDDEN && *status != StatusCode::NOT_FOUND,
                "{label}: 一般フォルダの共有は一般の物にこれまでどおり効く（{status}）"
            );
        } else {
            assert_eq!(*status, StatusCode::OK, "{label}");
        }
    }
}

/// プロジェクトのフォルダを、共有の付いた一般フォルダの下へ移すと、配下の `project_id` は
/// すべて NULL になる（移動先が一般フォルダなら `sync_subtree_project_id` が NULL に揃える）。
/// 移した物は一般の物になり、一般フォルダの共有がこれまでどおり効く。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_a_project_folder_under_a_shared_general_folder_makes_everything_general() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_target(&mut app).await;

    login_as(&mut app, &s.member).await;
    let folder = create_child_folder(&app, s.tenant_id, s.root, "moving-out").await;
    let child = create_child_folder(&app, s.tenant_id, folder, "inner").await;
    let file = insert_file(&app, s.tenant_id, child, s.member.id).await;
    assert_eq!(file_project_id(&app, file).await, Some(s.project_id));

    let response = move_with_body(
        &app,
        s.tenant_id,
        folder,
        serde_json::json!({ "parent_id": s.general, "accept_destination_shares": true }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(folder_project_id(&app, folder).await, None);
    assert_eq!(folder_project_id(&app, child).await, None);
    assert_eq!(file_project_id(&app, file).await, None);
}

// --- 逆向きの移動: 移し先の祖先に共有がある（TASK-867） ---

/// P のメンバー Y が作った、子とファイルのあるプロジェクトのフォルダ。
async fn project_folder_with_content(app: &TestApp, s: &SharedGeneralFolder) -> (Uuid, Uuid, Uuid) {
    let folder = create_child_folder(app, s.tenant_id, s.root, "moving-out").await;
    let child = create_child_folder(app, s.tenant_id, folder, "inner").await;
    let file = insert_file(app, s.tenant_id, child, s.member.id).await;
    (folder, child, file)
}

/// 移し先（共有の付いた一般フォルダ）の祖先の共有のために、既定で 409 で断る。
/// 本文は種別 `destination_shares` で、共有の数と置き場の id・名前だけを載せる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_into_a_folder_with_shares_is_refused_by_default() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_target(&mut app).await;
    login_as(&mut app, &s.member).await;
    let (folder, child, file) = project_folder_with_content(&app, &s).await;

    for body in [
        serde_json::json!({ "parent_id": s.general }),
        // 動かす側の旗は、移し先の共有への同意にならない
        serde_json::json!({ "parent_id": s.general, "revoke_shares": true }),
        serde_json::json!({ "parent_id": s.general, "accept_destination_shares": false }),
    ] {
        let response = move_with_body(&app, s.tenant_id, folder, body.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT, "{body}");
        let json: serde_json::Value = response.json().await.expect("conflict json");
        assert_eq!(json["message"], "folder-has-shares");
        assert_eq!(json["kind"], "destination_shares");
        assert!(json.get("source_shares").is_none(), "{json}");
        assert_eq!(json["destination_shares"]["user_count"], 1);
        assert_eq!(json["destination_shares"]["public_link_count"], 1);
        let folders = json["destination_shares"]["folders"]
            .as_array()
            .expect("folders");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0]["id"], s.general.to_string());
        assert!(
            !json.to_string().contains(&s.token) && !json.to_string().contains(&s.outsider.email),
            "リンクのトークンも宛先も本文に載せない"
        );
    }
    assert_eq!(folder_project_id(&app, folder).await, Some(s.project_id));
    assert_eq!(file_project_id(&app, file).await, Some(s.project_id));
    let _ = child;
}

/// 同意の旗（`accept_destination_shares: true`）があれば、共有は消さずに移す。
/// 移した物は一般の物になり、移し先の共有から見える（その同意を取っている）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_into_a_folder_with_shares_with_consent_keeps_the_shares() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_target(&mut app).await;
    login_as(&mut app, &s.member).await;
    let (folder, child, file) = project_folder_with_content(&app, &s).await;

    let response = move_with_body(
        &app,
        s.tenant_id,
        folder,
        serde_json::json!({ "parent_id": s.general, "accept_destination_shares": true }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(folder_project_id(&app, folder).await, None);
    assert_eq!(folder_project_id(&app, child).await, None);
    assert_eq!(file_project_id(&app, file).await, None);
    assert_eq!(
        share_rows_under(&app, &[s.general]).await,
        2,
        "移し先の共有は消えない"
    );
}

/// 旗があっても、移す権限の無い人は断られる（共有の有無も見せない）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn the_destination_consent_flag_does_not_bypass_the_move_permission() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_target(&mut app).await;
    login_as(&mut app, &s.member).await;
    let (folder, _, _) = project_folder_with_content(&app, &s).await;

    // X は P に入れないので、P のフォルダを動かせない
    login_as(&mut app, &s.outsider).await;
    for body in [
        serde_json::json!({ "parent_id": s.general, "accept_destination_shares": true }),
        serde_json::json!({ "parent_id": s.general }),
    ] {
        let response = move_with_body(&app, s.tenant_id, folder, body.clone()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{body}");
    }
    assert_eq!(folder_project_id(&app, folder).await, Some(s.project_id));
}

/// 移し先に共有が無ければ、これまでどおり旗なしで通る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn moving_out_to_a_folder_without_shares_still_works() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_target(&mut app).await;
    login_as(&mut app, &s.member).await;
    let (folder, _, file) = project_folder_with_content(&app, &s).await;
    let plain = insert_plain_folder(&app, s.tenant_id, s.member.id).await;

    let response = move_with_body(
        &app,
        s.tenant_id,
        folder,
        serde_json::json!({ "parent_id": plain }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(file_project_id(&app, file).await, None);
}

/// 動かす側と移し先の両方に共有があるときは、両方の旗が要る。片方だけでは、残る側の
/// 種別で 409 になる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn both_directions_need_both_flags() {
    let mut app = TestApp::new().await;
    let s = setup_shared_general_target(&mut app).await;
    login_as(&mut app, &s.member).await;
    let (folder, _, _) = project_folder_with_content(&app, &s).await;
    // 動かす側にも、メンバー Y が共有（公開リンク）を作っておく
    create_share_via_api(
        &app,
        s.tenant_id,
        folder,
        serde_json::json!({ "type": "public_link", "permission": "viewer" }),
    )
    .await;

    let cases = [
        (serde_json::json!({ "parent_id": s.general }), "both"),
        (
            serde_json::json!({ "parent_id": s.general, "revoke_shares": true }),
            "destination_shares",
        ),
        (
            serde_json::json!({ "parent_id": s.general, "accept_destination_shares": true }),
            "source_shares",
        ),
    ];
    for (body, kind) in cases {
        let response = move_with_body(&app, s.tenant_id, folder, body.clone()).await;
        assert_eq!(response.status(), StatusCode::CONFLICT, "{body}");
        let json: serde_json::Value = response.json().await.expect("conflict json");
        assert_eq!(json["kind"], kind, "{body}");
        assert_eq!(
            json.get("source_shares").is_some(),
            kind != "destination_shares"
        );
        assert_eq!(
            json.get("destination_shares").is_some(),
            kind != "source_shares"
        );
        assert_eq!(
            share_rows_under(&app, &[folder]).await,
            1,
            "何も消えていない"
        );
    }
    assert_eq!(folder_project_id(&app, folder).await, Some(s.project_id));

    let response = move_with_body(
        &app,
        s.tenant_id,
        folder,
        serde_json::json!({
            "parent_id": s.general,
            "revoke_shares": true,
            "accept_destination_shares": true
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(folder_project_id(&app, folder).await, None);
    assert_eq!(
        share_rows_under(&app, &[folder]).await,
        0,
        "動かす側の共有は消える"
    );
    assert_eq!(
        share_rows_under(&app, &[s.general]).await,
        2,
        "移し先の共有は残る"
    );
}
