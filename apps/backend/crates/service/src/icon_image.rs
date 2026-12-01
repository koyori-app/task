//! テナント・プロジェクトのアイコン画像。キーの形式と、ストレージへの保存・削除を共有する。

use bytes::Bytes;
use common::error::AppError;
use sea_orm::prelude::Uuid;

use crate::avatar::detect_image_format;
use crate::storage::{StorageBackend, StorageError};

pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const BODY_LIMIT: usize = MAX_BYTES + 64 * 1024;

/// `{prefix}-{uuid}.{ext}`。uuid は小文字のハイフン区切りに限る。
pub fn new_key(prefix: &str, ext: &str) -> String {
    format!("{prefix}-{}.{ext}", Uuid::new_v4())
}

/// 正規の形式のキーなら MIME を返す。配信の URL から来るキーをそのままストレージに渡さないための検査。
pub fn key_mime(prefix: &str, key: &str) -> Option<&'static str> {
    let (uuid, ext) = key
        .strip_prefix(prefix)?
        .strip_prefix('-')?
        .split_once('.')?;
    let parsed = Uuid::try_parse(uuid).ok()?;
    if parsed.hyphenated().to_string() != uuid {
        return None;
    }
    match ext {
        "png" => Some("image/png"),
        "jpg" => Some("image/jpeg"),
        _ => None,
    }
}

pub async fn delete_object(storage: &dyn StorageBackend, prefix: &str, key: &str) {
    if key_mime(prefix, key).is_none() {
        tracing::warn!(%key, "invalid icon storage key");
        return;
    }
    match storage.delete(key).await {
        Ok(()) | Err(StorageError::NotFound) => {}
        Err(error) => tracing::warn!(%key, %error, "failed to delete icon"),
    }
}

/// PNG・JPEG（`MAX_BYTES` 以下）を新しいキーで保存し、キーを返す。
pub async fn store(
    storage: &dyn StorageBackend,
    prefix: &str,
    bytes: Bytes,
) -> Result<String, AppError> {
    if bytes.len() > MAX_BYTES {
        return Err(AppError::ContentTooLarge);
    }
    let (ext, mime) = detect_image_format(&bytes)
        .filter(|(ext, _)| matches!(*ext, "png" | "jpg"))
        .ok_or(AppError::BadRequest)?;
    let key = new_key(prefix, ext);
    let len = bytes.len() as u64;
    if let Err(error) = storage
        .upload(
            &key,
            Box::pin(futures::stream::iter([Ok(bytes)])),
            Some(len),
            mime,
        )
        .await
    {
        delete_object(storage, prefix, &key).await;
        return Err(AppError::Internal(error.into()));
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_require_the_canonical_format_of_their_prefix() {
        let uuid = "abcdef01-2345-4567-a89b-abcdef012345";
        let png = format!("project-icon-{uuid}.png");
        assert_eq!(key_mime("project-icon", &png), Some("image/png"));
        assert_eq!(
            key_mime("project-icon", &new_key("project-icon", "jpg")),
            Some("image/jpeg")
        );
        for malformed in [
            format!("tenant-icon-{uuid}.png"),
            format!("files/{png}"),
            format!("{png}\n"),
            format!("project-icon-{}.png", uuid.to_uppercase()),
            format!("project-icon-{uuid}.webp"),
            format!("project-icon-{}.png", uuid.replace('-', "")),
            format!("project-icon-{{{uuid}}}.png"),
            format!("project-icon{uuid}.png"),
        ] {
            assert_eq!(key_mime("project-icon", &malformed), None, "{malformed:?}");
        }
    }
}
