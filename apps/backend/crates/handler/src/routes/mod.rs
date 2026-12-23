// テストケースの一覧（docs/dev/features/drive/index.md から移した）
// - OpenAPI 全体の prefix 重複検出

use axum::http::{HeaderValue, header};
use tower_http::set_header::SetResponseHeaderLayer;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;

pub mod admin;
pub mod auth;
pub mod desktop;
pub mod drive;
pub mod forgejo;
pub mod github;
pub mod gitlab;
pub mod oauth_grants;
pub mod personal_tokens;
pub mod reviews;
pub mod tenants;
pub mod users;
pub mod webhooks;

/// `RequestBodyLimitLayer` を掛け、そのルートの全操作に 413 を宣言する。このレイヤーは本文を読まない
/// 操作（GET など）でも、Content-Length が上限を超えればハンドラーの前に 413 を返す。本文の形
/// （ServerError）は `openapi::register_schemas` が足す（TASK-805）
pub(crate) fn limit_body(
    mut router: OpenApiRouter<AppState>,
    limit: usize,
) -> OpenApiRouter<AppState> {
    for item in router.get_openapi_mut().paths.paths.values_mut() {
        let ops = [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.patch,
        ];
        for op in ops.into_iter().flatten() {
            op.responses
                .responses
                .entry("413".to_string())
                .or_insert_with(|| {
                    utoipa::openapi::ResponseBuilder::new()
                        .description("本文が上限を超えています")
                        .build()
                        .into()
                });
        }
    }
    router.layer(tower_http::limit::RequestBodyLimitLayer::new(limit))
}

