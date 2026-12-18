//! Projects entity — schema-first generated output re-exported for stable module path.
pub use super::_generated::projects::*;

impl Model {
    /// 個人プロジェクト（Inbox）か。持ち主がいることがその印
    pub fn is_personal(&self) -> bool {
        self.personal_owner_id.is_some()
    }
}
