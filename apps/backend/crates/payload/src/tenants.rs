use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use entity::tenant_members::TenantRole;
use entity::tenants;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TenantResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub display_id: String,
    pub name: String,
    pub description: String,
    #[schema(nullable)]
    pub icon_url: Option<String>,
    #[schema(nullable)]
    pub icon_emoji: Option<String>,
    #[schema(value_type = String, format = "uuid")]
    pub owner_id: Uuid,
    #[schema(nullable)]
    pub drive_quota_bytes: Option<i64>,
    pub require_2fa: bool,
}

impl TenantResponse {
    /// `owner_id` は `tenant_members` の `Owner` の行の利用者
    pub fn from_parts(model: tenants::Model, owner_id: Uuid) -> Self {
        Self {
            id: model.id,
            display_id: model.display_id,
            name: model.name,
            description: model.description,
            icon_url: model.icon_url,
            icon_emoji: model.icon_emoji,
            owner_id,
            drive_quota_bytes: model.drive_quota_bytes,
            require_2fa: model.require_2fa,
        }
    }
}

#[derive(Validate, Debug, Deserialize, ToSchema)]
pub struct CreateTenantRequest {
    #[validate(length(min = 1))]
    pub display_id: String,
    #[validate(length(min = 1, max = 255))]
    #[schema(max_length = 255)]
    pub name: String,
    #[serde(default)]
    #[validate(length(max = 10_000))]
    #[schema(max_length = 10_000)]
    pub description: String,
    #[serde(default)]
    #[validate(length(max = 700_000))]
    pub icon_url: String,
}

#[derive(Validate, Debug, Deserialize, ToSchema)]
pub struct UpdateTenantRequest {
    #[validate(length(min = 1, max = 255))]
    #[schema(max_length = 255)]
    pub name: Option<String>,
    #[validate(length(max = 10_000))]
    #[schema(max_length = 10_000)]
    pub description: Option<String>,
    /// data URL を受け付ける場合も DB 行と一覧レスポンスを膨らませない上限を設ける。
    #[validate(length(max = 700_000))]
    pub icon_url: Option<String>,
    /// 画像を持たないテナントのアイコン。projects.icon_emoji と同じ上限。
    #[validate(length(max = 8))]
    pub icon_emoji: Option<String>,
    /// 絵文字を外して未設定に戻す。`icon_emoji` より優先する
    #[serde(default)]
    pub clear_icon_emoji: bool,
}

/// テナントアイコンの multipart リクエスト。
#[derive(ToSchema)]
pub struct TenantIconUpload {
    #[schema(value_type = String, format = Binary)]
    pub file: Vec<u8>,
}

/// テナントとの関わり方（オーナー・メンバー・ゲスト）。テナント一覧では閲覧者の、プロフィールでは対象の利用者の関わり方を表す。
/// `TenantRole` と同じ流儀（PascalCase の文字列）で返す。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum TenantMembershipKind {
    /// `tenant_members` の `Owner` の行の本人
    Owner,
    /// `tenant_members` に `Owner` 以外の行がある（ロールの内訳は `TenantRole` が別途表す）
    Member,
    /// project-only の客分（`project_members` の明示指定だけで関わる）
    Guest,
}

/// `GET /v1/tenants` の要素のうち、テナントを指すのに要る項目だけ（CLI が読む）。
///
/// 応答の全体（`TenantListItemResponse`）で読むと、CLI が使わない項目の増減で止まる。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TenantRef {
    pub id: Uuid,
    pub display_id: String,
    #[serde(default)]
    pub name: String,
}

