//! OpenAPI コンポーネント登録。

pub mod responses;

use utoipa::openapi::header::HeaderBuilder;
use utoipa::openapi::info::{InfoBuilder, LicenseBuilder};
use utoipa::openapi::schema::AnyOfBuilder;
use utoipa::openapi::security::SecurityRequirement;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::openapi::tag::TagBuilder;
use utoipa::openapi::{Content, OpenApi, Ref, RefOr, ResponseBuilder};
use utoipa::{PartialSchema, ToSchema};

pub use crate::error::ServerError;
pub use responses::{
    BadInputErrors, CredentialErrors, CrudErrors, DesktopAuthTokenErrors, DriveFolderErrors,
    DriveFolderUpdateErrors, GithubAppDisabled, InternalOnlyError, InvalidInputError, OAuthErrors,
    PasswordChangeErrors, PasswordResetCompleteErrors, PasswordResetRequestErrors,
    PasswordResetVerifyErrors, PersonalTokenAuthErrors, PublicShareErrors, RegisterErrors,
    ResendVerificationErrors, SessionAuthErrors, TenantCreateErrors, UnauthorizedErrors,
    VerifyEmailErrors,
};

/// スキーマのうち、ハンドラだけでは OpenAPI に載らないものを登録する。
pub fn register_schemas(openapi: &mut OpenApi) {
    let components = openapi
        .components
        .get_or_insert_with(utoipa::openapi::Components::new);

    register_schema::<ServerError>(components);
    register_schema::<payload::auth_2fa::Login2faResponse>(components);
    // 移動の 409 の本文（`responses.rs` では入れ子の型を登録しない）
    register_schema::<payload::drive_folders::FolderMoveConflict>(components);
    register_schema::<payload::drive_folders::FolderMoveConflictKind>(components);
    register_schema::<payload::drive_folders::FolderMoveShares>(components);
    register_schema::<payload::drive_folders::FolderMoveShareFolder>(components);
    register_schema::<payload::auth_2fa::TotpSetupResponse>(components);
    register_schema::<payload::auth_2fa::VerifySetupResponse>(components);
    // 説明の付いた `OrUnknown` の欄（`payload::or_unknown::described_schema`）は中身の型を
    // 登録しない。ほかの欄に頼らず、ここで載せる
    register_schema::<entity::tenant_members::TenantRole>(components);
    register_schema::<payload::reviews::ReviewGate>(components);
    register_schema::<payload::tenants::TenantMembershipKind>(components);
    register_schema::<entity::forge_pull_request_roles::PullRequestRole>(components);
    register_schema::<entity::forge_pull_requests::PullRequestState>(components);
    register_schema::<entity::github_issue_links::IssueState>(components);
    register_schema::<entity::task_attachments::AttachmentSource>(components);
    register_security_schemes(components);
    register_tags(openapi);
    register_info(openapi);
    register_folder_move_conflict(openapi);
    register_input_rejection(openapi);
    register_public_reads(openapi);
}

