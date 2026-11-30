use std::sync::LazyLock;

use bytes::Bytes;
use common::error::AppError;
use entity::tenants;
use payload::tenants::UpdateTenantRequest;
use regex::Regex;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QuerySelect, TransactionTrait, prelude::Uuid,
};

use crate::avatar::detect_image_format;
use crate::storage::{StorageBackend, StorageError};

pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const BODY_LIMIT: usize = MAX_BYTES + 64 * 1024;

static KEY_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\Atenant-icon-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.(png|jpg)\z",
    )
    .expect("tenant icon key pattern")
});

pub fn new_key(ext: &str) -> String {
    format!("tenant-icon-{}.{ext}", Uuid::new_v4())
}

pub fn key_mime(key: &str) -> Option<&'static str> {
    match KEY_PATTERN.captures(key)?.get(1)?.as_str() {
        "png" => Some("image/png"),
        "jpg" => Some("image/jpeg"),
        _ => None,
    }
}

pub async fn delete_object(storage: &dyn StorageBackend, key: &str) {
    if key_mime(key).is_none() {
        tracing::warn!(%key, "invalid tenant icon storage key");
        return;
    }
    match storage.delete(key).await {
        Ok(()) | Err(StorageError::NotFound) => {}
        Err(error) => tracing::warn!(%key, %error, "failed to delete tenant icon"),
    }
}

pub async fn lock_owned_tenant(
    txn: &DatabaseTransaction,
    id: Uuid,
    owner_id: Uuid,
) -> Result<tenants::Model, AppError> {
    let tenant = tenants::Entity::find_by_id(id)
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)?;
    if tenant.owner_id != owner_id {
        return Err(AppError::Forbidden);
    }
    Ok(tenant)
}

pub async fn update_tenant(
    db: &DatabaseConnection,
    storage: &dyn StorageBackend,
    id: Uuid,
    owner_id: Uuid,
    payload: UpdateTenantRequest,
) -> Result<tenants::Model, AppError> {
    let txn = db.begin().await?;
    let tenant = lock_owned_tenant(&txn, id, owner_id).await?;
    let mut old_key = None;
    let mut active: tenants::ActiveModel = tenant.clone().into();
    if let Some(name) = payload.name {
        active.name = Set(name);
    }
    if let Some(description) = payload.description {
        active.description = Set(description);
    }
    if let Some(url) = payload.icon_url
        && url != tenant.icon_url
    {
        active.icon_url = Set(url);
        active.icon_storage_key = Set(None);
        old_key = tenant.icon_storage_key;
    }
    if payload.clear_icon_emoji {
        active.icon_emoji = Set(None);
    } else if let Some(emoji) = payload.icon_emoji {
        active.icon_emoji = Set(Some(emoji));
    }
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    if let Some(key) = old_key {
        delete_object(storage, &key).await;
    }
    Ok(updated)
}

pub async fn upload(
    db: &DatabaseConnection,
    storage: &dyn StorageBackend,
    base_url: &str,
    id: Uuid,
    owner_id: Uuid,
    bytes: Bytes,
) -> Result<tenants::Model, AppError> {
    if bytes.len() > MAX_BYTES {
        return Err(AppError::ContentTooLarge);
    }
    let (ext, mime) = detect_image_format(&bytes)
        .filter(|(ext, _)| matches!(*ext, "png" | "jpg"))
        .ok_or(AppError::BadRequest)?;
    let key = new_key(ext);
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
        delete_object(storage, &key).await;
        return Err(AppError::Internal(error.into()));
    }

    let staged = async {
        let txn = db.begin().await?;
        let tenant = lock_owned_tenant(&txn, id, owner_id).await?;
        let old_key = tenant.icon_storage_key.clone();
        let mut active: tenants::ActiveModel = tenant.into();
        active.icon_storage_key = Set(Some(key.clone()));
        active.icon_url = Set(format!(
            "{}/v1/tenant-icons/{key}",
            base_url.trim_end_matches('/')
        ));
        active.icon_emoji = Set(None);
        let updated = active.update(&txn).await?;
        Ok::<_, AppError>((txn, updated, old_key))
    }
    .await;
    let (txn, updated, old_key) = match staged {
        Ok(staged) => staged,
        Err(error) => {
            delete_object(storage, &key).await;
            return Err(error);
        }
    };
    // COMMIT の結果が不明な場合、新旧どちらの画像が現用か判定できない。
    txn.commit().await?;
    if let Some(key) = old_key {
        delete_object(storage, &key).await;
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_keys_require_the_canonical_tenant_icon_format() {
        let uuid = "abcdef01-2345-4567-a89b-abcdef012345";
        let png = format!("tenant-icon-{uuid}.png");
        assert_eq!(key_mime(&png), Some("image/png"));
        assert_eq!(key_mime(&new_key("jpg")), Some("image/jpeg"));
        for malformed in [
            format!("avatar-{uuid}.png"),
            format!("files/{png}"),
            format!("{png}\n"),
            format!("tenant-icon-{}.png", uuid.to_uppercase()),
            format!("tenant-icon-{uuid}.webp"),
            format!("tenant-icon-{}.png", uuid.replace('-', "")),
        ] {
            assert_eq!(key_mime(&malformed), None, "{malformed:?}");
        }
    }
}