pub fn create_routes() -> OpenApiRouter<AppState> {
    // ドライブはユーザーがアップロードしたファイルをそのまま配信するため、
    // ブラウザの MIME スニッフィング（application/octet-stream を HTML と解釈する等）を全経路で止める。
    OpenApiRouter::new()
        .nest(
            "/v1",
            OpenApiRouter::new()
                .nest("/admin", crate::routes::admin::routes())
                .nest("/auth", crate::routes::auth::routes())
                .nest("/desktop", crate::routes::desktop::routes())
                .nest("/personal_tokens", crate::routes::personal_tokens::routes())
                .nest("/oauth_grants", crate::routes::oauth_grants::routes())
                .nest("/users", crate::routes::users::routes())
                .nest("/tenants", crate::routes::tenants::routes())
                .nest("/invitations", crate::routes::tenants::invitation_routes())
                .nest("/github", crate::routes::github::public_github_routes())
                .nest("/forgejo", crate::routes::forgejo::public_forgejo_routes())
                .nest("/gitlab", crate::routes::gitlab::public_gitlab_routes())
                .nest("/drive", crate::routes::drive::public_routes())
                .nest(
                    "/public",
                    OpenApiRouter::new()
                        .routes(routes!(crate::handlers::public::get_public_project))
                        .routes(routes!(crate::handlers::public::get_public_task)),
                )
                .nest(
                    "/avatars",
                    OpenApiRouter::new().routes(routes!(crate::handlers::avatars::get_avatar)),
                )
                .nest(
                    "/tenant-icons",
                    OpenApiRouter::new().routes(routes!(crate::handlers::tenants::get_tenant_icon)),
                )
                .nest(
                    "/project-icons",
                    OpenApiRouter::new()
                        .routes(routes!(crate::handlers::projects::get_project_icon)),
                )
                .nest(
                    "/favicons",
                    OpenApiRouter::new().routes(routes!(crate::handlers::favicons::get_favicon)),
                ),
        )
        // レイヤーは登録済みのルートにのみ適用されるため、nest の後に付ける。
        .layer(axum::middleware::map_response(
            crate::middlewares::input_rejection::rejection_as_json,
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        // MatchedPath は経路解決の後に挿入されるため、route_layer で経路解決後に掛ける
        .route_layer(axum::middleware::from_fn(
            crate::middlewares::no_store_public_reads::no_store_public_reads,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// operationId の重複は OpenAPI 仕様違反で、openapi-typescript の生成型が
    /// 重複同士のユニオンになって静かに壊れる（#618 / #620 のレビューで実発生）。
    /// utoipa は関数名を既定の operationId にするため、別モジュールの同名ハンドラーが
    /// 重複を作る。衝突したら片方の `#[utoipa::path]` に `operation_id` を明示すること。
    #[test]
    fn openapi_operation_ids_are_unique() {
        let (_, openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(create_routes())
            .split_for_parts();
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");

        let mut locations_by_id: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for (path, item) in doc["paths"].as_object().expect("paths object") {
            let Some(item) = item.as_object() else {
                continue;
            };
            for (method, op) in item {
                let Some(id) = op.as_object().and_then(|o| o.get("operationId")) else {
                    continue;
                };
                locations_by_id
                    .entry(id.as_str().expect("operationId string").to_string())
                    .or_default()
                    .push(format!("{method} {path}"));
            }
        }

        let duplicates: Vec<_> = locations_by_id
            .iter()
            .filter(|(_, locations)| locations.len() > 1)
            .collect();
        assert!(
            duplicates.is_empty(),
            "operationId が重複しています。該当ハンドラーの #[utoipa::path] に operation_id を明示してください: {duplicates:#?}"
        );
    }

    /// 業務の規則で 409 を返す API は、応答に 409 を宣言する。`CrudErrors` には 409 が無く、
    /// 宣言を忘れると OpenAPI と frontend の型から 409 が消える（TASK-792）。
    /// 一意制約の違反も `AppError::from(DbErr)` が 409 に変えるので、名前などの重複で
    /// 一意制約に当たる作成・更新の API も含める（TASK-795）。
    /// 一覧は 409 を宣言している API の全体で、宣言の削除と追加のどちらでも落ちる。
    /// shortcut: 409 を返すかはコードから機械的に分からないので一覧で固定する。新しく 409 を返す API を足したら加える
    #[test]
    fn conflicting_operations_declare_409() {
        let (_, openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(create_routes())
            .split_for_parts();
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");

        let mut declared = std::collections::BTreeSet::new();
        for item in doc["paths"].as_object().expect("paths object").values() {
            for op in item.as_object().into_iter().flat_map(|o| o.values()) {
                if let Some(id) = op["operationId"].as_str()
                    && op["responses"].get("409").is_some()
                {
                    declared.insert(id);
                }
            }
        }

        let expected = std::collections::BTreeSet::from([
            "accept_invitation",
            "accept_my_invitation",
            "acknowledge_merge_effects",
            "add_assignee",
            "add_member",
            "add_project_member",
            "add_relation",
            "assign_tasks_to_sprint",
            "attach_task_file",
            "carry_over_review",
            "complete_assignee",
            "complete_sprint",
            "connect_forgejo_repository",
            "connect_github_repository",
            "connect_gitlab_project",
            "create_custom_field",
            "create_folder",
            "create_invitation",
            "create_label",
            "create_project",
            "create_review",
            "create_share",
            "create_status",
            "create_task",
            "create_task_type",
            "create_tenant",
            "create_user",
            "delete_folder",
            "delete_share",
            "delete_sprint",
            "delete_task_description_revision",
            "detach_task_file",
            "disconnect_connection",
            "flush_collab",
            "get_review_summary",
            "import_forgejo_issues",
            "import_github_issues",
            "import_gitlab_issues",
            "init_collab",
            "link_task_pull_request",
            "list_connections",
            "list_folders",
            "list_review_findings",
            "list_reviews",
            "list_shares",
            "oauth_callback",
            "oauth_start",
            "password_reset",
            "post_collab_update",
            "registration_finish",
            "registration_start",
            "remove_project_member",
            "reopen_assignee",
            "resend_invitation",
            "resend_verification_email",
            "select_authorized_github_installation",
            "set_initial_password",
            "start_sprint",
            "start_timer",
            "stop_timer",
            "totp_setup",
            "totp_verify_setup",
            "update_custom_field",
            "update_folder",
            "update_label",
            "update_project_member",
            "update_review_finding_content",
            "update_review_finding_state",
            "update_sprint",
            "update_status",
            "update_task",
            "update_task_type",
        ]);
        let missing: Vec<_> = expected.difference(&declared).collect();
        let unlisted: Vec<_> = declared.difference(&expected).collect();
        assert!(
            missing.is_empty(),
            "409 を返すのに応答に宣言していない（または operationId が変わった）: {missing:?}"
        );
        assert!(
            unlisted.is_empty(),
            "409 を新しく宣言した API を一覧に加えてください: {unlisted:?}"
        );
    }

    /// 入力の検証や形の違いで 400 を返す API は、応答に 400 を宣言する。`CrudErrors` には
    /// 400 が無く、宣言を忘れると OpenAPI と frontend の型から 400 が消える（TASK-75）。
    /// shortcut: 400 は本文・クエリを読む API のほぼ全部が返しうるので、確かめた API だけを固定する。
    /// 宣言の漏れを見つけたら加える
    #[test]
    fn validating_operations_declare_400() {
        let (_, openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(create_routes())
            .split_for_parts();
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");

        let mut declared = std::collections::BTreeSet::new();
        for item in doc["paths"].as_object().expect("paths object").values() {
            for op in item.as_object().into_iter().flat_map(|o| o.values()) {
                if let Some(id) = op["operationId"].as_str()
                    && op["responses"].get("400").is_some()
                {
                    declared.insert(id);
                }
            }
        }

        let expected = std::collections::BTreeSet::from([
            "create_project",
            "create_tenant",
            "get_review_summary",
            "list_review_findings",
            "list_reviews",
            "update_project",
            "update_tenant",
        ]);
        let missing: Vec<_> = expected.difference(&declared).collect();
        assert!(
            missing.is_empty(),
            "400 を返すのに応答に宣言していない（または operationId が変わった）: {missing:?}"
        );

        // 検証の失敗も `AppError` の 400 も、本文は ServerError の JSON（TASK-799）
        for item in doc["paths"].as_object().expect("paths object").values() {
            for op in item.as_object().into_iter().flat_map(|o| o.values()) {
                let Some(id) = op["operationId"]
                    .as_str()
                    .filter(|id| expected.contains(id))
                else {
                    continue;
                };
                let content = op["responses"]["400"]["content"]
                    .as_object()
                    .expect("400 content");
                let types: Vec<_> = content.keys().map(String::as_str).collect();
                assert_eq!(types, ["application/json"], "{id} の 400 の content type");
                assert!(
                    accepts_server_error(&content["application/json"]["schema"]),
                    "{id} の 400 が ServerError でない"
                );
            }
        }
    }

    /// 400 の JSON の schema が ServerError を受けるか。`#[to_schema]` の宣言は中身を展開するので、
    /// `$ref` のほか `message` だけを持つ object も ServerError とみなす。anyOf はどれかが受ければよい。
    /// oneOf は受けない（ServerError に重なる型と並べると、両方に合う本文が仕様違反になる）
    fn accepts_server_error(schema: &serde_json::Value) -> bool {
        if let Some(items) = schema["anyOf"].as_array() {
            return items.iter().any(accepts_server_error);
        }
        schema["$ref"] == "#/components/schemas/ServerError"
            || (schema["type"] == "object"
                && schema["properties"]
                    .as_object()
                    .is_some_and(|p| p.len() == 1 && p["message"]["type"] == "string"))
    }

    /// 入力（本文・パス・クエリ）を読む操作は、読めない入力に ServerError の JSON の 400 を返す
    /// （`middlewares::input_rejection`）。`register_schemas` を通した文書で、その操作がすべて
    /// 400 を JSON で宣言し、text/plain の 400 がどこにも無いことを確かめる（TASK-799）。
    /// `Valid<…>` を使うハンドラーはソースから拾い、宣言から入力が抜けて一括の 400 を逃していないかも
    /// 見る（TASK-798）。一覧を手で保たない
    ///
    /// 本文を読む操作は、上限を超えた本文に ServerError の JSON の 413 を返す（TASK-805）。
    /// `requestBody` を持つ操作と、本文を読む抽出器（`Json` / `Form` / `Multipart` / `Bytes` /
    /// `String` / `Request`）をソースから拾った操作が、どれも 413 を JSON で宣言していることも見る
    #[test]
    fn input_reading_operations_declare_json_400() {
        let (_, mut openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(create_routes())
            .split_for_parts();
        crate::openapi::register_schemas(&mut openapi);
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");
        let mut ops = std::collections::BTreeMap::new();
        let mut missing = Vec::new();
        for (path, item) in doc["paths"].as_object().expect("paths object") {
            for op in item.as_object().into_iter().flat_map(|o| o.values()) {
                let Some(id) = op["operationId"].as_str() else {
                    continue;
                };
                ops.insert(id.to_string(), op.clone());
                let bad_request = &op["responses"]["400"]["content"];
                assert!(
                    bad_request["text/plain"].is_null(),
                    "{id} が text/plain の 400 を宣言している"
                );
                let reads_input = path.contains('{')
                    || !op["requestBody"].is_null()
                    || !op["responses"]["413"].is_null()
                    || op["parameters"].as_array().is_some_and(|p| !p.is_empty());
                if reads_input && !accepts_server_error(&bad_request["application/json"]["schema"])
                {
                    missing.push(id.to_string());
                }
                let too_large = &op["responses"]["413"]["content"];
                assert!(
                    too_large["text/plain"].is_null(),
                    "{id} が text/plain の 413 を宣言している"
                );
                if !op["requestBody"].is_null()
                    && !accepts_server_error(&too_large["application/json"]["schema"])
                {
                    missing.push(format!("{id}（413）"));
                }
            }
        }
        // 走査が壊れて何も見ないと、以降の検査は素通りしてしまう
        assert!(ops.len() > 200, "操作を拾えていない: {}", ops.len());
        assert!(
            missing.is_empty(),
            "入力を読むのに ServerError の 400（本文なら 413 も）を宣言していない: {missing:?}"
        );

        // タスク一覧の 400 は、条件式の誤り（`TaskQueryErrorResponse`）と抽出器の拒否（ServerError）の
        // どちらの本文も受ける
        let list_tasks = &ops["list_tasks"]["responses"]["400"]["content"]["application/json"];
        for body in [
            serde_json::json!({"message": "invalid-task-query", "errors": []}),
            serde_json::json!({"message": "Failed to deserialize query string"}),
        ] {
            let accepted = list_tasks["schema"]["anyOf"]
                .as_array()
                .expect("list_tasks の 400 が anyOf でない")
                .iter()
                .any(|item| {
                    let name = item["$ref"].as_str().expect("$ref").rsplit('/').next();
                    let schema = &doc["components"]["schemas"][name.expect("name")];
                    let object = body.as_object().expect("object");
                    schema["required"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .all(|key| object.contains_key(key.as_str().expect("key")))
                        && (schema["additionalProperties"] != false
                            || object.keys().all(|k| !schema["properties"][k].is_null()))
                });
            assert!(accepted, "list_tasks の 400 が {body} を受けない");
        }

        // `RequestBodyLimitLayer` は本文を読まない操作でも Content-Length で 413 を返す。掛けるのは
        // 全操作に 413 を宣言する `limit_body` だけにする
        let routes_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/routes");
        let mut layered = 0;
        for entry in std::fs::read_dir(&routes_dir).expect("read routes dir") {
            let path = entry.expect("dir entry").path();
            let src = std::fs::read_to_string(&path).expect("read");
            let count = src
                .matches(concat!("RequestBodyLimitLayer", "::new("))
                .count();
            if path.ends_with("mod.rs") {
                layered += count;
            } else {
                assert_eq!(
                    count, 0,
                    "{path:?} が limit_body を通さずに上限を掛けている"
                );
            }
        }
        assert_eq!(
            layered, 1,
            "limit_body の外で RequestBodyLimitLayer を掛けている"
        );
        let (_, drive) = drive::tenant_drive_routes().split_for_parts();
        let drive = serde_json::to_value(&drive).expect("serialize drive");
        let mut limited = Vec::new();
        for item in drive["paths"].as_object().expect("paths object").values() {
            for op in item.as_object().into_iter().flat_map(|o| o.values()) {
                limited.push(op["operationId"].as_str().expect("operationId"));
            }
        }
        // 本文を読まない操作（GET の一覧・共同編集の状態など）を含めて拾えていること
        assert!(
            limited.contains(&"get_collab_state") && limited.contains(&"list_files"),
            "{limited:?}"
        );
        let missing: Vec<_> = limited
            .iter()
            .filter(|id| {
                !accepts_server_error(
                    &ops[**id]["responses"]["413"]["content"]["application/json"]["schema"],
                )
            })
            .collect();
        assert!(
            missing.is_empty(),
            "上限のレイヤーが効くのに ServerError の 413 を宣言していない: {missing:?}"
        );

        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/handlers");
        let mut found = Vec::new();
        let mut body_readers = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("read handlers dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let src = std::fs::read_to_string(path).expect("read");
            let mut rest = src.as_str();
            while let Some(at) = rest.find("pub async fn ") {
                let attr = &rest[rest[..at].rfind("#[utoipa::path(").unwrap_or(at)..at];
                let sig = &rest[at..];
                let sig = &sig[..sig.find("{\n").unwrap_or(sig.len())];
                let name = &sig["pub async fn ".len()..sig.find('(').expect("fn (")];
                // 属性の範囲は、直前の関数のものを拾わないよう前の関数の末尾以降に限る
                let attr = attr.rfind("\n}\n").map_or(attr, |end| &attr[end..]);
                let id = attr
                    .split_once("operation_id = \"")
                    .map_or(name, |(_, tail)| tail.split('"').next().expect("id"));
                if sig.contains("Valid<") {
                    found.push(id.to_string());
                }
                // 戻り値の `Json<…>` を拾わないよう、引数だけを見る
                let args = &sig[..sig.rfind(") ->").unwrap_or(sig.len())];
                let reads_body = [
                    "Json<",
                    "Form<",
                    "Multipart",
                    ": Bytes",
                    ": String,",
                    ": Request,",
                ]
                .iter()
                .any(|t| args.contains(t));
                if attr.contains("#[utoipa::path(") && reads_body {
                    body_readers.push(id.to_string());
                }
                rest = &rest[at + "pub async fn ".len()..];
            }
        }
        // 走査が壊れて何も拾わないと、以降の検査は素通りしてしまう
        assert!(found.len() > 50, "Valid の抽出を拾えていない: {found:?}");
        assert!(
            body_readers.len() > 80,
            "本文を読む抽出を拾えていない: {body_readers:?}"
        );
        let missing: Vec<_> = body_readers
            .iter()
            .filter(|id| {
                let op = ops
                    .get(id.as_str())
                    .unwrap_or_else(|| panic!("{id} が OpenAPI に無い"));
                !accepts_server_error(
                    &op["responses"]["413"]["content"]["application/json"]["schema"],
                )
            })
            .collect();
        assert!(
            missing.is_empty(),
            "本文を読むのに ServerError の 413 を宣言していない: {missing:?}"
        );

        let missing: Vec<_> = found
            .iter()
            .filter(|id| {
                let op = ops
                    .get(id.as_str())
                    .unwrap_or_else(|| panic!("{id} が OpenAPI に無い"));
                !accepts_server_error(
                    &op["responses"]["400"]["content"]["application/json"]["schema"],
                )
            })
            .collect();
        assert!(
            missing.is_empty(),
            "Valid で検証するのに ServerError の 400 を宣言していない: {missing:?}"
        );
    }

    /// `#[utoipa::path]` の path は nest 位置からの**相対**パス。`routes()` 側で
    /// `.nest("/drive", ...)` しているのに `path = "/v1/drive/share/{token}"` と絶対で書くと、
    /// `/v1/drive/v1/drive/share/{token}` に登録されて 404 になる（#277 / #678 で実発生）。
    ///
    /// `utoipa_axum::routes!` は同じ path から axum のルートも導出するので、
    /// これは生成ドキュメントだけでなく実際の登録先の検査でもある。
    ///
    /// 二度踏んだ型なので、エンドポイントごとの結合テストではなくここで機械的に止める。
    #[test]
    fn openapi_paths_are_mounted_once_under_v1() {
        let (_, openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(create_routes())
            .split_for_parts();
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");

        let paths: Vec<&String> = doc["paths"]
            .as_object()
            .expect("paths object")
            .keys()
            .collect();
        // 空の文書なら以降の検査は素通りしてしまうので、まず本当に登録されていることを見る
        assert!(!paths.is_empty(), "ルートが 1 つも登録されていません");

        // 二重連結は 2 つの形で出る。nest の鎖ごと書いた `/v1/drive/v1/drive/...` と、
        // 自分の nest 位置だけ書いた `/v1/drive/drive/...`。前者は /v1/ の回数、
        // 後者は隣接する同一セグメントで捕まる（正当な API に隣接重複は無い）
        let offenders: Vec<&&String> = paths
            .iter()
            .filter(|path| {
                if !path.starts_with("/v1/") || path.matches("/v1/").count() != 1 {
                    return true;
                }
                let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
                segments.windows(2).any(|pair| pair[0] == pair[1])
            })
            .collect();
        assert!(
            offenders.is_empty(),
            "prefix が二重連結されているか /v1 の外に出ています。\n\
             該当ハンドラーの #[utoipa::path] の path を nest 位置からの相対パスに直してください: {offenders:#?}"
        );
    }

    /// パスの `{…}` は OpenAPI では `in: path` の引数として宣言が必須。`params(...)` を
    /// 書き忘れると生成した型が `path?: never` になり、画面が `as never` で呼ぶことになる（TASK-770）。
    #[test]
    fn openapi_path_variables_are_declared_as_path_params() {
        let (_, openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(create_routes())
            .split_for_parts();
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");

        let mut missing = Vec::new();
        for (path, item) in doc["paths"].as_object().expect("paths object") {
            // セグメントの一部だけが変数（`/files/{id}.json` など）でも拾う
            let vars: Vec<&str> = path
                .split('{')
                .skip(1)
                .filter_map(|s| s.split_once('}').map(|(var, _)| var))
                .collect();
            for (method, op) in item.as_object().expect("path item") {
                let declared: Vec<&str> = op["parameters"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["in"] == "path")
                    .filter_map(|p| p["name"].as_str())
                    .collect();
                for var in &vars {
                    if !declared.contains(var) {
                        missing.push(format!("{method} {path}: {var}"));
                    }
                }
            }
        }
        assert!(
            missing.is_empty(),
            "パスの変数を params(...) で Path として宣言していない: {missing:#?}"
        );
    }
}
