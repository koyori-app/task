// ドキュメントの変更履歴（`/drive/files/{id}/revisions…`）の統合テスト。
// 規則は docs/dev/design/document-collab.md の「版」。

use std::time::Duration;

use axum::http::StatusCode;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::Value;

use crate::common::TestApp;
use crate::drive_collab_integration::{Fixture, RW, base_doc, full_state, paragraph_update};
use entity::{drive_file_revisions, drive_files, scopes::Scope};

fn editor_ids(revision: &Value) -> Vec<String> {
    let mut ids: Vec<String> = revision["editors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|user| user["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

async fn revision_body(client: &crate::drive_collab_integration::Client, id: &Value) -> String {
    let res = client
        .get(&format!("/revisions/{}", id.as_str().unwrap()))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    res.json::<Value>().await.unwrap()["body"]
        .as_str()
        .unwrap()
        .to_string()
}

/// 版の無いファイルへ flush すると、書く前の本文と書いた本文の 2 版になる。
/// 書く前の版の日時はファイルの元の `updated_at`。
#[tokio::test]
#[serial_test::serial(drive)]
async fn first_flush_keeps_the_previous_body() {
    let fx = Fixture::new("before\n").await;
    let a = fx.owner().await;
    let original = a.collab().await["file"]["updated_at"].clone();
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let seq = a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    a.flush_ok(&epoch, seq, "after\n").await;

    let revisions = a.revisions().await;
    assert_eq!(revisions.len(), 2);
    // 新しい順
    assert_eq!(revision_body(&a, &revisions[0]["id"]).await, "after\n");
    assert_eq!(revision_body(&a, &revisions[1]["id"]).await, "before\n");
    let created: chrono::DateTime<chrono::Utc> = revisions[1]["created_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let original: chrono::DateTime<chrono::Utc> = original.as_str().unwrap().parse().unwrap();
    assert_eq!(created, original);
    assert_eq!(revisions[1]["size"], 7);

    fx.cleanup(&[]).await;
}

/// 窓の中の 2 回目の flush は同じ版を上書きし、窓を過ぎた flush は新しい版になる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn flushes_roll_into_one_revision_within_the_window() {
    let app = TestApp::new_with_drive_config(|config| {
        config.revision_roll_window = Duration::from_secs(2);
    })
    .await;
    let fx = Fixture::with_app(app, "before\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let s1 = a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    a.flush_ok(&epoch, s1, "one\n").await;
    let first = a.revisions().await;
    assert_eq!(first.len(), 2);

    let s2 = a.update_ok(&epoch, &paragraph_update(&base, 3, "B")).await;
    a.flush_ok(&epoch, s2, "two\n").await;
    let second = a.revisions().await;
    assert_eq!(second.len(), 2, "窓の中では件数が増えない");
    assert_eq!(second[0]["id"], first[0]["id"]);
    assert_ne!(second[0]["updated_at"], first[0]["updated_at"]);
    assert_eq!(revision_body(&a, &second[0]["id"]).await, "two\n");

    tokio::time::sleep(Duration::from_millis(2500)).await;
    let s3 = a.update_ok(&epoch, &paragraph_update(&base, 4, "C")).await;
    a.flush_ok(&epoch, s3, "three\n").await;
    let third = a.revisions().await;
    assert_eq!(third.len(), 3);
    assert_eq!(revision_body(&a, &third[0]["id"]).await, "three\n");

    fx.cleanup(&[]).await;
}

/// 版の編集者は、その間に更新を送った人。flush した人だけではない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn revision_editors_are_the_senders_of_updates() {
    let app = TestApp::new_with_drive_config(|config| {
        config.revision_roll_window = Duration::ZERO;
    })
    .await;
    let fx = Fixture::with_app(app, "before\n").await;
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    let seq = b.update_ok(&epoch, &paragraph_update(&base, 3, "B")).await;
    b.flush_ok(&epoch, seq, "a and b\n").await;
    let mut both = vec![fx.owner.id.to_string(), user_b.id.to_string()];
    both.sort();
    assert_eq!(editor_ids(&a.revisions().await[0]), both);

    let seq = a.update_ok(&epoch, &paragraph_update(&base, 4, "C")).await;
    b.flush_ok(&epoch, seq, "a again\n").await;
    let revisions = a.revisions().await;
    assert_eq!(revisions.len(), 3);
    assert_eq!(editor_ids(&revisions[0]), vec![fx.owner.id.to_string()]);

    fx.cleanup(&[&user_b]).await;
}

/// 受理済みの最新より古い seq を flush しても、その seq より先の更新を送った人は版に載らない。
/// 先の人は、その更新を含む次の flush の版に載る（上書きの窓をまたいでも）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn revision_editors_stop_at_the_flushed_seq() {
    let app = TestApp::new_with_drive_config(|config| {
        config.revision_roll_window = Duration::from_secs(2);
    })
    .await;
    let fx = Fixture::with_app(app, "before\n").await;
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let s10 = a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    a.flush_ok(&epoch, s10, "ten\n").await;
    let first = a.revisions().await;

    let s11 = a.update_ok(&epoch, &paragraph_update(&base, 3, "A")).await;
    let s12 = b.update_ok(&epoch, &paragraph_update(&base, 4, "B")).await;
    a.flush_ok(&epoch, s11, "eleven\n").await;
    let second = a.revisions().await;
    assert_eq!(second[0]["id"], first[0]["id"], "窓の中なので同じ版");
    assert_eq!(revision_body(&a, &second[0]["id"]).await, "eleven\n");
    assert_eq!(
        editor_ids(&second[0]),
        vec![fx.owner.id.to_string()],
        "seq=12 を送った B は、seq=11 の本文の版に載らない"
    );

    tokio::time::sleep(Duration::from_millis(2500)).await;
    a.flush_ok(&epoch, s12, "twelve\n").await;
    let third = a.revisions().await;
    assert_eq!(third.len(), second.len() + 1);
    assert_eq!(revision_body(&a, &third[0]["id"]).await, "twelve\n");
    assert_eq!(
        editor_ids(&third[0]),
        vec![user_b.id.to_string()],
        "seq=12 の本文の版は、flush した A ではなく B のもの"
    );
    assert_eq!(editor_ids(&third[1]), vec![fx.owner.id.to_string()]);

    fx.cleanup(&[&user_b]).await;
}

/// 途中の seq の flush の前後の両方に更新を持つ人は、両方の版に載る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn editor_on_both_sides_of_a_partial_flush_is_in_both_revisions() {
    let app = TestApp::new_with_drive_config(|config| {
        config.revision_roll_window = Duration::ZERO;
    })
    .await;
    let fx = Fixture::with_app(app, "before\n").await;
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    let s2 = b.update_ok(&epoch, &paragraph_update(&base, 3, "B")).await;
    let s3 = b.update_ok(&epoch, &paragraph_update(&base, 4, "B")).await;
    a.flush_ok(&epoch, s2, "two\n").await;
    let mut both = vec![fx.owner.id.to_string(), user_b.id.to_string()];
    both.sort();
    assert_eq!(editor_ids(&a.revisions().await[0]), both);

    a.flush_ok(&epoch, s3, "three\n").await;
    let revisions = a.revisions().await;
    assert_eq!(revision_body(&a, &revisions[0]["id"]).await, "three\n");
    assert_eq!(editor_ids(&revisions[0]), vec![user_b.id.to_string()]);
    assert_eq!(editor_ids(&revisions[1]), both);

    fx.cleanup(&[&user_b]).await;
}

