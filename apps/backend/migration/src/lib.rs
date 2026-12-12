pub use sea_orm_migration::prelude::*;

mod m20261117000000_apalis_migration_history_schema;
mod m20261210120000_initial_schema;
pub mod squash;

pub use squash::adopt_squashed_history;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20261117000000_apalis_migration_history_schema::Migration),
            Box::new(m20261210120000_initial_schema::Migration),
        ]
    }
}
