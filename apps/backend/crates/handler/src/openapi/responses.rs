//! OpenAPI 用の共通レスポンス型（ランタイムの `IntoResponse` とは別定義）。

#![allow(dead_code)]

use std::collections::BTreeMap;

use utoipa::openapi::{Content, Ref, RefOr, Response, ResponseBuilder};
use utoipa::{IntoResponses, PartialSchema, ToSchema};

use crate::error::ServerError;

#[derive(IntoResponses)]
pub enum SessionAuthErrors {
    #[response(status = 401, description = "ログインまたはセッションが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(status = 403, description = "この操作は許可されていません")]
    Forbidden(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum CredentialErrors {
    #[response(
        status = 401,
        description = "メールアドレスまたはパスワードが正しくありません"
    )]
    InvalidCredentials(#[to_schema] ServerError),
    #[response(
        status = 403,
        description = "メールアドレスの確認が済んでいないためログインできません"
    )]
    EmailNotVerified(#[to_schema] ServerError),
    #[response(
        status = 429,
        description = "試行が多すぎます。時間をおいて再度お試しください"
    )]
    TooManyRequests(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum RegisterErrors {
    // #26: メールアドレス列挙対策のため、既存メールアドレスでの登録も 409 ではなく
    // 未使用時と同一の 201 を返す（Conflict は意図的に定義しない）。
    #[response(
        status = 429,
        description = "同一メールアドレスへの登録リクエストが連続しています。時間をおいて再度お試しください"
    )]
    TooManyRequests(#[to_schema] ServerError),
    #[response(
        status = 503,
        description = "確認/通知メールの送信準備に失敗しました。時間をおいて再度お試しください"
    )]
    VerificationEmailUnavailable(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
/// 400 は text/plain と JSON の両方を返すので、`verify_email` の宣言に直接書く。
pub enum VerifyEmailErrors {
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum UnauthorizedErrors {
    #[response(status = 401, description = "ログインまたはセッションが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum PersonalTokenAuthErrors {
    #[response(
        status = 401,
        description = "有効なパーソナルアクセストークンを Bearer で指定してください"
    )]
    Unauthorized(#[to_schema] ServerError),
    #[response(
        status = 403,
        description = "認証は通りましたが拒否されました。凍結された利用者のトークンは account-suspended、2FA が未完了のセッションは forbidden を返します"
    )]
    Forbidden(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

/// Device Token 交換（`POST /v1/desktop/auth/token`）のエラー。
#[derive(IntoResponses)]
pub enum DesktopAuthTokenErrors {
    #[response(
        status = 401,
        description = "認可コードが無効・期限切れ・使用済み、または code_verifier が一致しません"
    )]
    Unauthorized(#[to_schema] ServerError),
    #[response(
        status = 429,
        description = "試行が多すぎます。時間をおいて再度お試しください"
    )]
    TooManyRequests(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
#[response(
    status = 500,
    description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
)]
pub struct InternalOnlyError(#[to_schema] ServerError);

#[derive(IntoResponses)]
#[response(
    status = 503,
    description = "GitHub App が未設定のため利用できません（`message` は `feature-disabled`、`Retry-After` なし）"
)]
pub struct GithubAppDisabled(#[to_schema] ServerError);

/// テナント作成専用のエラー。`display_id` の重複で 409 を返し得るため
/// `CrudErrors` から 404 を除き 409 を足した形状。
#[derive(IntoResponses)]
pub enum TenantCreateErrors {
    #[response(status = 401, description = "ログインまたはセッションが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(status = 403, description = "この操作は許可されていません")]
    Forbidden(#[to_schema] ServerError),
    #[response(status = 409, description = "指定した表示IDはすでに使用されています")]
    Conflict(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

/// `Valid` の検証に落ちた 400。axum-valid は検証エラーを text/plain の文字列で返す。
#[derive(IntoResponses)]
#[response(
    status = 400,
    description = "入力が検証の規則を満たしていません。本文は検証エラーのテキスト",
    content_type = "text/plain"
)]
pub struct InvalidInputError(String);

/// `Valid` の検証（text/plain）に加えて、service が `AppError` の 400（ServerError）も返す API 用。
/// derive の `IntoResponses` は 1 つの応答に content type を 1 つしか書けないので手で組む。
pub struct BadInputErrors;

impl IntoResponses for BadInputErrors {
    fn responses() -> BTreeMap<String, RefOr<Response>> {
        let response = ResponseBuilder::new()
            .description("入力が不正です。検証の失敗は検証エラーのテキスト、それ以外は ServerError")
            .content("text/plain", Content::new(Some(String::schema())))
            .content(
                "application/json",
                Content::new(Some(Ref::from_schema_name(ServerError::name()))),
            )
            .build();
        BTreeMap::from([("400".to_string(), response.into())])
    }
}

#[derive(IntoResponses)]
pub enum CrudErrors {
    #[response(status = 401, description = "ログインまたはセッションが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(status = 403, description = "この操作は許可されていません")]
    Forbidden(#[to_schema] ServerError),
    #[response(status = 404, description = "リソースが見つかりません")]
    NotFound(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum DriveFolderErrors {
    #[response(status = 401, description = "ログインまたはセッションが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(status = 403, description = "この操作は許可されていません")]
    Forbidden(#[to_schema] ServerError),
    #[response(status = 404, description = "リソースが見つかりません")]
    NotFound(#[to_schema] ServerError),
    #[response(
        status = 409,
        description = "フォルダ内にファイルまたはサブフォルダが存在します"
    )]
    Conflict(#[to_schema] ServerError),
    #[response(
        status = 422,
        description = "リクエストは受理できません（例: editor 権限は Phase 2 以降）"
    )]
    UnprocessableEntity(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum PublicShareErrors {
    #[response(status = 404, description = "共有リンクが見つかりません")]
    NotFound(#[to_schema] ServerError),
    #[response(status = 410, description = "共有リンクの有効期限が切れています")]
    Gone(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum OAuthErrors {
    #[response(status = 307, description = "リダイレクト")]
    Redirect,
    #[response(status = 400, description = "リクエストが不正です")]
    BadRequest(#[to_schema] ServerError),
    #[response(status = 401, description = "ログインまたはセッションが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(status = 403, description = "この操作は許可されていません")]
    Forbidden(#[to_schema] ServerError),
    #[response(status = 404, description = "リソースが見つかりません")]
    NotFound(#[to_schema] ServerError),
    #[response(status = 409, description = "競合（メール重複・連携済み等）")]
    Conflict(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum ResendVerificationErrors {
    #[response(
        status = 404,
        description = "入力されたメールアドレスのアカウントが見つかりませんでした"
    )]
    NotFound(#[to_schema] ServerError),
    #[response(
        status = 409,
        description = "このアカウントではメール認証はもう完了しています"
    )]
    Conflict(#[to_schema] ServerError),
    #[response(status = 429, description = "しばらくしてから再度お試しください")]
    TooManyRequests(#[to_schema] ServerError),
    #[response(
        status = 503,
        description = "認証メールの送信準備に失敗しました。しばらくしてから再送をお試しください"
    )]
    VerificationEmailUnavailable(#[to_schema] ServerError),
    #[response(
        status = 500,
        description = "サーバー側で問題が発生しました。時間をおいて再度お試しください"
    )]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum PasswordResetRequestErrors {
    #[response(
        status = 400,
        description = "メールアドレスの形が正しくありません。本文は検証エラーのテキスト",
        content_type = "text/plain"
    )]
    BadRequest(String),
    #[response(status = 429, description = "しばらくしてから再度お試しください")]
    TooManyRequests(#[to_schema] ServerError),
    #[response(status = 500, description = "サーバー側で問題が発生しました")]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum PasswordResetVerifyErrors {
    #[response(status = 404, description = "トークンが無効または期限切れです")]
    NotFound(#[to_schema] ServerError),
    #[response(status = 500, description = "サーバー側で問題が発生しました")]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
/// 400 は text/plain と JSON の両方を返すので、`password_reset_complete` の宣言に直接書く。
pub enum PasswordResetCompleteErrors {
    #[response(status = 500, description = "サーバー側で問題が発生しました")]
    Internal(#[to_schema] ServerError),
}

#[derive(IntoResponses)]
pub enum PasswordChangeErrors {
    #[response(status = 401, description = "ログインが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(
        status = 429,
        description = "試行が多すぎます。時間をおいて再度お試しください"
    )]
    TooManyRequests(#[to_schema] ServerError),
    #[response(status = 500, description = "サーバー側で問題が発生しました")]
    Internal(#[to_schema] ServerError),
}
