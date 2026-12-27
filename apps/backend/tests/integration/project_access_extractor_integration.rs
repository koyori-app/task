//! `ProjectAccess` の extractor（TASK-694）。プロジェクト配下の口は、認証 → パス →
//! PAT の束縛 → 所属と 2FA の順に通し、本文の解釈と scope の検査はその後になる。
//! 拒否の応答は `AuthUser::ensure_tenant_access` と同じ。

use crate::common::{
    TestApp, ensure_tenant_member_for_project, insert_extra_project, stop_inheriting,
};
use axum::http::StatusCode;
use entity::{project_members, scopes::Scope, tenants};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
use serde_json::{Value, json};
use uuid::Uuid;

fn labels_path(tenant_id: Uuid, project_id: Uuid) -> String {
    format!("/v1/tenants/{tenant_id}/projects/{project_id}/labels")
}

async fn message_of(res: reqwest::Response) -> String {
    let body: Value = res.json().await.expect("error json");
    body["message"].as_str().expect("message").to_string()
}

fn rw() -> Vec<Scope> {
    vec![Scope::ReadTask, Scope::WriteTask]
}

/// 入れない人には、本文の検査結果ではなく認可の応答を返す（修正前は本文の検査が先で 400 / 422）。
#[tokio::test]
async fn outsider_gets_the_authorization_answer_before_body_validation() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let stranger = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let path = labels_path(tp.tenant_id, tp.project_id);

    let stranger_pat = app.insert_pat(stranger.id, tp.tenant_id, rw(), None).await;
    let res = app
        .post_json_with_bearer(&path, json!({}), &stranger_pat)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(message_of(res).await, "tenant-membership-missing");

    // 対照: 入れる人への応答は変わらない（壊れた本文は従来どおり本文の検査で落ち、正しい本文は通る）
    let owner_pat = app.insert_pat(owner.id, tp.tenant_id, rw(), None).await;
    let broken = app
        .post_json_with_bearer(&path, json!({}), &owner_pat)
        .await;
    assert_eq!(
        broken.status(),
        StatusCode::BAD_REQUEST,
        "入れる人の壊れた本文は本文の検査で落ちる"
    );
    let created = app
        .post_json_with_bearer(
            &path,
            json!({ "name": "bug", "color": "#e11d48" }),
            &owner_pat,
        )
        .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let label: Value = created.json().await.expect("label json");
    assert_eq!(
        app.get_with_bearer(&path, &owner_pat).await.status(),
        StatusCode::OK
    );

    // パスに 3 つ目がある口でも、構造体の `Path` は余りのパラメーターを読み飛ばして通る
    let id = label["id"].as_str().expect("label id");
    let updated = app
        .put_json_with_bearer(
            &format!("{path}/{id}"),
            json!({ "name": "defect" }),
            &owner_pat,
        )
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated: Value = updated.json().await.expect("label json");
    assert_eq!(updated["name"], "defect");

    // scope の検査は認可の後に残る
    let read_only = app
        .insert_pat(owner.id, tp.tenant_id, vec![Scope::ReadTask], None)
        .await;
    let res = app
        .post_json_with_bearer(
            &path,
            json!({ "name": "x", "color": "#000000" }),
            &read_only,
        )
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