/// 公開読み取りが成立しうる GET に、匿名（空の要件）と既存の bearerAuth の両方を
/// security として載せ、401・429（`Retry-After` 付き）の応答を宣言する。
fn register_public_reads(openapi: &mut OpenApi) {
    const PUBLIC_READ_OPERATIONS: &[&str] = &[
        "get_project",
        "list_statuses",
        "list_labels",
        "list_custom_fields",
        "list_milestones",
        "get_milestone",
        "list_sprints",
        "get_sprint",
        "list_tasks",
        "get_task",
        "list_relations",
        "list_assignees",
        "list_comments",
        "list_activities",
        "list_task_views",
        "search_tasks",
        "list_task_attachments",
        "get_task_forge",
        "list_reviews",
        "get_review_summary",
        "list_reviewed_pull_requests",
        "get_review",
        "list_review_findings",
        "get_file_content",
        "get_public_project",
        "get_public_task",
    ];
    let server_error = || Ref::from_schema_name(ServerError::name());
    for item in openapi.paths.paths.values_mut() {
        for op in [&mut item.get, &mut item.head].into_iter().flatten() {
            let Some(id) = op.operation_id.as_deref() else {
                continue;
            };
            if !PUBLIC_READ_OPERATIONS.contains(&id) {
                continue;
            }
            let anonymous = SecurityRequirement::default();
            let bearer = SecurityRequirement::new("bearerAuth", Vec::<String>::new());
            op.security = Some(vec![anonymous, bearer]);
            op.responses
                .responses
                .entry("401".to_string())
                .or_insert_with(|| {
                    ResponseBuilder::new()
                        .description("認証に失敗しました（無効・期限切れの資格情報を含む）")
                        .content("application/json", Content::new(Some(server_error())))
                        .build()
                        .into()
                });
            op.responses
                .responses
                .entry("429".to_string())
                .or_insert_with(|| {
                    ResponseBuilder::new()
                        .description("未認証の要求が多すぎます（接続元ごとに 60 秒 60 回）")
                        .header(
                            "Retry-After",
                            HeaderBuilder::new()
                                .description(Some("再試行できるまでの秒数"))
                                .schema(Some(utoipa::openapi::Object::with_type(
                                    utoipa::openapi::Type::Integer,
                                )))
                                .build(),
                        )
                        .content("application/json", Content::new(Some(server_error())))
                        .build()
                        .into()
                });
        }
    }
}

/// フォルダの移動（PATCH）の 409 は、本文が二通りある。共有があって断るとき（`FolderMoveConflict`。
/// `kind` を必ず持つ）と、プロジェクトルートの移動を断るとき（`ServerError`。`message` だけ）。
/// `FolderMoveConflict` だけを宣言すると、後者の本文が仕様に合わなくなる。400 の宣言と同じく、
/// `ServerError` との anyOf にする（`message` を持つ本文は両方に合うので oneOf にはしない）。
fn register_folder_move_conflict(openapi: &mut OpenApi) {
    let Some(item) = openapi
        .paths
        .paths
        .get_mut("/v1/tenants/{tenant_id}/drive/folders/{folder_id}")
    else {
        return;
    };
    let Some(RefOr::T(response)) = item
        .patch
        .as_mut()
        .and_then(|op| op.responses.responses.get_mut("409"))
    else {
        return;
    };
    let any_of = AnyOfBuilder::new()
        .item(Ref::from_schema_name(
            payload::drive_folders::FolderMoveConflict::name(),
        ))
        .item(Ref::from_schema_name(ServerError::name()));
    response.content.insert(
        "application/json".to_string(),
        RefOr::T(Content::new(Some(any_of))),
    );
}

