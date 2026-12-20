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
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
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
            "github_callback",
            "import_forgejo_issues",
            "import_github_issues",
            "import_gitlab_issues",
            "import_labels",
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
            "update_notification_settings",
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

        // `Valid` と `Query` の拒否は text/plain の文字列で、`AppError` の 400 だけが JSON の ServerError。
        // 検証の経路しか無い操作に JSON を、service の 400 もある操作に text だけを宣言しない
        let text_only = std::collections::BTreeSet::from(["create_tenant", "update_tenant"]);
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
                let want: &[&str] = if text_only.contains(id) {
                    &["text/plain"]
                } else {
                    &["application/json", "text/plain"]
                };
                assert_eq!(types, want, "{id} の 400 の content type");
                assert_eq!(content["text/plain"]["schema"]["type"], "string", "{id}");
                if let Some(json) = content.get("application/json") {
                    assert_eq!(
                        json["schema"]["$ref"], "#/components/schemas/ServerError",
                        "{id}"
                    );
                }
            }
        }
    }

    /// `Valid<…>` で本文・クエリを検証するハンドラーは、検証に落ちると axum-valid が
    /// text/plain の 400 を返す。ハンドラーのソースから `Valid` の抽出を拾い、その操作が
    /// text/plain の 400 を宣言していることを確かめる（TASK-798）。一覧を手で保たない
    #[test]
    fn valid_extractors_declare_400() {
        // 検証の規則が 1 つも無い型（`Valid` が落ちない）の操作。text/plain の 400 を宣言しない。
        // 型に `#[validate]` を足したら、400 を宣言してここから外す（このテストは足し忘れを拾わない）
        let ruleless = std::collections::BTreeSet::from([
            "add_member",
            "add_project_member",
            "attach_task_file",
            "revoke_all_personal_tokens",
            "set_tenant_require_2fa",
            "update_project_member",
            "update_user",
        ]);

        let (_, openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(create_routes())
            .split_for_parts();
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");
        let mut ops = std::collections::BTreeMap::new();
        for item in doc["paths"].as_object().expect("paths object").values() {
            for op in item.as_object().into_iter().flat_map(|o| o.values()) {
                if let Some(id) = op["operationId"].as_str() {
                    ops.insert(id.to_string(), op.clone());
                }
            }
        }

        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/handlers");
        let mut found = Vec::new();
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
                if sig.contains("Valid<") {
                    let id = attr
                        .split_once("operation_id = \"")
                        .map_or(name, |(_, tail)| tail.split('"').next().expect("id"));
                    found.push(id.to_string());
                }
                rest = &rest[at + "pub async fn ".len()..];
            }
        }
        // 走査が壊れて何も拾わないと、以降の検査は素通りしてしまう
        assert!(found.len() > 50, "Valid の抽出を拾えていない: {found:?}");

        let mut missing = Vec::new();
        for id in &found {
            let op = ops
                .get(id)
                .unwrap_or_else(|| panic!("{id} が OpenAPI に無い"));
            let text = &op["responses"]["400"]["content"]["text/plain"];
            if ruleless.contains(id.as_str()) {
                assert!(
                    text.is_null(),
                    "{id} は検証の規則が無いのに text/plain の 400 を宣言している"
                );
            } else if text["schema"]["type"] != "string" {
                missing.push(id);
            }
        }
        assert!(
            missing.is_empty(),
            "Valid で検証するのに text/plain の 400 を宣言していない: {missing:?}"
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
}
