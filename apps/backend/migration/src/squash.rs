//! 畳む前の DB の適用記録（`seaql_migrations`）を、畳んだ後の 2 本の記録へ引き継ぐ。
//!
//! `sea-orm-migration` は、記録に在って `Migrator` に無い版が 1 つでもあると止まる。畳む前の全件を
//! 適用済みの DB はスキーマが初期スキーマと同じなので、記録だけを置き換える。表の定義とデータには触れない。

use std::collections::HashSet;

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, Statement, TransactionTrait,
};

pub const INITIAL: &str = "m20261210120000_initial_schema";
pub const APALIS: &str = "m20261117000000_apalis_migration_history_schema";

/// 畳む直前の版（TASK-697）の `Migrator` に並んでいた全マイグレーション
pub const PRE_SQUASH_VERSIONS: &[&str] = &[
    "m20260520000000_initial_schema",
    "m20260818000000_tenant_members",
    "m20260818010000_github_issue_links",
    "m20260826000000_review_findings",
    "m20260904000000_drive_project_id_backfill",
    "m20260905000000_tenant_icon_emoji",
    "m20260907000000_default_done_status",
    "m20260911000000_forge_commit_links",
    "m20260911010000_oauth_provider_login",
    "m20260922000000_notifications_project_id",
    "m20260922010000_notifications_email_outbox",
    "m20260922020000_webhooks",
    "m20260924000000_notifications_cursor_index",
    "m20260924010000_device_tokens",
    "m20261002000000_tenant_invitations",
    "m20261004000000_pat_scopes_api",
    "m20261016000000_task_planned_start_on",
    "m20261016005000_drive_files_content_hash",
    "m20261016010000_task_attachments_source",
    "m20261016020000_user_avatar_storage_key",
    "m20261017000000_forge_pull_requests",
    "m20261017010000_github_issue_links_state",
    "m20261017020000_forge_branch_links",
    "m20261020000000_tasks_title_trgm",
    "m20261021000000_tenant_members_org_profile",
    "m20261104000000_tenants_owner_org_profile",
    "m20261105000000_reactions",
    "m20261105010000_projects_key_unique_per_tenant",
    "m20261106000000_tenant_bots",
    "m20261111000000_project_member_inheritance",
    "m20261112000000_task_require_all_assignees_done",
    "m20261114000000_personal_token_tenants",
    "m20261115000000_review_carry_over",
    "m20261116000000_task_types",
    "m20261117000000_apalis_migration_history_schema",
    "m20261119000000_oauth_grants",
    "m20261121000000_drive_file_sections",
    "m20261122000000_review_finding_edits",
    "m20261124000000_forge_pull_request_roles",
    "m20261124000000_label_icon_emoji",
    "m20261129000000_tenant_invitations_email_index",
    "m20261129010000_tenant_icon_storage_key",
    "m20261201000000_review_status",
    "m20261201010000_in_progress_status",
    "m20261201000000_project_icon_storage_key",
    "m20261204000000_drive_file_collab",
    "m20261205000000_query_indexes",
    "m20261206000000_user_developer_mode",
    "m20261206000000_task_description_revisions",
    "m20261207000000_commit_sha_256",
    "m20261207005000_forge_integrations",
    "m20261207010000_reviews_host",
    "m20261209000000_forge_integrations_gitlab",
    "m20261210000000_schema_without_sync",
];

/// 畳む前の全件が記録された DB なら、記録を畳んだ後の 2 本に置き換えて `true` を返す。
/// 記録が今の `Migrator` に在る版だけの DB（空・置き換え済み・増分を適用済み）では何もしない。
/// 途中の版・知らない版が在れば、何も変えずにエラーを返す。
pub async fn adopt_squashed_history(db: &DatabaseConnection) -> Result<bool, DbErr> {
    adopt_squashed_history_for::<crate::Migrator>(db).await
}

/// `M` に並ぶ版を「今の版」として引き継ぐ。試験が増分を足した `Migrator` を渡せるように分けてある
pub async fn adopt_squashed_history_for<M: MigratorTrait>(
    db: &DatabaseConnection,
) -> Result<bool, DbErr> {
    let current: HashSet<String> = M::migrations()
        .iter()
        .map(|m| String::from(m.name()))
        .collect();
    let stmt = |sql: &str| Statement::from_string(DbBackend::Postgres, sql);
    // 途中で抜けると drop で巻き戻る
    let tx = db.begin().await?;

    let exists: bool = tx
        .query_one_raw(stmt(
            "SELECT to_regclass('seaql_migrations') IS NOT NULL AS found",
        ))
        .await?
        .ok_or_else(|| DbErr::Custom("to_regclass の結果が返らない".into()))?
        .try_get("", "found")?;
    if !exists {
        return Ok(false);
    }

    // 同時に走る別の実行は、ここで待ってから置き換え済みの記録を読む
    tx.execute_unprepared("LOCK TABLE seaql_migrations IN ACCESS EXCLUSIVE MODE")
        .await?;
    let applied: HashSet<String> = tx
        .query_all_raw(stmt("SELECT version FROM seaql_migrations"))
        .await?
        .into_iter()
        .map(|row| row.try_get("", "version"))
        .collect::<Result<_, _>>()?;

    if applied.is_subset(&current) {
        return Ok(false);
    }
    let pre_squash: HashSet<String> = PRE_SQUASH_VERSIONS
        .iter()
        .map(|v| String::from(*v))
        .collect();
    if applied != pre_squash {
        return Err(DbErr::Custom(
            "seaql_migrations に、畳む前のマイグレーションの記録が一部だけ在るか、知らない記録が在る。\
             畳む直前の版で up を済ませてから上げ直す。開発用の DB は fresh で作り直す"
                .into(),
        ));
    }

    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "DELETE FROM seaql_migrations WHERE version <> $1",
        [APALIS.into()],
    ))
    .await?;
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO seaql_migrations (version, applied_at) VALUES ($1, extract(epoch FROM now())::bigint)",
        [INITIAL.into()],
    ))
    .await?;
    tx.commit().await?;
    Ok(true)
}
