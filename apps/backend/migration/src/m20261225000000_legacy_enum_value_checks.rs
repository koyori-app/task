//! TASK-704（`m20261210180000_enum_value_checks`）より前から enum で読んでいた 7 列に CHECK を足す。
//!
//! 既存の行は書き換えない。値の外の行が在れば、何も書かずに行を並べて止まる。
//! `review_finding_transitions.from_state` の NULL は検査にも CHECK にも当たらず、そのまま残る。

use sea_orm_migration::prelude::*;

use crate::m20261210180000_enum_value_checks::{add_checks, drop_checks};

const FINDING_STATES: &[&str] = &[
    "open",
    "fixing",
    "help_wanted",
    "fixed",
    "verified",
    "deferred",
    "rejected",
];

/// (表, 列, 値)。制約の名前は `<表>_<列>_check`。値は entity の enum の `string_value` と同じ
const CHECKS: [(&str, &str, &[&str]); 7] = [
    (
        "tasks",
        "priority",
        &[
            "critical_fire",
            "critical",
            "high",
            "medium",
            "low",
            "trivial",
        ],
    ),
    (
        "review_findings",
        "severity",
        &["high", "medium", "low", "nit"],
    ),
    ("review_findings", "state", FINDING_STATES),
    ("review_finding_transitions", "from_state", FINDING_STATES),
    ("review_finding_transitions", "to_state", FINDING_STATES),
    ("drive_files", "storage_type", &["s3", "local"]),
    ("drive_folder_shares", "permission", &["viewer"]),
];

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        add_checks(manager, &CHECKS).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        drop_checks(manager, &CHECKS).await
    }
}
