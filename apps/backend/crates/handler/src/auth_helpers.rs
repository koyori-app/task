use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, prelude::Uuid};

use crate::error::AppError;
use entity::tenant_members::{self, TenantRole};

// 所属・公開範囲の問い合わせは service::access の実装を再公開する（同一実装の重複を作らない）。
// 操作認可の `require_*` はこのモジュールに置く。
pub use service::access::{
    accessible_projects_across_tenants, explicit_member_project_ids, guest_tenant_ids,
    is_project_member, is_shared_project_explicit_member, is_tenant_member,
    project_is_open_or_member, require_project_access, visible_project_ids,
};
pub use service::drive::is_tenant_owner;

/// 主（owner）だけに許す口の共通判定。テナントが無ければ NotFound、主でなければ Forbidden
/// （`is_tenant_owner` が存在確認を兼ねる）。主の定義が変わる時はここ一箇所を直す——
/// handler ごとにロールを直に比べる手書きを作らないこと。
pub async fn require_tenant_owner<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    if is_tenant_owner(db, tenant_id, user_id).await? {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

/// オーナーが誰か（`Owner` の行の利用者）。行が無いのは不変条件の破れなので 500
pub async fn require_tenant_owner_id<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
) -> Result<Uuid, AppError> {
    service::access::tenant_owner_id(db, tenant_id)
        .await?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("tenant {tenant_id} has no owner row")))
}

/// `tenant_members` の行がテナント `Admin` か（`Owner` の行は見ない。オーナー込みは [`is_tenant_admin`]）。
pub async fn has_tenant_admin_role<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let member = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .one(db)
        .await?;
    Ok(member.is_some_and(|m| m.role == TenantRole::Admin))
}

/// オーナーまたはテナント `Admin` か（[`TenantRole::can_administer`]）。テナントが無ければ NotFound。
pub async fn is_tenant_admin<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    entity::tenants::Entity::find_by_id(tenant_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(service::access::tenant_role(db, tenant_id, user_id)
        .await?
        .is_some_and(|role| role.can_administer()))
}

/// オーナーとテナント `Admin` に許す口の共通判定（メンバー管理・招待・共有プロジェクトの作成・更新・削除）。
pub async fn require_tenant_admin<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    if is_tenant_admin(db, tenant_id, user_id).await? {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}
