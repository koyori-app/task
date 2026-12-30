use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::{Validate, ValidationError};

use crate::or_unknown::OrUnknown;
use crate::tenant_members::OrgProfile;
use crate::tenants::TenantMembershipKind;
use entity::users::AccountKind;

/// Public user profile — excludes password_hash, sessions_revoked_at, and other secrets.
#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct UserResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "username")]
    pub username: String,
    #[serde(default = "default_account_kind")]
    #[schema(inline, required = false)]
    pub account_kind: OrUnknown<AccountKind>,
    #[schema(nullable)]
    pub bio: Option<String>,
    #[schema(nullable)]
    pub avatar_url: Option<String>,
    #[schema(value_type = String, format = "email")]
    pub email: String,
    pub email_verified: bool,
    pub is_admin: bool,
    pub is_suspended: bool,
    pub totp_enabled: bool,
    /// パスワードでサインインできるか。ハッシュを出さずに認証方法の表示を出し分けるために返す。
    pub has_password: bool,
    /// 開発者モード。有効なとき、画面のメニューに ID のコピーを出す。
    #[serde(default)]
    #[schema(required = false)]
    pub developer_mode: bool,
    /// レビューがマージ可のとき、本人名義で自動承認する（再承認も含む）。
    #[serde(default = "default_true")]
    #[schema(required = false)]
    pub review_auto_approve: bool,
    /// 未解決の High / Medium があるとき、本人名義で自動で変更を要求し、承認を取り消す。
    #[serde(default = "default_true")]
    #[schema(required = false)]
    pub review_auto_request_changes: bool,
}

/// 他リソースのレスポンスに埋め込む軽量なユーザー情報
#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct UserSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub username: String,
    #[serde(default = "default_account_kind")]
    #[schema(inline, required = false)]
    pub account_kind: OrUnknown<AccountKind>,
    #[schema(nullable)]
    pub avatar_url: Option<String>,
}

/// 他の利用者に見せるプロフィール。`UserResponse` からメール等の本人向け項目を落としたもの
#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct UserProfileResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub username: String,
    #[serde(default = "default_account_kind")]
    #[schema(inline, required = false)]
    pub account_kind: OrUnknown<AccountKind>,
    #[schema(nullable)]
    pub bio: Option<String>,
    #[schema(nullable)]
    pub avatar_url: Option<String>,
    /// このテナントでの部署。未設定・客分では null
    #[schema(nullable)]
    pub department: Option<String>,
    /// このテナントでの役職。未設定・客分では null
    #[schema(nullable)]
    pub position: Option<String>,
    /// このテナントでのチーム。未設定・客分では null
    #[schema(nullable)]
    pub team: Option<String>,
    /// このテナントとの関わり方。オーナー・メンバー・客分（Guest）
    #[schema(schema_with = membership_schema)]
    pub membership: OrUnknown<TenantMembershipKind>,
}

impl UserProfileResponse {
    pub fn from_parts(
        user: entity::users::Model,
        org: OrgProfile,
        membership: TenantMembershipKind,
    ) -> Self {
        Self {
            id: user.id,
            username: user.username,
            account_kind: user.account_kind.into(),
            bio: user.bio,
            avatar_url: user.avatar_url,
            department: org.department,
            position: org.position,
            team: org.team,
            membership: membership.into(),
        }
    }
}

impl From<entity::users::Model> for UserSummary {
    fn from(model: entity::users::Model) -> Self {
        Self {
            id: model.id,
            username: model.username,
            account_kind: model.account_kind.into(),
            avatar_url: model.avatar_url,
        }
    }
}

impl From<entity::users::Model> for UserResponse {
    fn from(model: entity::users::Model) -> Self {
        Self {
            id: model.id,
            username: model.username,
            account_kind: model.account_kind.into(),
            bio: model.bio,
            avatar_url: model.avatar_url,
            email: model.email,
            email_verified: model.email_verified,
            is_admin: model.is_admin,
            is_suspended: model.is_suspended,
            totp_enabled: model.totp_enabled,
            has_password: model.password_hash.is_some(),
            developer_mode: model.developer_mode,
            review_auto_approve: model.review_auto_approve,
            review_auto_request_changes: model.review_auto_request_changes,
        }
    }
}

/// `<img src>` に流し込む URL の上限（文字数）
pub(crate) const IMAGE_URL_MAX_LEN: u64 = 2048;

