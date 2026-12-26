//! OpenAPI 用の共通レスポンス型（ランタイムの `IntoResponse` とは別定義）。

#![allow(dead_code)]

use utoipa::IntoResponses;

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
/// 400 の理由はこの API に固有なので、`verify_email` の宣言に直接書く。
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

/// `Valid` の検証に落ちた 400。拒否は `middlewares::input_rejection` が ServerError に揃える。
#[derive(IntoResponses)]
#[response(status = 400, description = "入力が検証の規則を満たしていません")]
pub struct InvalidInputError(#[to_schema] ServerError);

/// `Valid` の検証に加えて、service も `AppError` の 400 を返す API 用。
#[derive(IntoResponses)]
#[response(
    status = 400,
    description = "入力が不正です（検証の規則を満たさない、または内容が受け付けられない）"
)]
pub struct BadInputErrors(#[to_schema] ServerError);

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
pub enum DriveFolderUpdateErrors {
    #[response(status = 401, description = "ログインまたはセッションが必要です")]
    Unauthorized(#[to_schema] ServerError),
    #[response(status = 403, description = "この操作は許可されていません")]
    Forbidden(#[to_schema] ServerError),
    #[response(status = 404, description = "リソースが見つかりません")]
    NotFound(#[to_schema] ServerError),
    #[response(
        status = 409,
        description = "移動でプロジェクトが変わり、フォルダか配下に共有がある（本文の `kind` に種類、数と置き場。動かす側は `revoke_shares: true` で共有を消して移し、移し先は `accept_destination_shares: true` で共有を消さずに移せる）、またはプロジェクトルートの移動"
    )]
    Conflict(#[to_schema] payload::drive_folders::FolderMoveConflict),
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
    #[response(
        status = 403,
        description = "共有の作成者が、そのフォルダのプロジェクトに入れなくなっています"
    )]
    Forbidden(#[to_schema] ServerError),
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
    // #26: メールアドレス列挙対策のため、未登録・確認済み・BOT・停止中でも同一の 200 を返す
    // （NotFound 404 と Conflict 409 は意図的に定義しない）。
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
    #[response(status = 400, description = "メールアドレスの形が正しくありません")]
    BadRequest(#[to_schema] ServerError),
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
/// 400 の理由はこの API に固有なので、`password_reset_complete` の宣言に直接書く。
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
