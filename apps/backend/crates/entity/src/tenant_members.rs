//! Tenant members entity — schema-first with hand-written DeriveActiveEnum.
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(
    Debug, Clone, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize, ToSchema,
)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(255))")]
pub enum TenantRole {
    #[sea_orm(string_value = "Owner")]
    Owner,
    #[sea_orm(string_value = "Admin")]
    Admin,
    #[sea_orm(string_value = "Member")]
    Member,
    #[sea_orm(string_value = "Viewer")]
    Viewer,
}

impl TenantRole {
    /// BOT に与えてよい役か。BOT は Member 相当までに縛る（Admin の BOT の PAT に
    /// `write:tenant` を与えると、PAT から人へ権限を委ねられるため）。要るようになれば緩める。
    pub fn allowed_for_bot(&self) -> bool {
        matches!(self, Self::Member | Self::Viewer)
    }

    /// テナントの持ち主か。`Owner` の行は 1 テナントに 1 行で、作成の後は変わらない
    pub fn is_owner(&self) -> bool {
        matches!(self, Self::Owner)
    }

    /// テナントを管理できる役か（`Owner` か `Admin`）
    pub fn can_administer(&self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }

    /// このロールの人が、他人の `target` というロールを付け外しできるか。
    /// `Admin` を動かせるのはオーナーだけ（TASK-738）
    pub fn can_manage_role(&self, target: &TenantRole) -> bool {
        match self {
            Self::Owner => true,
            Self::Admin => matches!(target, Self::Member | Self::Viewer),
            Self::Member | Self::Viewer => false,
        }
    }
}

pub use super::_generated::tenant_members::*;

#[cfg(test)]
mod tests {
    use super::TenantRole::*;

    #[test]
    fn bots_get_member_or_viewer_only() {
        assert!(Member.allowed_for_bot() && Viewer.allowed_for_bot());
        assert!(!Owner.allowed_for_bot() && !Admin.allowed_for_bot());
    }

    #[test]
    fn owner_and_admin_administer() {
        assert!(Owner.can_administer() && Admin.can_administer());
        assert!(!Member.can_administer() && !Viewer.can_administer());
        assert!(Owner.is_owner() && !Admin.is_owner());
    }

    #[test]
    fn only_the_owner_manages_admins() {
        let targets = [Owner, Admin, Member, Viewer];
        for (actor, expected) in [
            (Owner, [true, true, true, true]),
            (Admin, [false, false, true, true]),
            (Member, [false; 4]),
            (Viewer, [false; 4]),
        ] {
            assert_eq!(
                targets
                    .each_ref()
                    .map(|target| actor.can_manage_role(target)),
                expected,
                "{actor:?}"
            );
        }
    }
}