/// `<img src>` に流し込む URL は HTTPS だけ通す。
pub(crate) fn validate_https_url(value: &str) -> Result<(), ValidationError> {
    let lowered = value.to_ascii_lowercase();
    if lowered.starts_with("https://") {
        Ok(())
    } else {
        Err(ValidationError::new("https_url_scheme"))
    }
}

fn validate_profile_update(value: &UpdateProfileRequest) -> Result<(), ValidationError> {
    if value.clear_avatar_url && value.avatar_url.is_some() {
        Err(ValidationError::new("avatar_url_conflict"))
    } else {
        Ok(())
    }
}

/// ログイン中ユーザーが自分で編集できる項目。
///
/// 省略したフィールドは変更しない。`avatar_url` を空にするときは、空文字が URL 検証を
/// 通らないため、既存の PATCH（`UpdateTaskRequest`）と同じく `clear_*` フラグで指定する。
/// `bio` は空文字が有効な値なのでフラグを持たない。
#[derive(Debug, Deserialize, ToSchema, Validate)]
#[validate(schema(function = "validate_profile_update"))]
pub struct UpdateProfileRequest {
    #[schema(value_type = Option<String>, format = "username")]
    #[validate(length(min = 3, max = 255))]
    pub username: Option<String>,
    #[validate(length(max = 1000))]
    pub bio: Option<String>,
    #[validate(length(max = IMAGE_URL_MAX_LEN), custom(function = "validate_https_url"))]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub clear_avatar_url: bool,
    /// 開発者モード。省略したら変更しない。
    pub developer_mode: Option<bool>,
    /// 自動承認。省略したら変更しない。
    pub review_auto_approve: Option<bool>,
    /// 自動の変更要求。省略したら変更しない。
    pub review_auto_request_changes: Option<bool>,
}

/// `membership` の欄のスキーマ（説明は欄の doc と同じ文）。[`crate::or_unknown::described_schema`] を見よ。
fn membership_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    crate::or_unknown::described_schema::<TenantMembershipKind>(
        "このテナントとの関わり方。オーナー・メンバー・客分（Guest）",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(avatar_url: Option<&str>, clear_avatar_url: bool) -> UpdateProfileRequest {
        UpdateProfileRequest {
            username: None,
            bio: None,
            avatar_url: avatar_url.map(str::to_owned),
            clear_avatar_url,
            developer_mode: None,
            review_auto_approve: None,
            review_auto_request_changes: None,
        }
    }

    #[test]
    fn user_response_without_developer_mode_reads_as_false() {
        let json = serde_json::json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "username": "alice",
            "bio": null,
            "avatar_url": null,
            "email": "alice@example.com",
            "email_verified": true,
            "is_admin": false,
            "is_suspended": false,
            "totp_enabled": false,
            "has_password": true,
        });
        let user: UserResponse = serde_json::from_value(json).unwrap();
        assert!(!user.developer_mode);
        assert!(
            user.review_auto_approve,
            "旧応答では自動承認を有効として読む"
        );
        assert!(
            user.review_auto_request_changes,
            "旧応答では自動の変更要求を有効として読む"
        );
    }

    #[test]
    fn profile_avatar_url_requires_https() {
        assert!(
            request(Some("https://example.com/a.png"), false)
                .validate()
                .is_ok()
        );
        assert!(
            request(Some("http://example.com/a.png"), false)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn profile_avatar_url_cannot_be_set_and_cleared_together() {
        assert!(
            request(Some("https://example.com/a.png"), true)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn profile_lengths_are_counted_in_unicode_code_points() {
        let mut payload = request(None, false);
        payload.username = Some("😀😀".to_string());
        assert!(payload.validate().is_err());

        payload.username = Some("😀😀😀".to_string());
        payload.bio = Some("😀".repeat(1000));
        assert!(payload.validate().is_ok());
    }
}

/// 種別を返さない旧 API の利用者は人として読む。
pub(crate) fn default_account_kind() -> OrUnknown<AccountKind> {
    AccountKind::Human.into()
}

/// レビューの設定を返さない旧 API の利用者は、既定どおり両方有効として読む。
fn default_true() -> bool {
    true
}

#[cfg(test)]
mod legacy_kind_tests {
    use entity::users::AccountKind;

    #[test]
    fn legacy_user_summary_defaults_to_human() {
        let user: super::UserSummary = serde_json::from_value(serde_json::json!({
            "id": sea_orm::prelude::Uuid::new_v4(), "username": "legacy", "avatar_url": null
        }))
        .expect("legacy user summary");
        assert_eq!(user.account_kind, AccountKind::Human);
    }
}
