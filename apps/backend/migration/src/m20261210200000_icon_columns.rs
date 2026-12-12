//! アイコンとアバターの列を揃える。
//!
//! - `tenants.icon_url` を他の表と同じ NULL 可の `text` にし、空文字（画像なし）を NULL にする
//! - `projects.icon_url` を `text` にする
//! - 保存キーがある行は、URL の列がその配信 URL（`/v1/<種別>/{key}`）で終わることを CHECK で縛る。
//!   合わない既存の行は、表示の正である URL を残して保存キーを NULL にする

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// (表, URL の列, 保存キーの列, 配信 URL の接頭辞, 制約名)
const PAIRS: [(&str, &str, &str, &str, &str); 3] = [
    (
        "tenants",
        "icon_url",
        "icon_storage_key",
        "/v1/tenant-icons/",
        "tenants_icon_storage_key_url_check",
    ),
    (
        "projects",
        "icon_url",
        "icon_storage_key",
        "/v1/project-icons/",
        "projects_icon_storage_key_url_check",
    ),
    (
        "users",
        "avatar_url",
        "avatar_storage_key",
        "/v1/avatars/",
        "users_avatar_storage_key_url_check",
    ),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let mut sql = String::from(
            "ALTER TABLE tenants ALTER COLUMN icon_url DROP DEFAULT, ALTER COLUMN icon_url DROP NOT NULL;
             UPDATE tenants SET icon_url = NULL WHERE icon_url = '';
             ALTER TABLE projects ALTER COLUMN icon_url TYPE text;",
        );
        for (table, url, key, prefix, name) in PAIRS {
            // 配信 URL で終わる。URL が NULL だと式が NULL になって CHECK を通るので、NOT NULL も要る
            let matches = format!(
                "({url} IS NOT NULL AND right({url}, length({key}) + length('{prefix}')) = '{prefix}' || {key})"
            );
            sql.push_str(&format!(
                "DO $$
                 DECLARE cleared bigint;
                 BEGIN
                     UPDATE {table} SET {key} = NULL WHERE {key} IS NOT NULL AND NOT {matches};
                     GET DIAGNOSTICS cleared = ROW_COUNT;
                     RAISE NOTICE '{table}.{key}: 配信 URL と合わない % 行の保存キーを NULL にした', cleared;
                 END $$;
                 ALTER TABLE {table} ADD CONSTRAINT {name} CHECK ({key} IS NULL OR {matches});"
            ));
        }
        manager.get_connection().execute_unprepared(&sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // NULL にした保存キーは戻らない
        let mut sql = String::new();
        for (table, _, _, _, name) in PAIRS {
            sql.push_str(&format!(
                "ALTER TABLE {table} DROP CONSTRAINT IF EXISTS {name};"
            ));
        }
        sql.push_str(
            "ALTER TABLE projects ALTER COLUMN icon_url TYPE character varying;
             UPDATE tenants SET icon_url = '' WHERE icon_url IS NULL;
             ALTER TABLE tenants ALTER COLUMN icon_url SET DEFAULT '', ALTER COLUMN icon_url SET NOT NULL;",
        );
        manager.get_connection().execute_unprepared(&sql).await?;
        Ok(())
    }
}
