use crate::db_handle::DbConn;
use bytes::Bytes;
use common::error::AppError;
use entity::tenant_members::TenantRole;
use entity::tenants;
use payload::tenants::UpdateTenantRequest;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QuerySelect, TransactionTrait, prelude::Uuid,
};
use serde_json::json;

use crate::audit::{self, AuditOrigin};
use crate::icon_image;
use crate::storage::StorageBackend;

pub use crate::icon_image::{BODY_LIMIT, MAX_BYTES};

const PREFIX: &str = "tenant-icon";

pub fn new_key(ext: &str) -> String {
    icon_image::new_key(PREFIX, ext)
}

pub fn key_mime(key: &str) -> Option<&'static str> {
    icon_image::key_mime(PREFIX, key)
}

pub async fn delete_object(storage: &dyn StorageBackend, key: &str) {
    icon_image::delete_object(storage, PREFIX, key).await;
}

/// テナント行をロックし、その中でロールを確かめる。handler の確認の後の降格・除名をここで断る。
pub async fn lock_tenant_as(
    txn: &DatabaseTransaction,
    id: Uuid,
    user_id: Uuid,
    allowed: fn(&TenantRole) -> bool,
) -> Result<tenants::Model, AppError> {
    let tenant = tenants::Entity::find_by_id(id)
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)?;
    let role = crate::access::tenant_role(txn, id, user_id).await?;
    if !role.as_ref().is_some_and(allowed) {
        return Err(AppError::Forbidden);
    }
    Ok(tenant)
}

/// 監査ログに残す `description` の前後の値の長さ（文字）。
/// shortcut: 入力に上限が無く、監査ログは消せないので先頭だけ残す。全文の差分が要るようになったら履歴を別に持つ
const AUDIT_DESCRIPTION_CHARS: usize = 1_000;

/// 変わった欄と前後の値。変わっていなければ `None`。
/// `icon_url` は data URL や署名つきの URL でありうるので、値は載せず、変わったことだけを残す。
fn update_metadata(before: &tenants::Model, after: &tenants::Model) -> Option<serde_json::Value> {
    let excerpt = |text: &str| {
        text.chars()
            .take(AUDIT_DESCRIPTION_CHARS)
            .collect::<String>()
    };
    let mut changed = Vec::new();
    let mut old = serde_json::Map::new();
    let mut new = serde_json::Map::new();
    if before.name != after.name {
        changed.push("name");
        old.insert("name".into(), json!(before.name));
        new.insert("name".into(), json!(after.name));
    }
    if before.description != after.description {
        changed.push("description");
        old.insert("description".into(), json!(excerpt(&before.description)));
        new.insert("description".into(), json!(excerpt(&after.description)));
    }
    if before.icon_emoji != after.icon_emoji {
        changed.push("icon_emoji");
        old.insert("icon_emoji".into(), json!(before.icon_emoji));
        new.insert("icon_emoji".into(), json!(after.icon_emoji));
    }
    if before.icon_url != after.icon_url {
        changed.push("icon_url");
    }
    (!changed.is_empty()).then(|| json!({ "changed_fields": changed, "before": old, "after": new }))
}

async fn record_update(
    txn: &DatabaseTransaction,
    before: &tenants::Model,
    after: &tenants::Model,
    actor_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), sea_orm::DbErr> {
    let Some(metadata) = update_metadata(before, after) else {
        return Ok(());
    };
    audit::record(
        txn,
        actor_id,
        "tenant.update",
        "tenant",
        &after.id.to_string(),
        Some(after.id),
        Some(metadata),
        origin,
    )
    .await
}

pub async fn update_tenant(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    id: Uuid,
    user_id: Uuid,
    payload: UpdateTenantRequest,
    origin: AuditOrigin,
) -> Result<tenants::Model, AppError> {
    let db = db.conn();
    let txn = db.begin().await?;
    let tenant = lock_tenant_as(&txn, id, user_id, TenantRole::can_administer).await?;
    let mut old_key = None;
    let mut active: tenants::ActiveModel = tenant.clone().into();
    if let Some(name) = payload.name {
        active.name = Set(name);
    }
    if let Some(description) = payload.description {
        active.description = Set(description);
    }
    // 空文字は画像を外す（NULL）。画像の無いテナントへの空文字は変化なしとして書かない
    if let Some(url) = payload
        .icon_url
        .map(|url| Some(url).filter(|url| !url.is_empty()))
        && url != tenant.icon_url
    {
        active.icon_url = Set(url);
        active.icon_storage_key = Set(None);
        old_key = tenant.icon_storage_key.clone();
    }
    if payload.clear_icon_emoji {
        active.icon_emoji = Set(None);
    } else if let Some(emoji) = payload.icon_emoji {
        active.icon_emoji = Set(Some(emoji));
    }
    let updated = active.update(&txn).await?;
    record_update(&txn, &tenant, &updated, user_id, origin).await?;
    txn.commit().await?;
    if let Some(key) = old_key {
        delete_object(storage, &key).await;
    }
    Ok(updated)
}

pub async fn upload(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    base_url: &str,
    id: Uuid,
    user_id: Uuid,
    bytes: Bytes,
    origin: AuditOrigin,
) -> Result<tenants::Model, AppError> {
    let db = db.conn();
    let key = icon_image::store(storage, PREFIX, bytes).await?;

    let staged = async {
        let txn = db.begin().await?;
        let tenant = lock_tenant_as(&txn, id, user_id, TenantRole::can_administer).await?;
        let old_key = tenant.icon_storage_key.clone();
        let mut active: tenants::ActiveModel = tenant.clone().into();
        active.icon_storage_key = Set(Some(key.clone()));
        active.icon_url = Set(Some(format!(
            "{}/v1/tenant-icons/{key}",
            base_url.trim_end_matches('/')
        )));
        active.icon_emoji = Set(None);
        let updated = active.update(&txn).await?;
        record_update(&txn, &tenant, &updated, user_id, origin).await?;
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

    fn tenant() -> tenants::Model {
        tenants::Model {
            id: Uuid::nil(),
            display_id: "t".into(),
            name: "A".into(),
            description: String::new(),
            icon_url: None,
            icon_emoji: Some("🚀".into()),
            icon_storage_key: None,
            drive_quota_bytes: None,
            require_2fa: false,
            allow_public_projects: false,
        }
    }

    #[test]
    fn update_metadata_lists_only_changed_fields_and_hides_the_icon_url() {
        let before = tenant();
        assert_eq!(update_metadata(&before, &before), None);

        let after = tenants::Model {
            description: "あ".repeat(AUDIT_DESCRIPTION_CHARS + 1),
            icon_url: Some("data:image/png;base64,c2VjcmV0".into()),
            icon_emoji: None,
            ..before.clone()
        };
        assert_eq!(
            update_metadata(&before, &after),
            Some(json!({
                "changed_fields": ["description", "icon_emoji", "icon_url"],
                "before": { "description": "", "icon_emoji": "🚀" },
                "after": { "description": "あ".repeat(AUDIT_DESCRIPTION_CHARS), "icon_emoji": null },
            }))
        );
    }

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
