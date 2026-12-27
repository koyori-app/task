//! テナントの作成・取得・一覧・オーナーによる削除。設定と画像の更新は `tenant_icon`。

use crate::db_handle::DbConn;
use std::collections::HashMap;

use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, DatabaseTransaction,
    DbErr, EntityTrait, QueryFilter, QuerySelect, TransactionTrait,
};

use common::error::AppError;
use entity::{tenant_members, tenant_members::TenantRole, tenants};
use payload::tenants::CreateTenantRequest;

use crate::access::{guest_tenant_ids, tenant_owner_ids};
use crate::audit::{self, AuditOrigin};
use crate::storage::StorageBackend;
use crate::{auth, project_icon, tenant_icon};

/// 利用者が関わるテナント。所属行が無ければ（客分）`member_role` は `None`。
/// `Owner` の行が欠けたテナントは `owner_id` が `None`。
pub struct RelatedTenant {
    pub tenant: tenants::Model,
    pub owner_id: Option<Uuid>,
    pub member_role: Option<TenantRole>,
}

pub async fn create(
    db: &impl DbConn<Conn = DatabaseConnection>,
    owner_id: Uuid,
    payload: CreateTenantRequest,
) -> Result<tenants::Model, AppError> {
    let db = db.conn();
    let id = Uuid::new_v4();
    // テナントとオーナーの所属行は 1 つのトランザクションで作る（オーナーの居ないテナントを残さない）
    let txn = db.begin().await?;
    let tenant = tenants::ActiveModel {
        id: Set(id),
        display_id: Set(payload.display_id),
        name: Set(payload.name),
        description: Set(payload.description),
        icon_url: Set(Some(payload.icon_url).filter(|url| !url.is_empty())),
        // 作成時は選ばせない。未設定のまま返し、画面が既定の絵文字を出す
        icon_emoji: Set(None),
        icon_storage_key: Set(None),
        drive_quota_bytes: Set(None),
        require_2fa: Set(false),
        allow_public_projects: Set(false),
    };
    let model = tenant.insert(&txn).await?;
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(id),
        user_id: Set(owner_id),
        role: Set(TenantRole::Owner),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(model)
}

/// テナントの行。無ければ 404。
pub async fn find<C: DbConn>(db: &C, id: Uuid) -> Result<tenants::Model, AppError> {
    let db = db.conn();
    tenants::Entity::find_by_id(id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// 所属行のあるテナントと、project-only の客分として関わるテナント。
pub async fn list_related<C: DbConn>(
    db: &C,
    user_id: Uuid,
) -> Result<Vec<RelatedTenant>, AppError> {
    let db = db.conn();
    // 所属の判定は認証方式によらず同じ（束縛の数だけクエリを回さない）。
    // tenant_id → 自分の role。membership の判定と member_role の欄の両方に使う。
    let joined_roles: HashMap<Uuid, TenantRole> = tenant_members::Entity::find()
        .filter(tenant_members::Column::UserId.eq(user_id))
        .select_only()
        .column(tenant_members::Column::TenantId)
        .column(tenant_members::Column::Role)
        .into_tuple::<(Uuid, TenantRole)>()
        .all(db)
        .await?
        .into_iter()
        .collect();
    let guest_ids = guest_tenant_ids(db, user_id).await?;

    let related: Vec<Uuid> = joined_roles
        .keys()
        .chain(guest_ids.iter())
        .copied()
        .collect();
    let owner_ids = tenant_owner_ids(db, &related).await?;
    Ok(tenants::Entity::find()
        .filter(tenants::Column::Id.is_in(related))
        .all(db)
        .await?
        .into_iter()
        .map(|tenant| RelatedTenant {
            member_role: joined_roles.get(&tenant.id).cloned(),
            owner_id: owner_ids.get(&tenant.id).copied(),
            tenant,
        })
        .collect())
}

/// テナントの削除を監査ログに残す。テナント行のロックの後、削除より前に呼ぶ。
///
/// 削除後に消したテナントの ID を `audit_logs.tenant_id`（外部キー）へ入れると違反になる。
/// 先に書いておけば、削除時に外部キー（ON DELETE SET NULL）がログの tenant_id を NULL にする。
/// 削除後も追えるよう、テナントの識別情報は metadata に残す。
pub(crate) async fn record_deletion(
    txn: &DatabaseTransaction,
    tenant: &tenants::Model,
    actor_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), DbErr> {
    audit::record(
        txn,
        actor_id,
        "tenant.delete",
        "tenant",
        &tenant.id.to_string(),
        Some(tenant.id),
        Some(serde_json::json!({
            "tenant_id": tenant.id,
            "tenant_display_id": tenant.display_id,
            "tenant_name": tenant.name,
        })),
        origin,
    )
    .await
}

/// オーナーがテナントを消す。無ければ 404、オーナーでなければ 403。
pub async fn delete_owned(
    db: &impl DbConn<Conn = DatabaseConnection>,
    storage: &dyn StorageBackend,
    id: Uuid,
    owner_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), AppError> {
    let db = db.conn();
    // 使用中の行に当たったら譲ってやり直す。監査ログ・束縛の解除もトランザクションの中なので二重にならない
    let (tenant, project_icon_keys) = crate::projects::delete_yielding(|lock_timeout| {
        delete_owned_once(db, id, owner_id, origin.clone(), lock_timeout)
    })
    .await?;
    if let Some(key) = tenant.icon_storage_key {
        tenant_icon::delete_object(storage, &key).await;
    }
    for key in project_icon_keys {
        project_icon::delete_object(storage, &key).await;
    }
    Ok(())
}

async fn delete_owned_once(
    db: &DatabaseConnection,
    id: Uuid,
    owner_id: Uuid,
    origin: AuditOrigin,
    lock_timeout: Option<std::time::Duration>,
) -> Result<(tenants::Model, Vec<String>), AppError> {
    // 束縛が尽きた PAT を、テナントの削除（束縛の Cascade）より先に同じトランザクションで取り消す。
    // しないと、行が `revoked = false` で残って単体取得だけが空の束縛で返る。
    // 先にテナント行をロックし、一括失効（テナント行 → 束縛行）と同じ順で取る（逆順だとデッドロックする）
    let txn = crate::projects::begin_delete(db, lock_timeout).await?;
    let tenant = tenant_icon::lock_tenant_as(&txn, id, owner_id, TenantRole::is_owner).await?;
    record_deletion(&txn, &tenant, owner_id, origin).await?;
    auth::unbind_tenant_from_tokens(&txn, id).await?;
    // プロジェクトも Cascade で消えるので、その画像も消す
    let project_icon_keys = project_icon::lock_tenant_icon_keys(&txn, id).await?;
    tenants::Entity::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    Ok((tenant, project_icon_keys))
}