/// 本文が変わらず版を作らない flush は、編集者を次の版へ残す。
#[tokio::test]
#[serial_test::serial(drive)]
async fn unchanged_flush_keeps_editors_for_the_next_revision() {
    let app = TestApp::new_with_drive_config(|config| {
        config.revision_roll_window = Duration::ZERO;
    })
    .await;
    let fx = Fixture::with_app(app, "same\n").await;
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let seq = b.update_ok(&epoch, &paragraph_update(&base, 2, "B")).await;
    b.flush_ok(&epoch, seq, "same\n").await;
    assert!(a.revisions().await.is_empty());

    let seq = a.update_ok(&epoch, &paragraph_update(&base, 3, "A")).await;
    a.flush_ok(&epoch, seq, "changed\n").await;
    let mut both = vec![fx.owner.id.to_string(), user_b.id.to_string()];
    both.sort();
    assert_eq!(editor_ids(&a.revisions().await[0]), both);

    fx.cleanup(&[&user_b]).await;
}

/// 外部の `PUT /content` は毎回新しい版を作り、その後の flush は別の版になる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn external_updates_always_create_revisions() {
    let fx = Fixture::new("before\n").await;
    let a = fx.owner().await;
    assert_eq!(a.put_content("p1\n").await.status(), StatusCode::OK);
    assert_eq!(a.revisions().await.len(), 2);
    assert_eq!(a.put_content("p2\n").await.status(), StatusCode::OK);
    let after_puts = a.revisions().await;
    assert_eq!(after_puts.len(), 3);
    assert_eq!(editor_ids(&after_puts[0]), vec![fx.owner.id.to_string()]);

    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let seq = a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    a.flush_ok(&epoch, seq, "flushed\n").await;
    let revisions = a.revisions().await;
    assert_eq!(revisions.len(), 4);
    assert_ne!(revisions[0]["id"], after_puts[0]["id"]);

    fx.cleanup(&[]).await;
}

/// 同じ Markdown の flush と、失敗した flush（409・413）は版を増やさない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn unchanged_or_failed_flushes_add_no_revisions() {
    let fx = Fixture::new("same\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let seq = a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    a.flush_ok(&epoch, seq, "same\n").await;
    assert!(a.revisions().await.is_empty());

    let res = a.flush(&epoch, 1, seq, &"a".repeat((1 << 20) + 1)).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let seq = a.update_ok(&epoch, &paragraph_update(&base, 3, "B")).await;
    let res = a
        .flush(&uuid::Uuid::new_v4().to_string(), 1, seq, "other\n")
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(a.revisions().await.is_empty());

    fx.cleanup(&[]).await;
}

