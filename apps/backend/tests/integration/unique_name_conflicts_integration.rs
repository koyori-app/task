//! 名前に一意制約を持つ定義（ラベル・カスタムフィールド・ステータス）の作成と改名が、
//! 重複で 409 を返すことを固定する。OpenAPI の 409 の宣言（TASK-795）の根拠になる挙動。
//! タスク種別は `task_types_integration` が同じことを見る。

use crate::common::{TestApp, insert_extra_project, json_body};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

struct Resource {
    path: &'static str,
    body: fn(&str) -> Value,
    /// 改名に使う HTTP メソッドが PATCH か（ほかは PUT）
    patch: bool,
}

const RESOURCES: [Resource; 3] = [
    Resource {
        path: "labels",
        body: |name| json!({ "name": name, "color": "#336699" }),
        patch: false,
    },
    Resource {
        path: "custom-fields",
        body: |name| json!({ "name": name, "field_type": "text" }),
        patch: true,
    },
    Resource {
        path: "statuses",
        body: |name| json!({ "name": name, "color": "#336699", "position": 9 }),
        patch: false,
    },
];

fn base(tenant_id: Uuid, project_id: Uuid, path: &str) -> String {
    format!("/v1/tenants/{tenant_id}/projects/{project_id}/{path}")
}

#[tokio::test]
async fn duplicate_names_return_409_on_create_and_rename() {
    let mut app = TestApp::new().await;
    let owner = app.insert_user(true, false).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let tp = app.insert_tenant_project(owner.id).await;
    let other_project = insert_extra_project(&app, tp.tenant_id).await;

    for r in &RESOURCES {
        let url = base(tp.tenant_id, tp.project_id, r.path);
        let create = |name: &'static str| app.post_json_with_session(&url, (r.body)(name));

        // 成功系: 違う名前なら 2 つとも作れる
        let first = create("一意-甲").await;
        assert_eq!(first.status(), StatusCode::CREATED, "{}", r.path);
        let second = create("一意-乙").await;
        assert_eq!(second.status(), StatusCode::CREATED, "{}", r.path);
        let second_id = json_body(second).await["id"]
            .as_str()
            .expect("id")
            .to_string();

        // 拒否系: 同じ名前の作成は 409
        let duplicate = create("一意-甲").await;
        assert_eq!(duplicate.status(), StatusCode::CONFLICT, "{}", r.path);
        assert_eq!(json_body(duplicate).await["message"], "conflict");

        // 拒否系: ほかの定義と同じ名前への改名は 409。対照: 空いている名前への改名は 200
        let item = format!("{url}/{second_id}");
        let rename = |name: &'static str| {
            let (app, item) = (&app, &item);
            async move {
                let body = json!({ "name": name });
                if r.patch {
                    app.patch_json_with_session(item, body).await
                } else {
                    app.put_json_with_session(item, body).await
                }
            }
        };
        let collide = rename("一意-甲").await;
        assert_eq!(collide.status(), StatusCode::CONFLICT, "{}", r.path);
        let renamed = rename("一意-丙").await;
        assert_eq!(renamed.status(), StatusCode::OK, "{}", r.path);

        // 対照: 別のプロジェクトでは同じ名前を使える
        let other = app
            .post_json_with_session(
                &base(tp.tenant_id, other_project, r.path),
                (r.body)("一意-甲"),
            )
            .await;
        assert_eq!(other.status(), StatusCode::CREATED, "{}", r.path);
    }
}
