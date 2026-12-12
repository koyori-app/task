//! Personal tokens entity — schema-first with a hand-written project restriction helper.
use sea_orm::entity::prelude::*;

pub use super::_generated::personal_tokens::*;

impl Model {
    /// プロジェクトの制限。`None` は制限なし。`Some` は制限あり（空なら届く先が無い）。
    /// 行が 0 件でも、制限の有無は `project_restricted` で決める。
    pub fn allowed_project_ids(&self, bound: Vec<Uuid>) -> Option<Vec<Uuid>> {
        self.project_restricted.then_some(bound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(project_restricted: bool) -> Model {
        Model {
            id: Uuid::nil(),
            name: "t".into(),
            token_last_four: "abcd".into(),
            token_hash: "h".into(),
            expires_at: None,
            last_used_at: None,
            revoked: false,
            user_id: Uuid::nil(),
            scopes: crate::scopes::ScopeList(Vec::new()),
            oauth_client_id: None,
            project_restricted,
        }
    }

    #[test]
    fn restriction_comes_from_the_column_not_the_rows() {
        let bound = vec![Uuid::new_v4()];
        assert_eq!(model(false).allowed_project_ids(bound.clone()), None);
        assert_eq!(
            model(true).allowed_project_ids(Vec::new()),
            Some(Vec::new())
        );
        assert_eq!(model(true).allowed_project_ids(bound.clone()), Some(bound));
    }
}