/// 所属とプロジェクトの拒否は `ensure_tenant_access` のときと同じ。
#[tokio::test]
async fn membership_and_project_rejections_are_unchanged() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let member = app.insert_user(false, false).await;
    let guest = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let closed_project = insert_extra_project(&app, tp.tenant_id).await;
    let db = &app.state.db;
    ensure_tenant_member_for_project(db, tp.project_id, member.id).await;
    stop_inheriting(db, closed_project).await;
    // 客分: テナントに行が無く、共有プロジェクトの明示のメンバーだけ
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(closed_project),
        user_id: Set(guest.id),
        role: Set(project_members::ProjectRole::Member),
    }
    .insert(db)
    .await
    .expect("insert project member");

    let other_owner = app.insert_user(false, false).await;
    let other = app.insert_tenant_project(other_owner.id).await;

    let owner_pat = app
        .insert_pat_in_tenants(owner.id, &[tp.tenant_id, other.tenant_id], rw(), None)
        .await;
    // 別テナントのプロジェクト ID は 404
    assert_eq!(
        app.get_with_bearer(&labels_path(tp.tenant_id, other.project_id), &owner_pat)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    // 束縛にあっても所属の無いテナントは 403（名指しの理由つき）
    let res = app
        .get_with_bearer(&labels_path(other.tenant_id, other.project_id), &owner_pat)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(message_of(res).await, "tenant-membership-missing");

    // 継承なしのプロジェクトに載っていないメンバーは素の 403、継承ありは 200
    let member_pat = app.insert_pat(member.id, tp.tenant_id, rw(), None).await;
    let res = app
        .get_with_bearer(&labels_path(tp.tenant_id, closed_project), &member_pat)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(message_of(res).await, "forbidden");
    assert_eq!(
        app.get_with_bearer(&labels_path(tp.tenant_id, tp.project_id), &member_pat)
            .await
            .status(),
        StatusCode::OK
    );

    // 客分は名指しされたプロジェクトの中だけ通る
    let guest_pat = app.insert_pat(guest.id, tp.tenant_id, rw(), None).await;
    assert_eq!(
        app.get_with_bearer(&labels_path(tp.tenant_id, closed_project), &guest_pat)
            .await
            .status(),
        StatusCode::OK
    );
    let res = app
        .get_with_bearer(&labels_path(tp.tenant_id, tp.project_id), &guest_pat)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(message_of(res).await, "tenant-membership-missing");
}

/// PAT の束縛の外は、所属があっても 403。
#[tokio::test]
async fn token_binding_is_checked_before_membership() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let second = app.insert_tenant_project(owner.id).await;
    let extra_project = insert_extra_project(&app, tp.tenant_id).await;

    // 束縛の外のテナント（本人はそこのオーナー）
    let bound_to_first = app.insert_pat(owner.id, tp.tenant_id, rw(), None).await;
    let res = app
        .get_with_bearer(
            &labels_path(second.tenant_id, second.project_id),
            &bound_to_first,
        )
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(message_of(res).await, "forbidden");

    // プロジェクトを絞った PAT: 絞りの中は 200、外は 403
    let narrowed = app
        .insert_pat(owner.id, tp.tenant_id, rw(), Some(vec![tp.project_id]))
        .await;
    assert_eq!(
        app.get_with_bearer(&labels_path(tp.tenant_id, tp.project_id), &narrowed)
            .await
            .status(),
        StatusCode::OK
    );
    let res = app
        .get_with_bearer(&labels_path(tp.tenant_id, extra_project), &narrowed)
        .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(message_of(res).await, "forbidden");
}

/// 2FA を強制したテナントでは、2FA の無い利用者を所属があっても止める。
#[tokio::test]
async fn tenant_2fa_requirement_is_enforced() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let path = labels_path(tp.tenant_id, tp.project_id);
    let pat = app.insert_pat(owner.id, tp.tenant_id, rw(), None).await;
    assert_eq!(
        app.get_with_bearer(&path, &pat).await.status(),
        StatusCode::OK
    );

    let tenant = tenants::Entity::find_by_id(tp.tenant_id)
        .one(&app.state.db)
        .await
        .expect("tenant query")
        .expect("tenant");
    let mut active: tenants::ActiveModel = tenant.into();
    active.require_2fa = Set(true);
    active
        .update(&app.state.db)
        .await
        .expect("enable require_2fa");

    let res = app.get_with_bearer(&path, &pat).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(message_of(res).await, "2fa-setup-required");
}

/// 認証の失敗とパスの失敗は、認可より先にそれぞれの応答で返る。
#[tokio::test]
async fn authentication_and_path_failures_keep_their_responses() {
    let app = TestApp::new().await;
    let owner = app.insert_user(false, false).await;
    let tp = app.insert_tenant_project(owner.id).await;
    let pat = app.insert_pat(owner.id, tp.tenant_id, rw(), None).await;

    // 未認証は、パスが壊れていても 401（ProjectAccess を使う export で確認する。
    // ラベル一覧は公開読み取りの ReadCredentials に移り、匿名はパス検査より前の抽出で匿名になる）
    let export_path = format!(
        "/v1/tenants/{}/projects/{}/labels/export",
        tp.tenant_id, tp.project_id
    );
    let bad_path = format!(
        "/v1/tenants/{}/projects/not-a-uuid/labels/export",
        tp.tenant_id
    );
    assert_eq!(
        app.get(&labels_path(tp.tenant_id, tp.project_id))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        app.get(&export_path).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(app.get(&bad_path).await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        app.get_with_bearer(&bad_path, &pat).await.status(),
        StatusCode::BAD_REQUEST
    );
}
