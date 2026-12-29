//! ドキュメントの共同編集の DTO（docs/dev/design/document-collab.md）。
//! バイト列（Yjs の状態・更新・awareness）は base64（標準、パディングあり）で運ぶ。

use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::drive_files::DriveFileResponse;

/// flush の Markdown が 1 MiB を超えて本文に書けないときの 413 の message。
/// クォータの超過（`content-too-large`）と分ける
pub const DOCUMENT_TOO_LARGE: &str = "document-too-large";

/// 共同編集の状態。`state` は「状態 + まだ畳んでいない更新」を 1 つに合わせた Yjs の更新
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CollabStateResponse {
    #[schema(value_type = String, format = "uuid")]
    pub epoch: Uuid,
    /// エディタのノード定義の版
    pub schema: i32,
    /// Yjs の更新（base64）
    pub state: String,
    /// 受け付けた最後の更新の番号
    pub seq: i64,
    /// ファイル本文へ書いた最後の番号
    pub flushed_seq: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollabOpenResponse {
    /// 状態がまだ無ければ `null`（本文から作って `POST .../collab` で出す）
    pub collab: Option<CollabStateResponse>,
    pub file: DriveFileResponse,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollabInitRequest {
    /// 本文から作った Yjs の更新（base64）
    pub state: String,
    pub schema: i32,
    /// 変換の元にした本文の ETag。今の ETag と違えば 409
    pub etag: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollabUpdateRequest {
    #[schema(value_type = String, format = "uuid")]
    pub epoch: Uuid,
    pub schema: i32,
    /// Yjs の更新（base64）
    pub update: String,
    /// この更新の要求 ID。同じ ID の再送には、預からずに最初に振った `seq` を返す
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub request_id: Option<Uuid>,
    /// 送り手のセッションの ID。サーバーはこの単位で新しい 16 個の要求の記録を残す
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub client_id: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollabUpdateResponse {
    pub seq: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollabAwarenessRequest {
    /// y-protocols の awareness の更新（base64）。保存せず中継だけする
    pub update: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollabFlushRequest {
    #[schema(value_type = String, format = "uuid")]
    pub epoch: Uuid,
    pub schema: i32,
    /// `markdown` を作った時点で手元にあった最大の番号
    pub seq: i64,
    pub markdown: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollabFlushResponse {
    pub file: DriveFileResponse,
    pub flushed_seq: i64,
}