/// 本文・パス・クエリを読む操作は、読めない入力に 400 を返す。拒否は
/// `middlewares::input_rejection` が ServerError に揃えるので、400 を個別に宣言していない
/// 操作にも同じ形で載せる（TASK-799）。個別の宣言があればその説明を残し、本文の形が無ければ
/// ServerError を足し、別の型（タスク一覧の `TaskQueryErrorResponse` など）なら ServerError との
/// anyOf にする。ServerError は `message` だけを要る欄にし、ほかの欄を拒まないので、`message` を
/// 持つ別の型の本文は両方に合う。oneOf（ちょうど 1 つに合う）にすると、その本文が仕様違反になる。
///
/// 本文を読む操作（`requestBody` がある操作と、413 を宣言した操作）は、上限を超えた本文に
/// ServerError の 413 を返す（TASK-805）。上限は本文を読む抽出器（`DefaultBodyLimit`。既定 2 MB）と、
/// `routes::limit_body` で掛けた `RequestBodyLimitLayer` で効く。後者は本文を読まない操作でも
/// Content-Length で返すので、`limit_body` がそのルートの全操作に 413 を宣言する。どちらも掛からない
/// 操作には効かないので、全操作には載せない。本文を `Bytes` で読む Webhook も 413 を宣言しているので、
/// 読めない本文の 400 も同じく載せる。
fn register_input_rejection(openapi: &mut OpenApi) {
    let server_error = || Ref::from_schema_name(ServerError::name());
    for (path, item) in openapi.paths.paths.iter_mut() {
        // パスの変数を `params(...)` に書いていない操作もある
        let has_path_vars = path.contains('{');
        let ops = [
            &mut item.get,
            &mut item.put,
            &mut item.post,
            &mut item.delete,
            &mut item.patch,
        ];
        for op in ops.into_iter().flatten() {
            let reads_body =
                op.request_body.is_some() || op.responses.responses.contains_key("413");
            if reads_body {
                let too_large = op
                    .responses
                    .responses
                    .entry("413".to_string())
                    .or_insert_with(|| {
                        ResponseBuilder::new()
                            .description("本文が上限を超えています")
                            .build()
                            .into()
                    });
                if let RefOr::T(too_large) = too_large {
                    too_large
                        .content
                        .entry("application/json".to_string())
                        .or_insert_with(|| RefOr::T(Content::new(Some(server_error()))));
                }
            }
            let reads_input = has_path_vars
                || reads_body
                || op.parameters.as_ref().is_some_and(|p| !p.is_empty());
            if !reads_input {
                continue;
            }
            let response = op
                .responses
                .responses
                .entry("400".to_string())
                .or_insert_with(|| {
                    ResponseBuilder::new()
                        .description(
                            "入力を読めません（本文が JSON として読めない、型の違い・必須の欄の欠落、\
                             パスやクエリの形の違いなど）",
                        )
                        .build()
                        .into()
                });
            let RefOr::T(response) = response else {
                continue;
            };
            match response.content.get_mut("application/json") {
                None => {
                    response.content.insert(
                        "application/json".to_string(),
                        RefOr::T(Content::new(Some(server_error()))),
                    );
                }
                Some(RefOr::T(content)) => {
                    if let Some(RefOr::Ref(other)) = &content.schema
                        && other.ref_location != server_error().ref_location
                    {
                        let any_of = AnyOfBuilder::new().item(other.clone()).item(server_error());
                        content.schema = Some(any_of.into());
                    }
                }
                Some(RefOr::Ref(_)) => {}
            }
        }
    }
}

/// API の info を task の値で埋める。
///
/// `OpenApiRouter::new()` は utoipa-axum の中で `#[derive(OpenApi)]` を作るので、そのままだと
/// info に utoipa-axum 自身の名・作者・版が入る（版は utoipa-axum を上げるたびに変わる）。
/// 版は handler の crate の版。名は画面と MCP が名乗る名に合わせる。連絡先は repo に定めが無いので入れない。
fn register_info(openapi: &mut OpenApi) {
    openapi.info = InfoBuilder::new()
        .title("task")
        .description(Some("task の HTTP API。"))
        .version(env!("CARGO_PKG_VERSION"))
        .license(Some(
            LicenseBuilder::new()
                .name("GNU Affero General Public License v3.0")
                .build(),
        ))
        .build();
}

