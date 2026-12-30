use std::time::Duration;

use crate::common::TestApp;
use axum::http::StatusCode;
use entity::{project_custom_fields, task_custom_field_values};
use sea_orm::sea_query::{Expr, LockType};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QuerySelect, TransactionTrait, prelude::Uuid,
};
use serde_json::{Value, json};

#[tokio::test]
async fn custom_fields_integration_suite() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;

    let status_path = format!(
        "/v1/tenants/{}/projects/{}/statuses",
        tp.tenant_id, tp.project_id
    );
    let status_resp = app
        .post_json_with_session(
            &status_path,
            serde_json::json!({
                "name": "Todo", "color": "#336699", "position": 0, "is_default": true
            }),
        )
        .await;
    assert_eq!(status_resp.status(), StatusCode::CREATED);
    let status_id = status_resp.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let fields_base = format!(
        "/v1/tenants/{}/projects/{}/custom-fields",
        tp.tenant_id, tp.project_id
    );
    let tasks_base = format!(
        "/v1/tenants/{}/projects/{}/tasks",
        tp.tenant_id, tp.project_id
    );

    // --- フィールド定義作成 ---
    let number = app
        .post_json_with_session(
            &fields_base,
            serde_json::json!({
                "name": "Points", "field_type": "number", "is_required": true
            }),
        )
        .await;
    assert_eq!(number.status(), StatusCode::CREATED);
    let number_id = number.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let select = app
        .post_json_with_session(
            &fields_base,
            serde_json::json!({
                "name": "Size", "field_type": "select",
                "options": [{"label": "M", "value": "m"}, {"label": "L", "value": "l"}]
            }),
        )
        .await;
    assert_eq!(select.status(), StatusCode::CREATED);
    let select_id = select.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let text_field = app
        .post_json_with_session(
            &fields_base,
            serde_json::json!({
                "name": "Note", "field_type": "text"
            }),
        )
        .await;
    assert_eq!(text_field.status(), StatusCode::CREATED);
    let text_id = text_field.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let date_field = app
        .post_json_with_session(
            &fields_base,
            serde_json::json!({
                "name": "Due", "field_type": "date"
            }),
        )
        .await;
    assert_eq!(date_field.status(), StatusCode::CREATED);
    let date_id = date_field.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let url_field = app
        .post_json_with_session(
            &fields_base,
            serde_json::json!({
                "name": "Link", "field_type": "url"
            }),
        )
        .await;
    assert_eq!(url_field.status(), StatusCode::CREATED);
    let url_id = url_field.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    let checkbox_field = app
        .post_json_with_session(
            &fields_base,
            serde_json::json!({
                "name": "Done", "field_type": "checkbox"
            }),
        )
        .await;
    assert_eq!(checkbox_field.status(), StatusCode::CREATED);
    let checkbox_id = checkbox_field.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    // --- バリデーション: select で options 外の値 → 400 ---
    let bad_select = app
        .post_json_with_session(
            &tasks_base,
            serde_json::json!({
                "title": "bad-select", "status_id": status_id,
                "custom_field_values": [
                    {"field_id": number_id, "value": "1"},
                    {"field_id": select_id, "value": "xl"}
                ]
            }),
        )
        .await;
    assert_eq!(bad_select.status(), StatusCode::BAD_REQUEST);

    // --- バリデーション: number に非数値 → 400 ---
    let bad_number = app
        .post_json_with_session(
            &tasks_base,
            serde_json::json!({
                "title": "bad-number", "status_id": status_id,
                "custom_field_values": [{"field_id": number_id, "value": "abc"}]
            }),
        )
        .await;
    assert_eq!(bad_number.status(), StatusCode::BAD_REQUEST);

    // --- バリデーション: date に無効な日付 (2024-02-30) → 400 ---
    let bad_date = app
        .post_json_with_session(
            &tasks_base,
            serde_json::json!({
                "title": "bad-date", "status_id": status_id,
                "custom_field_values": [
                    {"field_id": number_id, "value": "1"},
                    {"field_id": date_id, "value": "2024-02-30"}
                ]
            }),
        )
        .await;
    assert_eq!(bad_date.status(), StatusCode::BAD_REQUEST);

    // --- バリデーション: checkbox に true/false 以外 → 400 ---
    let bad_checkbox = app
        .post_json_with_session(
            &tasks_base,
            serde_json::json!({
                "title": "bad-checkbox", "status_id": status_id,
                "custom_field_values": [
                    {"field_id": number_id, "value": "1"},
                    {"field_id": checkbox_id, "value": "yes"}
                ]
            }),
        )
        .await;
    assert_eq!(bad_checkbox.status(), StatusCode::BAD_REQUEST);

    // --- バリデーション: url に無効な URL → 400 ---
    let bad_url = app
        .post_json_with_session(
            &tasks_base,
            serde_json::json!({
                "title": "bad-url", "status_id": status_id,
                "custom_field_values": [
                    {"field_id": number_id, "value": "1"},
                    {"field_id": url_id, "value": "not-a-url"}
                ]
            }),
        )
        .await;
    assert_eq!(bad_url.status(), StatusCode::BAD_REQUEST);

    // --- バリデーション: is_required フィールドに明示的 null → 400 ---
    // ensure_required_custom_fields は done 状態時のみ呼ばれる設計のため、
    // 非 done ステータスで空配列を送っても 400 にはならない。
    // 必須チェックは値を明示的に null/空で送った場合に upsert_task_custom_field_values が検出する。
    let missing_required = app
        .post_json_with_session(
            &tasks_base,
            serde_json::json!({
                "title": "missing-required", "status_id": status_id,
                "custom_field_values": [{"field_id": number_id, "value": null}]
            }),
        )
        .await;
    assert_eq!(missing_required.status(), StatusCode::BAD_REQUEST);

    // --- 正常作成: 全フィールド型を含むタスク ---
    let task = app
        .post_json_with_session(
            &tasks_base,
            serde_json::json!({
                "title": "ok", "status_id": status_id,
                "custom_field_values": [
                    {"field_id": number_id, "value": "5"},
                    {"field_id": select_id, "value": "m"},
                    {"field_id": text_id, "value": "hello"},
                    {"field_id": date_id, "value": "2025-01-15"},
                    {"field_id": url_id, "value": "https://example.com"},
                    {"field_id": checkbox_id, "value": "true"}
                ]
            }),
        )
        .await;
    assert_eq!(task.status(), StatusCode::CREATED);
    let task_id = task.json::<Value>().await.expect("json")["id"]
        .as_str()
        .unwrap()
        .to_string();

    // --- GET: custom_field_values が全フィールド分返る ---
    let get = app
        .get_with_session(&format!("{tasks_base}/{task_id}"))
        .await;
    assert_eq!(get.status(), StatusCode::OK);
    let body = get.json::<Value>().await.expect("json");
    let values = body["custom_field_values"]
        .as_array()
        .expect("custom_field_values should be array");
    assert_eq!(values.len(), 6);
    assert!(
        values
            .iter()
            .any(|v| v["field"]["id"] == number_id && v["value"] == "5")
    );
    assert!(
        values.iter().any(|v| v["field"]["id"] == select_id
            && v["value"] == "m"
            && v["display_value"] == "M")
    );
    assert!(
        values
            .iter()
            .any(|v| v["field"]["id"] == text_id && v["value"] == "hello")
    );
    assert!(
        values
            .iter()
            .any(|v| v["field"]["id"] == date_id && v["value"] == "2025-01-15")
    );
    assert!(
        values
            .iter()
            .any(|v| v["field"]["id"] == url_id && v["value"] == "https://example.com")
    );
    assert!(
        values
            .iter()
            .any(|v| v["field"]["id"] == checkbox_id && v["value"] == "true")
    );

    // --- フィールド更新: PATCH ---
    let patch = app.patch_json_with_session(
        &format!("{fields_base}/{select_id}"),
        serde_json::json!({"options": [{"label": "M", "value": "m"}, {"label": "XL", "value": "xl"}]}),
    ).await;
    assert_eq!(patch.status(), StatusCode::OK);

    // --- フィールド削除 → タスク値も CASCADE 削除される ---
    let delete = app
        .delete_with_session(&format!("{fields_base}/{text_id}"))
        .await;
    assert_eq!(delete.status(), StatusCode::NO_CONTENT);

    let get2 = app
        .get_with_session(&format!("{tasks_base}/{task_id}"))
        .await;
    assert_eq!(get2.status(), StatusCode::OK);
    let body2 = get2.json::<Value>().await.expect("json");
    let values2 = body2["custom_field_values"].as_array().expect("array");
    assert_eq!(values2.len(), 5, "text フィールド削除後は5件");
    assert!(
        !values2.iter().any(|v| v["field"]["id"] == text_id),
        "削除済みフィールドは返らない"
    );
}