/// `GET /v1/tenants` 専用のレスポンス。テナントの欄に `membership` の印を加えたもの。
///
/// 客分（membership=Guest）のテナントは一覧に出る。客分に開く tenant-wide の口は
/// プロジェクト一覧・My Tasks（いずれも己の分に絞る）だけで、テナント取得などは
/// 開かないため、クライアントはこの印で開ける口を見分ける。
/// 取得・作成・更新は従来どおり `TenantResponse`。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TenantListItemResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub display_id: String,
    pub name: String,
    pub description: String,
    #[schema(nullable)]
    pub icon_url: Option<String>,
    #[schema(nullable)]
    pub icon_emoji: Option<String>,
    /// テナント設定の欄。客分（membership=Guest）には返さない（null）
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub owner_id: Option<Uuid>,
    /// テナント設定の欄。客分（membership=Guest）には返さない（null）
    #[schema(nullable)]
    pub drive_quota_bytes: Option<i64>,
    /// テナント設定の欄。客分（membership=Guest）には返さない（null）
    #[schema(nullable)]
    pub require_2fa: Option<bool>,
    /// この利用者から見た関わり方（Owner / Member / Guest）
    pub membership: TenantMembershipKind,
    /// membership=Member の時だけ、その member の role（Admin / Member / Viewer）。
    /// Owner と Guest では null。Admin 境界の口（メンバー管理・BOT の管理など）を GUI が
    /// 選択肢を作る段で見分けるための欄。
    #[schema(nullable)]
    pub member_role: Option<TenantRole>,
    /// テナントがプロジェクトの公開読み取りを許可しているか。オーナーにだけ返す
    #[serde(default)]
    #[schema(nullable)]
    pub allow_public_projects: Option<bool>,
}

impl TenantListItemResponse {
    pub fn from_parts(
        model: tenants::Model,
        owner_id: Option<Uuid>,
        membership: TenantMembershipKind,
        member_role: Option<TenantRole>,
    ) -> Self {
        // 客分にはテナント設定の欄を返さない（一覧の表示に要る display_id / name /
        // description / icon_url は残す）
        let is_guest = membership == TenantMembershipKind::Guest;
        // member_role は Member の印にだけ意味を持たせる（Owner/Guest では常に null）。
        let member_role = (membership == TenantMembershipKind::Member)
            .then_some(member_role)
            .flatten();
        Self {
            id: model.id,
            display_id: model.display_id,
            name: model.name,
            description: model.description,
            icon_url: model.icon_url,
            icon_emoji: model.icon_emoji,
            owner_id: owner_id.filter(|_| !is_guest),
            drive_quota_bytes: if is_guest {
                None
            } else {
                model.drive_quota_bytes
            },
            require_2fa: (!is_guest).then_some(model.require_2fa),
            membership,
            member_role,
            allow_public_projects: (membership == TenantMembershipKind::Owner)
                .then_some(model.allow_public_projects),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLI は `GET /v1/tenants` を `TenantRef` で読む。サーバーが返す全体の応答を読み戻せる。
    #[test]
    fn a_tenant_ref_reads_the_list_item_the_server_returns() {
        let item = TenantListItemResponse {
            id: Uuid::from_u128(1),
            display_id: "acme".into(),
            name: "Acme".into(),
            description: String::new(),
            icon_url: None,
            icon_emoji: None,
            owner_id: None,
            drive_quota_bytes: None,
            require_2fa: None,
            membership: TenantMembershipKind::Member,
            member_role: None,
            allow_public_projects: None,
        };

        let tenant: TenantRef =
            serde_json::from_value(serde_json::to_value(&item).unwrap()).unwrap();

        assert_eq!(tenant.id, item.id);
        assert_eq!(tenant.display_id, "acme");
        assert_eq!(tenant.name, "Acme");
    }

    #[test]
    fn a_tenant_ref_without_a_name_is_still_readable() {
        let tenant: TenantRef = serde_json::from_value(serde_json::json!({
            "id": Uuid::from_u128(1),
            "display_id": "acme",
        }))
        .unwrap();
        assert_eq!(tenant.name, "");
    }
}

/// テナントの公開許可の設定（`PUT /v1/tenants/{tenant_id}/public-projects`）。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TenantPublicProjects {
    pub allow_public_projects: bool,
}
