//! 値の決まっている種別の列に CHECK を足す。entity はこれらの列を enum で読むので、値の外の
//! 文字列が在るとその行を読む SELECT が落ちる。
//!
//! 既存の行は書き換えない。値の外の行が在れば、何も書かずに行を並べて止まる。
//! `users.account_kind` と `webhooks.format` は初めから CHECK を持つので足さない。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

/// (表, 列, 値)。制約の名前は `<表>_<列>_check`。値は entity の enum の `string_value` と同じ
const CHECKS: [(&str, &str, &[&str]); 9] = [
    (
        "forge_pull_requests",
        "state",
        &["open", "closed", "merged", "unknown"],
    ),
    (
        "forge_pull_request_links",
        "source",
        &["title", "body", "branch", "manual"],
    ),
    (
        "forge_pull_request_roles",
        "role",
        &["implementation", "mention"],
    ),
    ("task_attachments", "source", &["manual", "body"]),
    ("oauth_tokens", "kind", &["access", "refresh"]),
    (
        "project_task_views",
        "view_type",
        &["board", "list", "table"],
    ),
    (
        "github_issue_links",
        "github_state",
        &["open", "closed", "unknown"],
    ),
    ("reactions", "target_type", &["task", "comment"]),
    ("audit_logs", "actor_type", &["user", "system"]),
];

fn in_list(values: &[&str]) -> String {
    values
        .iter()
        .map(|v| format!("'{v}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 値の外の行が無いことを確かめてから、`checks` の列に CHECK を足す
pub(crate) async fn add_checks(
    manager: &SchemaManager<'_>,
    checks: &[(&str, &str, &[&str])],
) -> Result<(), DbErr> {
    let db = manager.get_connection();

    // 検査が先。止まるときに何も書いていない状態にする
    let mut found = Vec::new();
    for (table, column, values) in checks {
        let rows = db
            .query_all_raw(Statement::from_string(
                manager.get_database_backend(),
                format!(
                    "SELECT DISTINCT {column}::text AS value FROM {table}
                      WHERE {column} NOT IN ({}) ORDER BY 1 LIMIT 20",
                    in_list(values)
                ),
            ))
            .await?;
        if rows.is_empty() {
            continue;
        }
        let values = rows
            .into_iter()
            .map(|row| row.try_get::<String>("", "value"))
            .collect::<Result<Vec<_>, _>>()?;
        found.push(format!("{table}.{column}: {}", values.join(", ")));
    }
    if !found.is_empty() {
        return Err(DbErr::Custom(format!(
            "値の決まっている列に、決めた値の外の文字列がある（{}）。行を直してから up を流し直す",
            found.join("; ")
        )));
    }

    let sql = checks
        .iter()
        .map(|(table, column, values)| {
            format!(
                "ALTER TABLE {table} ADD CONSTRAINT {table}_{column}_check \
                 CHECK ({column} IN ({}));",
                in_list(values)
            )
        })
        .collect::<String>();
    db.execute_unprepared(&sql).await?;
    Ok(())
}

/// [`add_checks`] が足した CHECK を消す
pub(crate) async fn drop_checks(
    manager: &SchemaManager<'_>,
    checks: &[(&str, &str, &[&str])],
) -> Result<(), DbErr> {
    let sql = checks
        .iter()
        .map(|(table, column, _)| {
            format!("ALTER TABLE {table} DROP CONSTRAINT IF EXISTS {table}_{column}_check;")
        })
        .collect::<String>();
    manager.get_connection().execute_unprepared(&sql).await?;
    Ok(())
}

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