/// `select` の選択肢は件数と長さに上限があり、`label` / `value` だけを保存する（TASK-872）。
#[tokio::test]
async fn select_options_are_bounded_and_keep_only_label_and_value() {
    use serde_json::json;

    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let fields_base = format!(
        "/v1/tenants/{}/projects/{}/custom-fields",
        tp.tenant_id, tp.project_id
    );
    let numbered = |count: usize| -> Value {
        (0..count)
            .map(|i| json!({ "label": format!("L{i}"), "value": format!("v{i}") }))
            .collect()
    };
    let create = |field_type: &str, options: &Value| {
        app.post_json_with_session(
            &fields_base,
            // 名前はプロジェクト内で一意なので毎回変える
            json!({ "name": uuid::Uuid::new_v4(), "field_type": field_type, "options": options }),
        )
    };

    // 対照: 上限ちょうど（200 件・100 文字）は通る。長さはバイト数でなく文字数で数える
    let mut at_limit = numbered(200);
    at_limit[0] = json!({ "label": "あ".repeat(100), "value": "a".repeat(100) });
    at_limit[1] = json!({ "label": "😀".repeat(100), "value": "😀".repeat(100) });
    let created = create("select", &at_limit).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.expect("json");
    assert_eq!(created["options"], at_limit);
    let field_path = format!("{fields_base}/{}", created["id"].as_str().expect("id"));

    // 拒否: 作成と更新の両方で 400
    for (case, options) in [
        ("201 件", numbered(201)),
        (
            "101 文字の label",
            json!([{ "label": "あ".repeat(101), "value": "s" }]),
        ),
        (
            "101 文字の value",
            json!([{ "label": "S", "value": "a".repeat(101) }]),
        ),
        ("空の配列", json!([])),
        ("空白だけの label", json!([{ "label": " ", "value": "s" }])),
        (
            "前後に空白のある value",
            json!([{ "label": "S", "value": " s" }]),
        ),
        (
            "value の重複",
            json!([{ "label": "S", "value": "s" }, { "label": "T", "value": "s" }]),
        ),
        ("配列でない", json!({ "label": "S", "value": "s" })),
        ("label が数値", json!([{ "label": 1, "value": "s" }])),
        ("value が無い", json!([{ "label": "S" }])),
        ("要素が配列", json!([["S", "s"]])),
    ] {
        let created = create("select", &options).await;
        assert_eq!(created.status(), StatusCode::BAD_REQUEST, "作成: {case}");
        let updated = app
            .patch_json_with_session(&field_path, json!({ "options": options }))
            .await;
        assert_eq!(updated.status(), StatusCode::BAD_REQUEST, "更新: {case}");
    }
    let not_select = create("text", &numbered(1)).await;
    assert_eq!(not_select.status(), StatusCode::BAD_REQUEST);

    // 拒否した更新は保存されない
    let list: Value = app
        .get_with_session(&fields_base)
        .await
        .json()
        .await
        .expect("json");
    assert_eq!(list["fields"].as_array().expect("fields").len(), 1);
    assert_eq!(list["fields"][0]["options"], at_limit);

    // label / value 以外のキーは、作成でも更新でも保存しない
    let extra = json!([{ "label": "S", "value": "s", "color": "#fff", "extra": { "a": 1 } }]);
    let stripped = json!([{ "label": "S", "value": "s" }]);
    let created = create("select", &extra).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.expect("json");
    assert_eq!(created["options"], stripped);
    let updated = app
        .patch_json_with_session(&field_path, json!({ "options": extra }))
        .await;
    assert_eq!(updated.status(), StatusCode::OK);
    let updated: Value = updated.json().await.expect("json");
    assert_eq!(updated["options"], stripped);
    let list: Value = app
        .get_with_session(&fields_base)
        .await
        .json()
        .await
        .expect("json");
    for field in list["fields"].as_array().expect("fields") {
        assert_eq!(field["options"], stripped);
    }
}

