use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;

use crate::or_unknown::OrUnknown;
use entity::drive_folders;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use validator::Validate;

/// フォルダ一覧の絞り込み。すべて省略するとテナントの全フォルダを返す。
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListFoldersQuery {
    /// そのプロジェクトのフォルダだけ。プロジェクトへのアクセス権が必要（無ければ 403）
    pub project_id: Option<Uuid>,
    /// そのフォルダの直下だけ。省略時は全階層
    pub parent_id: Option<Uuid>,
    /// `true` でルート（親なし）だけ。`parent_id` との同時指定は 400。
    /// `project_id` と組み合わせるとプロジェクトのルートフォルダが 1 件返る
    #[serde(default)]
    pub root_only: bool,
}

#[derive(Validate, Debug, Deserialize, ToSchema)]
pub struct CreateFolderRequest {
    #[validate(length(min = 1))]
    pub name: String,
    #[schema(value_type = String, format = "uuid", nullable)]
    pub parent_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateFolderRequest {
    pub name: Option<String>,
    /// `null` でルートへ移動。フィールド省略時は変更なし。
    #[serde(default, deserialize_with = "crate::nullable::deserialize_some")]
    #[schema(value_type = String, format = "uuid", nullable)]
    pub parent_id: Option<Option<Uuid>>,
    /// `true` で、移動でプロジェクトが変わるとき、フォルダと配下の共有（利用者指定・公開リンク）を
    /// 消してから移す。省略（`false`）で、共有があれば `409`（`FolderMoveConflict`）で断る。
    #[serde(default)]
    pub revoke_shares: bool,
    /// `true` で、移し先のフォルダかその祖先に共有があるとき、共有は消さずに移す（移した物が
    /// その共有から見えるようになる）。省略（`false`）で、共有があれば `409`（`FolderMoveConflict`）
    /// で断る。`revoke_shares` とは別の同意で、両方に当たるときは両方が要る。
    #[serde(default)]
    pub accept_destination_shares: bool,
}

/// 移動で消えることになる共有の、フォルダごとの数。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FolderMoveShareFolder {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    /// 利用者指定の共有の数
    pub user_count: u64,
    /// 公開リンクの数
    pub public_link_count: u64,
}

/// 移動で消えることになる共有。宛先の利用者やリンクのトークンは載せない（数と置き場だけ）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FolderMoveShares {
    pub user_count: u64,
    pub public_link_count: u64,
    pub folders: Vec<FolderMoveShareFolder>,
}

/// 移動が、どの共有のために断られたか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FolderMoveConflictKind {
    /// 動かすフォルダか配下についた共有。`revoke_shares: true` で、消して移す
    SourceShares,
    /// 移し先のフォルダかその祖先についた共有。`accept_destination_shares: true` で、
    /// 共有は消さずに移す（移した物がその共有から見えるようになる）
    DestinationShares,
    /// 両方。両方の旗が要る
    Both,
}

/// `PATCH` の移動が、共有があるために断られたときの `409` の本文。
///
/// まだ同意を得ていない種類の共有だけを載せる（同意の済んだ側は載せない）。
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FolderMoveConflict {
    /// `folder-has-shares`
    #[schema(example = "folder-has-shares")]
    pub message: String,
    #[schema(inline)]
    pub kind: OrUnknown<FolderMoveConflictKind>,
    /// 動かすフォルダと配下の共有（`kind` が `source_shares` か `both` のとき）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_shares: Option<FolderMoveShares>,
    /// 移し先のフォルダとその祖先の共有（`kind` が `destination_shares` か `both` のとき）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_shares: Option<FolderMoveShares>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateShareRequest {
    /// `user` or `public_link`
    #[serde(rename = "type")]
    pub share_type: String,
    #[schema(value_type = String, format = "uuid", nullable)]
    pub user_id: Option<Uuid>,
    pub permission: String,
    #[schema(value_type = String, format = "date-time", nullable)]
    pub expires_at: Option<sea_orm::prelude::DateTimeWithTimeZone>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DriveFolderResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub parent_id: Option<Uuid>,
    #[schema(value_type = String, format = "uuid")]
    pub tenant_id: Uuid,
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub project_id: Option<Uuid>,
    #[schema(value_type = String, format = "uuid")]
    pub created_by: Uuid,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
}

impl From<drive_folders::Model> for DriveFolderResponse {
    fn from(model: drive_folders::Model) -> Self {
        Self {
            id: model.id,
            name: model.name,
            parent_id: model.parent_id,
            tenant_id: model.tenant_id,
            project_id: model.project_id,
            created_by: model.created_by,
            created_at: model.created_at.with_timezone(&Utc),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicFolderResponse {
    pub name: String,
    pub created_by_name: String,
    pub file_count: u64,
}