/// Scalar のグループ表示順とタグ説明を定義する。
fn register_tags(openapi: &mut OpenApi) {
    openapi.tags = Some(vec![
        TagBuilder::new()
            .name("Auth")
            .description(Some("認証・セッション・パスキー管理"))
            .build(),
        TagBuilder::new()
            .name("Tenants")
            .description(Some("テナント管理"))
            .build(),
        TagBuilder::new()
            .name("Projects")
            .description(Some("プロジェクト管理"))
            .build(),
        TagBuilder::new()
            .name("Project Members")
            .description(Some("プロジェクトメンバー管理"))
            .build(),
        TagBuilder::new()
            .name("Labels")
            .description(Some("ラベル一覧"))
            .build(),
        TagBuilder::new()
            .name("Task Types")
            .description(Some("タスク種別の定義"))
            .build(),
        TagBuilder::new()
            .name("Custom Fields")
            .description(Some("プロジェクトカスタムフィールド定義"))
            .build(),
        TagBuilder::new()
            .name("Personal Tokens")
            .description(Some("パーソナルアクセストークン（PAT）管理"))
            .build(),
        TagBuilder::new()
            .name("OAuth Grants")
            .description(Some("MCP の OAuth の同意と、連携中のアプリの管理"))
            .build(),
        TagBuilder::new()
            .name("Drive Files")
            .description(Some("ドライブ — ファイル操作"))
            .build(),
        TagBuilder::new()
            .name("Drive Folders")
            .description(Some("ドライブ — フォルダ管理"))
            .build(),
        TagBuilder::new()
            .name("Drive Shares")
            .description(Some("ドライブ — フォルダ共有・公開リンク"))
            .build(),
        TagBuilder::new()
            .name("Admin Users")
            .description(Some("管理者 — ユーザー管理"))
            .build(),
        TagBuilder::new()
            .name("Admin Tenants")
            .description(Some("管理者 — テナント閲覧・削除"))
            .build(),
        TagBuilder::new()
            .name("Admin Audit Logs")
            .description(Some("管理者 — 監査ログ一覧"))
            .build(),
        TagBuilder::new()
            .name("Admin System Settings")
            .description(Some("管理者 — システム設定"))
            .build(),
        TagBuilder::new()
            .name("GitHub")
            .description(Some("GitHub App 連携・Webhook"))
            .build(),
        TagBuilder::new()
            .name("My Tasks")
            .description(Some("個人todo管理 — My Tasks ビュー・クイックキャプチャ"))
            .build(),
        TagBuilder::new()
            .name("Schedule")
            .description(Some(
                "期間に重なるタスク・スプリント・マイルストーン（カレンダー・タイムライン）",
            ))
            .build(),
        TagBuilder::new()
            .name("Notifications")
            .description(Some("in-app 通知・ウォッチャー・通知設定"))
            .build(),
        TagBuilder::new()
            .name("Desktop")
            .description(Some("Koyori Desktop の認証（Device Token）・端末管理"))
            .build(),
    ]);
}

/// PAT 等で利用する Bearer 認証スキーム（`Authorization: Bearer <token>`）。
fn register_security_schemes(components: &mut utoipa::openapi::Components) {
    components.security_schemes.insert(
        "bearerAuth".to_string(),
        SecurityScheme::Http(
            HttpBuilder::new()
                .scheme(HttpAuthScheme::Bearer)
                .bearer_format("PAT")
                .build(),
        )
        .into(),
    );
}