/// 値の長さの上限（全型 10,000 文字、url は 2,048 文字）。上限はバイトでなく文字で数える
#[tokio::test]
async fn custom_field_values_are_limited_in_length() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let status_id = crate::common::create_status(&app, &tp, "Todo", false).await;
    let base = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);
    let tasks_base = format!("{base}/tasks");

    let url_of = |len: usize| {
        let prefix = "https://example.com/";
        format!("{prefix}{}", "a".repeat(len - prefix.len()))
    };
    let number_of = |len: usize| format!("{}1", "0".repeat(len - 1));
    for (field_type, longest, too_long) in [
        ("text", "あ".repeat(10_000), "あ".repeat(10_001)),
        ("url", url_of(2_048), url_of(2_049)),
        ("number", number_of(10_000), number_of(10_001)),
    ] {
        // 理由には送った値を入れず、対象と上限を示す
        let (value_path, reason) = if field_type == "url" {
            (
                "custom_field_values",
                "url 型の値は 2,048 文字以内で指定してください",
            )
        } else {
            (
                "custom_field_values[0].value",
                "10,000 文字以内で指定してください",
            )
        };
        let field = app
            .post_json_with_session(
                &format!("{base}/custom-fields"),
                serde_json::json!({ "name": field_type, "field_type": field_type }),
            )
            .await;
        assert_eq!(field.status(), StatusCode::CREATED);
        let field_id = field.json::<Value>().await.expect("json")["id"].clone();
        let values = |value: &str| serde_json::json!([{ "field_id": field_id, "value": value }]);
        let create = |value: &str| {
            serde_json::json!({
                "title": field_type, "status_id": status_id, "custom_field_values": values(value)
            })
        };

        let rejected = app
            .post_json_with_session(&tasks_base, create(&too_long))
            .await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST, "{field_type}");
        assert_eq!(
            rejected.json::<Value>().await.expect("json")["message"],
            format!("{value_path}: {reason}")
        );
        // 一括作成では何件目かも残る
        let rejected = app
            .post_json_with_session(
                &format!("{tasks_base}/bulk-create"),
                serde_json::json!({ "tasks": [create(&longest), create(&too_long)] }),
            )
            .await;
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST, "{field_type}");
        let message = rejected.json::<Value>().await.expect("json")["message"].clone();
        let message = message.as_str().expect("message");
        assert!(message.starts_with("tasks[1]"), "{message}");
        assert!(
            message.ends_with(&format!("{value_path}: {reason}")),
            "{message}"
        );
        let created = app
            .post_json_with_session(&tasks_base, create(&longest))
            .await;
        assert_eq!(created.status(), StatusCode::CREATED, "{field_type}");
        let task = created.json::<Value>().await.expect("json");
        let task_path = format!("{tasks_base}/{}", task["id"].as_str().expect("task id"));

        for (value, expected) in [
            (&too_long, StatusCode::BAD_REQUEST),
            (&longest, StatusCode::OK),
        ] {
            let updated = app
                .put_json_with_session(
                    &task_path,
                    serde_json::json!({ "custom_field_values": values(value) }),
                )
                .await;
            assert_eq!(updated.status(), expected, "{field_type}");
        }
    }
}

