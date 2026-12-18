//! ID の newtype。`tenant_id` と `project_id` の取り違えをコンパイル時に止めるためのもので、
//! 認可の証明ではない（だから `From<Uuid>` は公開）。認可の証明は `service::access::ProjectAccess`。
//! entity（生成物）の列は `Uuid` のままなので、境界で `.into()` する。

use sea_orm::prelude::Uuid;

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord,
            serde::Serialize, serde::Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl From<Uuid> for $name {
            fn from(id: Uuid) -> Self {
                Self(id)
            }
        }

        impl From<$name> for Uuid {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl From<$name> for sea_orm::Value {
            fn from(id: $name) -> Self {
                id.0.into()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

uuid_id!(
    /// テナントの ID
    TenantId
);
uuid_id!(
    /// プロジェクトの ID
    ProjectId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_round_trips_as_a_bare_uuid_string_in_json() {
        let uuid = Uuid::new_v4();
        let json = serde_json::to_string(&TenantId::from(uuid)).unwrap();
        assert_eq!(json, format!("\"{uuid}\""));
        let back: TenantId = serde_json::from_str(&json).unwrap();
        assert_eq!(Uuid::from(back), uuid);
    }

    #[test]
    fn id_converts_to_the_same_sea_orm_value_as_its_uuid() {
        let uuid = Uuid::new_v4();
        assert_eq!(
            sea_orm::Value::from(ProjectId::from(uuid)),
            sea_orm::Value::from(uuid)
        );
        assert_eq!(ProjectId::from(uuid).to_string(), uuid.to_string());
    }
}