fn register_schema<T>(components: &mut utoipa::openapi::Components)
where
    T: ToSchema + PartialSchema,
{
    let name = T::name().into_owned();
    components.schemas.entry(name).or_insert_with(T::schema);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use payload::or_unknown::OR_UNKNOWN_EXTENSION;
    use serde_json::Value;
    use utoipa_axum::router::OpenApiRouter;

    /// 応答の列挙欄のうち `OrUnknown` で包まないもの（スキーマ名, 欄名）。
    ///
    /// 種別のタグを除き、DTO が `Deserialize` を持たず、CLI が読めない（CLI は payload の型で読む）。
    /// 画面はサーバーと同時に配るので、知らない値を受けることがない。
    /// DTO に `Deserialize` を付けたら、ここから外して欄を `OrUnknown` で包む。
    ///
    /// 種別のタグ（`ActivityEvent.event_type` と `NotificationEvent.notification_type`）は例外で、
    /// 実行時の型（`RawActivity` / `RawNotification`）が文字列のまま持つので、知らない値でも
    /// 落ちない。`RawNotification` は CLI も読む。
    const UNWRAPPED_RESPONSE_ENUMS: &[(&str, &str)] = &[
        ("ActivityEvent", "event_type"),
        ("CreatePersonalTokenResponse", "scopes"),
        ("DriveFolderShareResponse", "permission"),
        ("ExplicitProjectAce", "role"),
        ("InvitationPreviewResponse", "role"),
        ("NotificationEvent", "notification_type"),
        ("PersonalTokenResponse", "scopes"),
        ("ProjectCustomFieldResponse", "field_type"),
        ("ReceivedTenantInvitationResponse", "role"),
        ("TenantInvitationResponse", "role"),
        ("TenantListItemResponse", "member_role"),
        ("TenantListItemResponse", "membership"),
        ("TenantMemberResponse", "role"),
    ];

    /// `$ref` を、`$ref` でないスキーマに着くまで辿る（別名の別名も辿る）。
    ///
    /// 返すのは最後に辿った先の名前（辿らなければ `None`）と中身、途中も含めてどこかに
    /// 目印があったか。`$ref` だけの循環は、同じ名前に戻ったところで止める。
    fn resolve<'a>(doc: &'a Value, schema: &'a Value) -> (Option<&'a str>, &'a Value, bool) {
        let mut chain = BTreeSet::new();
        let (mut name, mut current) = (None, schema);
        let mut marked = false;
        loop {
            marked |= current.get(OR_UNKNOWN_EXTENSION).is_some();
            let Some(reference) = current.get("$ref").and_then(Value::as_str) else {
                break;
            };
            let next = reference
                .strip_prefix("#/components/schemas/")
                .unwrap_or_else(|| panic!("components 以外を指す $ref: {reference}"));
            if !chain.insert(next) {
                break;
            }
            current = &doc["components"]["schemas"][next];
            assert!(
                !current.is_null(),
                "未登録のスキーマを指す $ref: {reference}"
            );
            name = Some(next);
        }
        (name, current, marked)
    }

    fn children(schema: &Value) -> impl Iterator<Item = &Value> {
        let composed = ["allOf", "oneOf", "anyOf"]
            .into_iter()
            .filter_map(|key| schema.get(key).and_then(Value::as_array))
            .flatten();
        let nested = ["items", "additionalProperties"]
            .into_iter()
            .filter_map(|key| schema.get(key))
            .filter(|child| child.is_object());
        composed.chain(nested)
    }

    /// 目印を通らずに string の列挙へ届くか。オブジェクトの中は別のスキーマとして歩くので入らない。
    /// `visited` は辿った名前付きスキーマ。再帰する型で同じスキーマへ戻ったら打ち切る。
    fn reaches_bare_enum<'a>(
        doc: &'a Value,
        schema: &'a Value,
        visited: &mut BTreeSet<&'a str>,
    ) -> bool {
        let (name, schema, marked) = resolve(doc, schema);
        if marked || name.is_some_and(|name| !visited.insert(name)) {
            return false;
        }
        let is_string = match &schema["type"] {
            Value::String(ty) => ty == "string",
            Value::Array(types) => types.iter().any(|ty| ty == "string"),
            _ => false,
        };
        if schema.get("enum").is_some() && is_string {
            return true;
        }
        schema.get("properties").is_none()
            && children(schema).any(|child| reaches_bare_enum(doc, child, visited))
    }

    /// 応答から辿れるスキーマを歩き、素の列挙を型に持つ欄を `スキーマ名.欄名` で集める。
    fn collect_bare_enum_fields<'a>(
        doc: &'a Value,
        schema: &'a Value,
        owner: &str,
        seen: &mut BTreeSet<&'a str>,
        found: &mut BTreeSet<String>,
    ) {
        let (name, schema, _) = resolve(doc, schema);
        if let Some(name) = name
            && !seen.insert(name)
        {
            return;
        }
        let owner = name.unwrap_or(owner).to_string();
        for (field, property) in schema
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
        {
            if reaches_bare_enum(doc, property, &mut BTreeSet::new()) {
                found.insert(format!("{owner}.{field}"));
            }
            collect_bare_enum_fields(doc, property, &owner, seen, found);
        }
        for child in children(schema) {
            collect_bare_enum_fields(doc, child, &owner, seen, found);
        }
    }

    fn bare_enum_response_fields(doc: &Value) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut found = BTreeSet::new();
        for (path, item) in doc["paths"].as_object().expect("paths object") {
            for (method, operation) in item.as_object().expect("path item object") {
                for (status, response) in operation
                    .get("responses")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    for media in response
                        .get("content")
                        .and_then(Value::as_object)
                        .into_iter()
                        .flat_map(|content| content.values())
                    {
                        if let Some(schema) = media.get("schema") {
                            let owner = format!("{} {path} {status}", method.to_uppercase());
                            collect_bare_enum_fields(doc, schema, &owner, &mut seen, &mut found);
                        }
                    }
                }
            }
        }
        found
    }

    /// info は task の値で埋まり、版は handler の版と一致する（utoipa-axum の値を漏らさない）。
    #[test]
    fn info_carries_tasks_own_name_and_version() {
        let (_, mut openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(crate::routes::create_routes())
            .split_for_parts();
        super::register_schemas(&mut openapi);

        assert_eq!(openapi.info.title, "task");
        assert_eq!(openapi.info.version, env!("CARGO_PKG_VERSION"));
        assert!(
            openapi.info.contact.is_none(),
            "info.contact に utoipa-axum の作者が残っています: {:?}",
            openapi.info.contact.as_ref().map(|c| &c.name)
        );
    }

    /// フォルダの移動の 409 は、共有の衝突（`FolderMoveConflict`）とプロジェクトルートの移動
    /// （`ServerError`）の両方の本文を受ける。公開共有の二つの API は、共有の作成者が入れなく
    /// なったときの 403 を宣言する。
    #[test]
    fn folder_move_conflict_and_public_share_forbidden_are_declared() {
        let (_, mut openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(crate::routes::create_routes())
            .split_for_parts();
        super::register_schemas(&mut openapi);
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");

        let schema = &doc["paths"]["/v1/tenants/{tenant_id}/drive/folders/{folder_id}"]["patch"]["responses"]
            ["409"]["content"]["application/json"]["schema"];
        let refs: BTreeSet<&str> = schema["anyOf"]
            .as_array()
            .unwrap_or_else(|| panic!("409 が anyOf でない: {schema}"))
            .iter()
            .filter_map(|item| item["$ref"].as_str())
            .collect();
        assert_eq!(
            refs,
            BTreeSet::from([
                "#/components/schemas/FolderMoveConflict",
                "#/components/schemas/ServerError",
            ])
        );
        assert!(doc["components"]["schemas"]["FolderMoveConflict"].is_object());

        for path in ["/v1/drive/share/{token}", "/v1/drive/share/{token}/files"] {
            assert!(
                doc["paths"][path]["get"]["responses"]["403"].is_object(),
                "{path} に 403 が無い"
            );
        }
    }

    /// 応答の列挙欄は `OrUnknown<T>` で受ける。素の列挙だと、サーバーが値を足したとき
    /// 配布済みの CLI が応答を丸ごと読めなくなる。リクエスト本文は歩かない（CLI が送る側）。
    #[test]
    fn response_enum_fields_are_wrapped_in_or_unknown() {
        let (_, mut openapi) = OpenApiRouter::<crate::AppState>::new()
            .merge(crate::routes::create_routes())
            .split_for_parts();
        super::register_schemas(&mut openapi);
        let doc = serde_json::to_value(&openapi).expect("serialize openapi");

        let found = bare_enum_response_fields(&doc);
        let allowed: BTreeSet<String> = UNWRAPPED_RESPONSE_ENUMS
            .iter()
            .map(|(schema, field)| format!("{schema}.{field}"))
            .collect();

        let unwrapped: Vec<&String> = found.difference(&allowed).collect();
        assert!(
            unwrapped.is_empty(),
            "応答の列挙欄が素の列挙型です。CLI が読む DTO の欄は `payload::or_unknown::OrUnknown<T>` で包み、\
             `#[schema(inline)]` を付けてください（CLI が読まない DTO なら UNWRAPPED_RESPONSE_ENUMS に足す）: {unwrapped:#?}"
        );
        let stale: Vec<&String> = allowed.difference(&found).collect();
        assert!(
            stale.is_empty(),
            "UNWRAPPED_RESPONSE_ENUMS に、もう素の列挙欄でない項目があります。外してください: {stale:#?}"
        );
    }
}