/// 100 版を超えると古い順に消える。
#[tokio::test]
#[serial_test::serial(drive)]
async fn revisions_are_capped_at_one_hundred() {
    let fx = Fixture::new("v0\n").await;
    let a = fx.owner().await;
    for i in 1..=101 {
        assert_eq!(
            a.put_content(&format!("v{i}\n")).await.status(),
            StatusCode::OK
        );
    }
    let revisions = a.revisions().await;
    assert_eq!(revisions.len(), 100);
    let stored = drive_file_revisions::Entity::find()
        .filter(drive_file_revisions::Column::FileId.eq(fx.file_id))
        .count(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(stored, 100);
    assert_eq!(revision_body(&a, &revisions[0]["id"]).await, "v101\n");
    assert_eq!(revision_body(&a, &revisions[99]["id"]).await, "v2\n");

    fx.cleanup(&[]).await;
}

/// 1 MiB を超える本文は版にしない（共同編集できない大きさなので、書く前の本文も残さない）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn oversized_bodies_are_not_recorded() {
    let fx = Fixture::new("v0\n").await;
    let a = fx.owner().await;
    let big = "a".repeat((1 << 20) + 1);
    assert_eq!(a.put_content(&big).await.status(), StatusCode::OK);
    assert!(a.revisions().await.is_empty());
    // 対照: 収まる本文は版になる
    assert_eq!(a.put_content("v2\n").await.status(), StatusCode::OK);
    assert_eq!(a.revisions().await.len(), 1);

    fx.cleanup(&[]).await;
}

/// 読める人は一覧と 1 件が読める。非メンバー 403・他テナント 404・`read:drive` の無い PAT 403。
/// 別のファイルの版は 404。ファイルを消すと版も消える。
#[tokio::test]
#[serial_test::serial(drive)]
async fn revisions_follow_read_access() {
    let fx = Fixture::new("v0\n").await;
    let a = fx.owner().await;
    assert_eq!(a.put_content("v1\n").await.status(), StatusCode::OK);
    let revision = a.revisions().await[0]["id"].as_str().unwrap().to_string();
    let (member_user, member) = fx.member().await;
    assert_eq!(member.get("/revisions").await.status(), StatusCode::OK);
    assert_eq!(
        member.get(&format!("/revisions/{revision}")).await.status(),
        StatusCode::OK
    );

    // write:drive は read:drive を含むので、drive の scope を持たない PAT で試す
    let no_read = fx.pat(fx.owner.id, &[Scope::ReadTask]).await;
    assert_eq!(
        no_read.get("/revisions").await.status(),
        StatusCode::FORBIDDEN
    );

    let other = fx.app.insert_tenant_project(fx.owner.id).await;
    let token = fx
        .app
        .insert_pat_in_tenants(
            fx.owner.id,
            &[fx.tenant_id, other.tenant_id],
            RW.to_vec(),
            None,
        )
        .await;
    let cross = fx.client_for(Some(token), other.tenant_id, fx.file_id);
    assert_eq!(
        cross.get("/revisions").await.status(),
        StatusCode::NOT_FOUND
    );

    // 別のファイルの版
    let second = crate::common::file_id_of(
        &crate::common::upload_drive_file(
            &fx.app,
            fx.tenant_id,
            Some(fx.folder_id),
            "other.md",
            "text/markdown",
            b"other\n",
        )
        .await,
    );
    let token = fx
        .app
        .insert_pat(fx.owner.id, fx.tenant_id, RW.to_vec(), None)
        .await;
    let other_file = fx.client_for(Some(token), fx.tenant_id, second);
    assert_eq!(
        other_file
            .get(&format!("/revisions/{revision}"))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // 非メンバー: プロジェクトを閉じて、メンバーだけにする
    entity::project_members::ActiveModel {
        id: sea_orm::ActiveValue::Set(uuid::Uuid::new_v4()),
        project_id: sea_orm::ActiveValue::Set(fx.project_id),
        user_id: sea_orm::ActiveValue::Set(member_user.id),
        role: sea_orm::ActiveValue::Set(entity::project_members::ProjectRole::Member),
    }
    .insert(&fx.app.state.db)
    .await
    .expect("insert project member");
    crate::common::stop_inheriting(&fx.app.state.db, fx.project_id).await;
    let outsider_user = fx.app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(
        &fx.app.state.db,
        fx.project_id,
        outsider_user.id,
    )
    .await;
    let outsider = fx.pat(outsider_user.id, &RW).await;
    assert_eq!(
        outsider.get("/revisions").await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(member.get("/revisions").await.status(), StatusCode::OK);

    // ファイルを消すと版も消える
    drive_files::Entity::delete_by_id(fx.file_id)
        .exec(&fx.app.state.db)
        .await
        .unwrap();
    let stored = drive_file_revisions::Entity::find()
        .filter(drive_file_revisions::Column::FileId.eq(fx.file_id))
        .count(&fx.app.state.db)
        .await
        .unwrap();
    assert_eq!(stored, 0);

    fx.cleanup(&[&member_user, &outsider_user]).await;
}
