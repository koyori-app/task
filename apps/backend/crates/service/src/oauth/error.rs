//! OAuth の口が返すエラーと、その HTTP 応答。

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use thiserror::Error;
use tracing::{debug, warn};

use crate::auth::AuthError;
use crate::error::{ServerError, internal_server_error};

#[derive(Error, Debug)]
pub enum OAuthError {
    #[error("internal error")]
    Internal(#[from] anyhow::Error),
    #[error("provider not configured")]
    ProviderNotConfigured,
    #[error("invalid oauth state")]
    InvalidState,
    #[error("email conflict")]
    EmailConflict,
    #[error("username conflict")]
    UsernameConflict,
    #[error("connection already exists")]
    ConnectionExists,
    #[error("connection not found")]
    ConnectionNotFound,
    #[error("password already set")]
    PasswordAlreadySet,
    #[error("cannot remove last auth method")]
    LastAuthMethod,
    #[error("bad request")]
    BadRequest,
    #[error("unauthorized")]
    Unauthorized,
    #[error("account suspended")]
    AccountSuspended,
    #[error("security violation")]
    SecurityViolation,
    #[error("instance not allowed")]
    InstanceNotAllowed,
    #[error("registration disabled")]
    RegistrationDisabled,
    #[error("reauth identity mismatch")]
    ReauthMismatch,
    #[error("recent authentication required")]
    ReauthRequired,
}

impl From<sea_orm::DbErr> for OAuthError {
    fn from(err: sea_orm::DbErr) -> Self {
        OAuthError::Internal(err.into())
    }
}

impl From<AuthError> for OAuthError {
    fn from(err: AuthError) -> Self {
        match err {
            AuthError::Unauthorized => OAuthError::Unauthorized,
            AuthError::ReauthRequired => OAuthError::ReauthRequired,
            other => OAuthError::Internal(anyhow::anyhow!("{other}")),
        }
    }
}

impl IntoResponse for OAuthError {
    fn into_response(self) -> Response {
        match self {
            OAuthError::Internal(e) => {
                debug!("oauth error: {:#?}", e);
                internal_server_error().into_response()
            }
            OAuthError::ProviderNotConfigured => (
                StatusCode::NOT_FOUND,
                Json(ServerError {
                    message: "oauth-provider-not-configured".into(),
                }),
            )
                .into_response(),
            OAuthError::InvalidState => (
                StatusCode::BAD_REQUEST,
                Json(ServerError {
                    message: "invalid-oauth-state".into(),
                }),
            )
                .into_response(),
            OAuthError::EmailConflict => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "oauth-email-conflict".into(),
                }),
            )
                .into_response(),
            OAuthError::UsernameConflict => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "oauth-username-conflict".into(),
                }),
            )
                .into_response(),
            OAuthError::ConnectionExists => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "oauth-connection-exists".into(),
                }),
            )
                .into_response(),
            OAuthError::ConnectionNotFound => (
                StatusCode::NOT_FOUND,
                Json(ServerError {
                    message: "oauth-connection-not-found".into(),
                }),
            )
                .into_response(),
            OAuthError::PasswordAlreadySet => (
                StatusCode::CONFLICT,
                Json(ServerError {
                    message: "password-already-set".into(),
                }),
            )
                .into_response(),
            OAuthError::LastAuthMethod => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "oauth-last-auth-method".into(),
                }),
            )
                .into_response(),
            OAuthError::BadRequest => (
                StatusCode::BAD_REQUEST,
                Json(ServerError {
                    message: "bad-request".into(),
                }),
            )
                .into_response(),
            OAuthError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                Json(ServerError {
                    message: "unauthorized".into(),
                }),
            )
                .into_response(),
            OAuthError::AccountSuspended => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "account-suspended".into(),
                }),
            )
                .into_response(),
            OAuthError::InstanceNotAllowed => (
                StatusCode::BAD_REQUEST,
                Json(ServerError {
                    message: "oauth-instance-not-allowed".into(),
                }),
            )
                .into_response(),
            OAuthError::RegistrationDisabled => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "registration-disabled".into(),
                }),
            )
                .into_response(),
            OAuthError::ReauthMismatch => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "oauth-reauth-mismatch".into(),
                }),
            )
                .into_response(),
            OAuthError::ReauthRequired => (
                StatusCode::FORBIDDEN,
                Json(ServerError {
                    message: "reauth-required".into(),
                }),
            )
                .into_response(),
            OAuthError::SecurityViolation => {
                warn!("oauth security validation failed");
                (
                    StatusCode::BAD_REQUEST,
                    Json(ServerError {
                        message: "bad-request".into(),
                    }),
                )
                    .into_response()
            }
        }
    }
}