/// 選択肢の `value` の上限（100 文字）は値の上限の内にあり、定義できた選択肢は必ずタスクに設定できる。
/// 超えたときは対象と上限を理由に返す
#[tokio::test]
async fn select_option_values_are_limited_in_length() {
    let mut app = TestApp::new().await;
    let user = app.insert_user(true, false).await;
    app.login_session_no_content(&user.email, &user.password)
        .await;
    let tp = app.insert_tenant_project(user.id).await;
    let status_id = crate::common::create_status(&app, &tp, "Todo", false).await;
    let base = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);
    let fields = format!("{base}/custom-fields");
    let options = |value: &str| serde_json::json!([{ "label": "長い", "value": value }]);
    let definition = |value: &str| {
        serde_json::json!({
            "name": "Size", "field_type": "select", "is_required": true, "options": options(value)
        })
    };
    let (longest, too_long) = ("あ".repeat(100), "あ".repeat(101));

    let rejected = app
        .post_json_with_session(&fields, definition(&too_long))
        .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        rejected.json::<Value>().await.expect("json")["message"],
        "options[0].value: 1〜100 文字で指定してください"
    );
    let field = app
        .post_json_with_session(&fields, definition(&longest))
        .await;
    assert_eq!(field.status(), StatusCode::CREATED);
    let field = field.json::<Value>().await.expect("json");
    let task = app
        .post_json_with_session(
            &format!("{base}/tasks"),
            serde_json::json!({
                "title": "t", "status_id": status_id,
                "custom_field_values": [{ "field_id": field["id"], "value": longest }]
            }),
        )
        .await;
    assert_eq!(task.status(), StatusCode::CREATED);

    // 上限を設ける前に保存した長い選択肢は、読めて、上限内の選択肢へ置き換えられる
    let field_id: Uuid = field["id"].as_str().expect("id").parse().expect("uuid");
    let legacy = "あ".repeat(10_001);
    project_custom_fields::ActiveModel {
        id: Set(field_id),
        options: Set(Some(options(&legacy))),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("store long option");
    let list = app.get_with_session(&fields).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list = list.json::<Value>().await.expect("json");
    assert!(list["fields"][0]["options"][0]["value"] == legacy.as_str());
    for (value, expected) in [
        (legacy.as_str(), StatusCode::BAD_REQUEST),
        ("s", StatusCode::OK),
    ] {
        let updated = app
            .patch_json_with_session(
                &format!("{fields}/{field_id}"),
                serde_json::json!({ "options": options(value) }),
            )
            .await;
        assert_eq!(updated.status(), expected);
    }
}

