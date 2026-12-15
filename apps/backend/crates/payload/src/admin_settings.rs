use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Serialize, ToSchema)]
pub struct SystemSettingsResponse {
    pub user_registration_enabled: bool,
    pub drive_default_quota_bytes: i64,
    pub drive_system_max_quota_bytes: i64,
}

// 古い欄名（`_mb`）を黙って捨てると、容量が変わらないまま 200 を返すので断る
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSystemSettingsRequest {
    pub user_registration_enabled: Option<bool>,
    pub drive_default_quota_bytes: Option<i64>,
    pub drive_system_max_quota_bytes: Option<i64>,
}
