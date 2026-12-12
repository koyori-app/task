//! アイコンとアバターの列を揃える。
//!
//! - `tenants.icon_url` を他の表と同じ NULL 可の `text` にし、空文字（画像なし）を NULL にする
//! - `projects.icon_url` を `text` にする
//! - 保存キーがある行は、URL の列がその配信 URL（`/v1/<種別>/{key}`）で終わることを CHECK で縛る。
//!   合わない既存の行は、表示の正である URL を残して保存キーを NULL にする。外したキーは
//!   `retired_storage_keys` に表・行と一緒に残し、ストレージの実体を後から回収できるようにする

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
             ALTER TABLE projects ALTER COLUMN icon_url TYPE text;
             CREATE TABLE IF NOT EXISTS retired_storage_keys (
                 table_name text NOT NULL,
                 row_id uuid NOT NULL,
                 storage_key text NOT NULL,
                 url text,
                 retired_at timestamptz NOT NULL DEFAULT now(),
                 PRIMARY KEY (table_name, row_id, storage_key)
             );",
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
                     INSERT INTO retired_storage_keys (table_name, row_id, storage_key, url)
                     SELECT '{table}', id, {key}, {url} FROM {table}
                      WHERE {key} IS NOT NULL AND NOT {matches}
                     ON CONFLICT DO NOTHING;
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
        // NULL にした保存キーは、残しておいた表から戻す。戻せなかったキー（上げた後に新しい画像が
        // 入った行・消えた行）は回収できるよう表に残し、表は空になったときだけ消す。
        // 同じ行に退避したキーが複数あれば、いちばん新しく外したものを戻す
        let mut sql = String::new();
        for (table, _, key, _, name) in PAIRS {
            sql.push_str(&format!(
                "ALTER TABLE {table} DROP CONSTRAINT IF EXISTS {name};
                 UPDATE {table} t SET {key} = r.storage_key
                   FROM (SELECT DISTINCT ON (row_id) row_id, storage_key FROM retired_storage_keys
                          WHERE table_name = '{table}' ORDER BY row_id, retired_at DESC, storage_key) r
                  WHERE r.row_id = t.id AND t.{key} IS NULL;
                 DELETE FROM retired_storage_keys r USING {table} t
                  WHERE r.table_name = '{table}' AND r.row_id = t.id AND t.{key} = r.storage_key;"
            ));
        }
        sql.push_str(
            "DO $$
             BEGIN
                 IF EXISTS (SELECT 1 FROM retired_storage_keys) THEN
                     RAISE NOTICE 'retired_storage_keys: 元の行へ戻せないキーがあるので表を残す';
                 ELSE
                     DROP TABLE retired_storage_keys;
                 END IF;
             END $$;
             ALTER TABLE projects ALTER COLUMN icon_url TYPE character varying;
             UPDATE tenants SET icon_url = '' WHERE icon_url IS NULL;
             ALTER TABLE tenants ALTER COLUMN icon_url SET DEFAULT '', ALTER COLUMN icon_url SET NOT NULL;",
        );
        manager.get_connection().execute_unprepared(&sql).await?;
        Ok(())
    }
}