/// S・M・L の select フィールドを 1 つ持つプロジェクト
struct SizeFixture {
    app: TestApp,
    fields_base: String,
    tasks_base: String,
    status_id: String,
    field_id: Uuid,
}

impl SizeFixture {
    async fn new() -> Self {
        let mut app = TestApp::new().await;
        let user = app.insert_user(true, false).await;
        app.login_session_no_content(&user.email, &user.password)
            .await;
        let tp = app.insert_tenant_project(user.id).await;
        let base = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id);
        let status = app
            .post_json_with_session(
                &format!("{base}/statuses"),
                json!({"name": "Todo", "color": "#336699", "position": 0, "is_default": true}),
            )
            .await;
        assert_eq!(status.status(), StatusCode::CREATED);
        let status_id = status.json::<Value>().await.unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let fields_base = format!("{base}/custom-fields");
        let field = app
            .post_json_with_session(
                &fields_base,
                json!({"name": "Size", "field_type": "select", "options": size_options("sml")}),
            )
            .await;
        assert_eq!(field.status(), StatusCode::CREATED);
        let field_id = field.json::<Value>().await.unwrap()["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        Self {
            app,
            fields_base,
            tasks_base: format!("{base}/tasks"),
            status_id,
            field_id,
        }
    }

    /// Size に `value` を持つタスクを作る
    async fn task(&self, value: &str) -> Uuid {
        let response = self
            .app
            .post_json_with_session(
                &self.tasks_base,
                json!({
                    "title": format!("size {value}"), "status_id": self.status_id,
                    "custom_field_values": [{"field_id": self.field_id, "value": value}]
                }),
            )
            .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json::<Value>().await.unwrap()["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    async fn set_value(&self, task_id: Uuid, value: Value) -> StatusCode {
        self.app
            .put_json_with_session(
                &format!("{}/{task_id}", self.tasks_base),
                json!({"custom_field_values": [{"field_id": self.field_id, "value": value}]}),
            )
            .await
            .status()
    }

    async fn delete_task(&self, task_id: Uuid) {
        let response = self
            .app
            .delete_with_session(&format!("{}/{task_id}", self.tasks_base))
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    fn field_path(&self) -> String {
        format!("{}/{}", self.fields_base, self.field_id)
    }

    async fn patch_options(&self, options: Value) -> (StatusCode, Value) {
        let response = self
            .app
            .patch_json_with_session(&self.field_path(), json!({ "options": options }))
            .await;
        (response.status(), response.json().await.unwrap())
    }

    async fn stored_options(&self) -> Value {
        project_custom_fields::Entity::find_by_id(self.field_id)
            .one(&self.app.state.db)
            .await
            .unwrap()
            .unwrap()
            .options
            .unwrap()
    }

    /// `task_custom_field_values` の行の値（行が無ければ `None`）
    async fn stored_value(&self, task_id: Uuid) -> Option<String> {
        task_custom_field_values::Entity::find_by_id((task_id, self.field_id))
            .one(&self.app.state.db)
            .await
            .unwrap()
            .and_then(|row| row.value)
    }
}

/// `"sm"` → `[{"label":"S","value":"s"},{"label":"M","value":"m"}]`
fn size_options(values: &str) -> Value {
    values
        .chars()
        .map(|c| json!({"label": c.to_uppercase().to_string(), "value": c.to_string()}))
        .collect()
}

#[tokio::test]
async fn removing_a_used_select_option_is_rejected_with_counts() {
    let fx = SizeFixture::new().await;
    let task = fx.task("m").await;

    let (status, body) = fx.patch_options(size_options("sl")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["message"], "使用中の選択肢は外せません（M: 1 件）");
    assert_eq!(fx.stored_options().await, size_options("sml"));
    assert_eq!(fx.stored_value(task).await.as_deref(), Some("m"));

    // 同じ要求のほかの変更も書かれない
    let response = fx
        .app
        .patch_json_with_session(
            &fx.field_path(),
            json!({"name": "Renamed", "options": size_options("sl")}),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let field = project_custom_fields::Entity::find_by_id(fx.field_id)
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(field.name, "Size");
}

#[tokio::test]
async fn unused_options_labels_and_order_can_change_while_another_option_is_used() {
    let fx = SizeFixture::new().await;
    let task = fx.task("m").await;

    // 使われていない s を外し、x を足す
    let (status, _) = fx.patch_options(size_options("mlx")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fx.stored_options().await, size_options("mlx"));

    // 並べ替え
    let (status, _) = fx.patch_options(size_options("xlm")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fx.stored_options().await, size_options("xlm"));

    // 使用中の選択肢の label だけの変更
    let (status, _) = fx
        .patch_options(json!([{"label": "Medium", "value": "m"}]))
        .await;
    assert_eq!(status, StatusCode::OK);
    let task: Value = fx
        .app
        .get_with_session(&format!("{}/{task}", fx.tasks_base))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(task["custom_field_values"][0]["value"], "m");
    assert_eq!(task["custom_field_values"][0]["display_value"], "Medium");
}

#[tokio::test]
async fn option_can_be_removed_after_the_value_is_cleared() {
    let fx = SizeFixture::new().await;
    let task = fx.task("m").await;
    assert_eq!(fx.set_value(task, Value::Null).await, StatusCode::OK);

    let (status, _) = fx.patch_options(size_options("sl")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        fx.set_value(task, json!("m")).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(fx.stored_value(task).await, None);
}

#[tokio::test]
async fn removing_an_option_purges_values_of_deleted_tasks_only() {
    let fx = SizeFixture::new().await;
    let deleted_m = fx.task("m").await;
    let deleted_l = fx.task("l").await;
    let live_s = fx.task("s").await;
    fx.delete_task(deleted_m).await;
    fx.delete_task(deleted_l).await;
    assert_eq!(fx.stored_value(deleted_m).await.as_deref(), Some("m"));

    let (status, _) = fx.patch_options(size_options("sl")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fx.stored_value(deleted_m).await, None);
    assert_eq!(fx.stored_value(deleted_l).await.as_deref(), Some("l"));
    assert_eq!(fx.stored_value(live_s).await.as_deref(), Some("s"));
}

#[tokio::test]
async fn rejection_lists_every_used_option_in_the_previous_order() {
    let fx = SizeFixture::new().await;
    fx.task("l").await;
    fx.task("m").await;
    fx.task("m").await;

    let (status, body) = fx.patch_options(size_options("s")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body["message"],
        "使用中の選択肢は外せません（M: 2 件、L: 1 件）"
    );

    // 使用中の選択肢を残せば、未使用の s は外せる
    let (status, _) = fx.patch_options(size_options("ml")).await;
    assert_eq!(status, StatusCode::OK);
}

/// 外す選択肢の数が、Postgres の 1 文の束縛値の上限（65535）を越えても数えられ、外せる。
/// API は 200 件までしか受けないので、上限の前に保存された定義を DB へ直に書いて作る
#[tokio::test]
async fn more_options_than_the_bind_limit_can_be_removed_at_once() {
    let fx = SizeFixture::new().await;
    let many: Value = (0..65_536)
        .map(|i| json!({"label": "x", "value": i.to_string()}))
        .collect();
    project_custom_fields::Entity::update_many()
        .col_expr(project_custom_fields::Column::Options, Expr::value(many))
        .filter(project_custom_fields::Column::Id.eq(fx.field_id))
        .exec(&fx.app.state.db)
        .await
        .unwrap();
    let task = fx.task("65535").await;

    let (status, body) = fx.patch_options(size_options("0")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["message"], "使用中の選択肢は外せません（x: 1 件）");

    assert_eq!(fx.set_value(task, Value::Null).await, StatusCode::OK);
    let (status, _) = fx.patch_options(size_options("0")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fx.stored_options().await, size_options("0"));
}

#[tokio::test]
async fn duplicate_name_conflict_is_distinct_from_option_in_use() {
    let fx = SizeFixture::new().await;
    let other = fx
        .app
        .post_json_with_session(
            &fx.fields_base,
            json!({"name": "Note", "field_type": "text"}),
        )
        .await;
    assert_eq!(other.status(), StatusCode::CREATED);

    let response = fx
        .app
        .patch_json_with_session(&fx.field_path(), json!({"name": "Note"}))
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body: Value = response.json().await.unwrap();
    assert!(
        !body["message"]
            .as_str()
            .unwrap()
            .starts_with("使用中の選択肢は外せません")
    );
}

async fn backend_pid<C: ConnectionTrait>(conn: &C) -> i32 {
    conn.query_one_raw(sea_orm::Statement::from_string(
        sea_orm::DatabaseBackend::Postgres,
        "SELECT pg_backend_pid() AS pid",
    ))
    .await
    .unwrap()
    .unwrap()
    .try_get::<i32>("", "pid")
    .unwrap()
}

/// `pid` の接続を待っているセッションが現れるまで待つ
async fn wait_blocked_by(app: &TestApp, pid: i32) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let row = app
                .state
                .db
                .query_one_raw(sea_orm::Statement::from_sql_and_values(
                    sea_orm::DatabaseBackend::Postgres,
                    "SELECT COUNT(*)::bigint AS n FROM pg_stat_activity \
                     WHERE $1 = ANY(pg_blocking_pids(pid))",
                    [pid.into()],
                ))
                .await
                .unwrap()
                .unwrap();
            if row.try_get::<i64>("", "n").unwrap() >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("blocked on the custom field row");
}

/// 値の書き込みが定義の行を持つ間、選択肢を外す更新は待ち、書かれた値を見て 409 になる
#[tokio::test]
async fn removing_an_option_waits_for_a_concurrent_value_write() {
    let fx = SizeFixture::new().await;
    let task = fx.task("s").await;
    let holder = fx.app.state.db.begin().await.unwrap();
    project_custom_fields::Entity::find_by_id(fx.field_id)
        .lock(LockType::Share)
        .one(&holder)
        .await
        .unwrap()
        .unwrap();
    let pid = backend_pid(&holder).await;
    let request = fx
        .app
        .session_client()
        .patch(format!("{}{}", fx.app.base_url(), fx.field_path()))
        .json(&json!({"options": size_options("sl")}));
    let removing = tokio::spawn(async move { request.send().await.unwrap() });
    wait_blocked_by(&fx.app, pid).await;

    task_custom_field_values::Entity::update_many()
        .col_expr(task_custom_field_values::Column::Value, Expr::value("m"))
        .filter(task_custom_field_values::Column::TaskId.eq(task))
        .exec(&holder)
        .await
        .unwrap();
    holder.commit().await.unwrap();

    let response = tokio::time::timeout(Duration::from_secs(10), removing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(fx.stored_options().await, size_options("sml"));
    assert_eq!(fx.stored_value(task).await.as_deref(), Some("m"));
}

/// 定義の更新が行を持つ間、値の書き込みは待ち、外された選択肢なら 400 になる。
/// `clear_parent` は SERIALIZABLE の経路（40001 のやり直し）を通す
async fn value_write_waits_for_a_concurrent_option_removal(clear_parent: bool) {
    let fx = SizeFixture::new().await;
    let task = fx.task("s").await;
    assert_eq!(fx.set_value(task, Value::Null).await, StatusCode::OK);
    let holder = fx.app.state.db.begin().await.unwrap();
    project_custom_fields::Entity::find_by_id(fx.field_id)
        .lock(LockType::Update)
        .one(&holder)
        .await
        .unwrap()
        .unwrap();
    let pid = backend_pid(&holder).await;
    let request = fx
        .app
        .session_client()
        .put(format!("{}{}/{task}", fx.app.base_url(), fx.tasks_base))
        .json(&json!({
            "clear_parent_task_id": clear_parent,
            "custom_field_values": [{"field_id": fx.field_id, "value": "m"}]
        }));
    let writing = tokio::spawn(async move { request.send().await.unwrap() });
    wait_blocked_by(&fx.app, pid).await;

    project_custom_fields::Entity::update_many()
        .col_expr(
            project_custom_fields::Column::Options,
            Expr::value(size_options("sl")),
        )
        .filter(project_custom_fields::Column::Id.eq(fx.field_id))
        .exec(&holder)
        .await
        .unwrap();
    holder.commit().await.unwrap();

    let response = tokio::time::timeout(Duration::from_secs(10), writing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(fx.stored_value(task).await, None);
}

#[tokio::test]
async fn value_write_waits_for_a_concurrent_option_removal_read_committed() {
    value_write_waits_for_a_concurrent_option_removal(false).await;
}

#[tokio::test]
async fn value_write_waits_for_a_concurrent_option_removal_serializable() {
    value_write_waits_for_a_concurrent_option_removal(true).await;
}
