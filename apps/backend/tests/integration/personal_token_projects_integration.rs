//! PAT のプロジェクトの束縛を `personal_token_projects` に持つ（TASK-708）。
//!
//! 制限の有無は `personal_tokens.project_restricted` が決める。束縛先のプロジェクトを消すと
//! 行は消えるが制限は残り、届く範囲は広がらない。
use crate::common::{TestApp, TestUser, insert_extra_project, json_body};
use axum::http::StatusCode;
use chrono::{Duration, Utc};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};
use serde_json::{Value, json};
use uuid::Uuid;

struct Fixture {
    app: TestApp,
    owner: TestUser,
    tenant_id: Uuid,
    project_a: Uuid,
    project_b: Uuid,
}

async fn fixture() -> Fixture {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    let project_b = insert_extra_project(&app, tp.tenant_id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    Fixture {
        app,
        owner,
        tenant_id: tp.tenant_id,
        project_a: tp.project_id,
        project_b,
    }
}

impl Fixture {
    async fn create_token(&self, project_ids: Option<Value>) -> reqwest::Response {
        let mut body = json!({"name": "bound", "tenant_ids": [self.tenant_id], "scopes": ["api"]});
        if let Some(project_ids) = project_ids {
            body["project_ids"] = project_ids;
        }
        self.app
            .post_json_with_session("/v1/personal_tokens", body)
            .await
    }

    async fn issue(&self, project_ids: Option<Value>) -> Value {
        let res = self.create_token(project_ids).await;
        assert_eq!(res.status(), StatusCode::CREATED);
        json_body(res).await
    }

    async fn delete_project(&self, project_id: Uuid) {
        let res = self
            .app
            .delete_with_session(&format!(
                "/v1/tenants/{}/projects/{project_id}",
                self.tenant_id
            ))
            .await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
    }

    fn project_path(&self, project_id: Uuid) -> String {
        format!("/v1/tenants/{}/projects/{project_id}", self.tenant_id)
    }

    async fn status(&self, path: &str, token: &str) -> StatusCode {
        self.app.get_with_bearer(path, token).await.status()
    }

    async fn token_count(&self) -> u64 {
        entity::personal_tokens::Entity::find()
            .filter(entity::personal_tokens::Column::UserId.eq(self.owner.id))
            .count(&self.app.state.db)
            .await
            .expect("count tokens")
    }
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort_unstable();
    ids
}

/// 束縛先を全部消しても「行が 0 件 = 制限なし」にならない。
#[tokio::test]
async fn token_whose_bound_projects_are_all_deleted_cannot_read_other_projects() {
    let f = fixture().await;
    let bound = f.issue(Some(json!([f.project_a]))).await;
    let bound = bound["token"].as_str().unwrap();
    let open = f.issue(None).await;
    let open = open["token"].as_str().unwrap();

    f.delete_project(f.project_a).await;

    assert_eq!(
        f.status(&f.project_path(f.project_b), bound).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.status(&format!("/v1/tenants/{}/projects", f.tenant_id), bound)
            .await,
        StatusCode::FORBIDDEN
    );
    let me = f.app.get_with_bearer("/v1/personal_tokens/me", bound).await;
    assert_eq!(me.status(), StatusCode::OK);
    assert_eq!(json_body(me).await["allowed_project_ids"], json!([]));
    // 対照: 同じ利用者の制限なしの PAT は読める
    assert_eq!(
        f.status(&f.project_path(f.project_b), open).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn deleting_one_of_two_bound_projects_keeps_the_other() {
    let f = fixture().await;
    let created = f.issue(Some(json!([f.project_a, f.project_b]))).await;
    let token = created["token"].as_str().unwrap();
    let id = created["id"].as_str().unwrap();

    f.delete_project(f.project_a).await;

    assert_eq!(
        f.status(&f.project_path(f.project_b), token).await,
        StatusCode::OK
    );
    let got = f
        .app
        .get_with_session(&format!("/v1/personal_tokens/{id}"))
        .await;
    assert_eq!(got.status(), StatusCode::OK);
    assert_eq!(json_body(got).await["project_ids"], json!([f.project_b]));
    let list = json_body(f.app.get_with_session("/v1/personal_tokens").await).await;
    assert_eq!(list[0]["project_ids"], json!([f.project_b]));
}

#[tokio::test]
async fn issuing_dedups_sorts_and_rejects_without_leaving_rows() {
    let f = fixture().await;

    let created = f
        .issue(Some(json!([f.project_b, f.project_a, f.project_b])))
        .await;
    let expected = json!(sorted(vec![f.project_a, f.project_b]));
    assert_eq!(created["project_ids"], expected);
    let me = f
        .app
        .get_with_bearer("/v1/personal_tokens/me", created["token"].as_str().unwrap())
        .await;
    assert_eq!(json_body(me).await["allowed_project_ids"], expected);
    assert_eq!(f.token_count().await, 1);

    // 空と 101 件は 400、別テナントのプロジェクトは 403。どれもトークンは残らない
    let too_many: Vec<Uuid> = (0..101).map(|_| Uuid::new_v4()).collect();
    for project_ids in [json!([]), json!(too_many)] {
        let res = f.create_token(Some(project_ids)).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        // 送った ID を並べず、件数の上限を示す
        assert_eq!(
            json_body(res).await["message"],
            "project_ids: 1〜100 件で指定してください"
        );
    }
    let other = f.app.insert_tenant_project(f.owner.id).await;
    assert_eq!(
        f.create_token(Some(json!([f.project_a, other.project_id])))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(f.token_count().await, 1);

    // 対照: 上限ちょうどの 100 件は通る（件数は重複をまとめる前に数える）
    let created = f.issue(Some(json!(vec![f.project_a; 100]))).await;
    assert_eq!(created["project_ids"], json!([f.project_a]));
    assert_eq!(
        f.create_token(Some(json!(vec![f.project_a; 101])))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn bot_tokens_list_their_bound_projects() {
    let f = fixture().await;
    let res = f
        .app
        .post_json_with_session(
            &format!("/v1/tenants/{}/bots", f.tenant_id),
            json!({"username": "ptp-bot", "role": "Member"}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let bot = json_body(res).await["id"].as_str().unwrap().to_owned();
    let tokens_path = format!("/v1/tenants/{}/bots/{bot}/tokens", f.tenant_id);
    let res = f
        .app
        .post_json_with_session(
            &tokens_path,
            json!({"name": "pipeline", "scopes": ["api"],
                   "project_ids": [f.project_b, f.project_a, f.project_b],
                   "expires_at": Utc::now() + Duration::days(30)}),
        )
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let expected = json!(sorted(vec![f.project_a, f.project_b]));
    assert_eq!(json_body(res).await["project_ids"], expected);

    let list = json_body(f.app.get_with_session(&tokens_path).await).await;
    assert_eq!(list[0]["project_ids"], expected);

    f.delete_project(f.project_a).await;
    f.delete_project(f.project_b).await;
    let list = json_body(f.app.get_with_session(&tokens_path).await).await;
    assert_eq!(list[0]["project_ids"], json!([]));
}
