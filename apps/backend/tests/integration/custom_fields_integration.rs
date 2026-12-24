use crate::common::TestApp;
use axum::http::StatusCode;
use entity::project_custom_fields;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, prelude::Uuid};
use serde_json::Value;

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

/// 選択肢の `value` も値と同じ 10,000 文字まで。定義できた選択肢は必ずタスクに設定できる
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
    let (longest, too_long) = ("あ".repeat(10_000), "あ".repeat(10_001));

    let rejected = app
        .post_json_with_session(&fields, definition(&too_long))
        .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        rejected.json::<Value>().await.expect("json")["message"],
        "options: 選択肢の value は 10,000 文字以内で指定してください"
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
    project_custom_fields::ActiveModel {
        id: Set(field_id),
        options: Set(Some(options(&too_long))),
        ..Default::default()
    }
    .update(&app.state.db)
    .await
    .expect("store long option");
    let list = app.get_with_session(&fields).await;
    assert_eq!(list.status(), StatusCode::OK);
    let list = list.json::<Value>().await.expect("json");
    assert!(list["fields"][0]["options"][0]["value"] == too_long.as_str());
    for (value, expected) in [
        (too_long.as_str(), StatusCode::BAD_REQUEST),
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
