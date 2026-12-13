//! テナントのオーナーを `tenant_members` の `Owner` の行で表す。
//!
//! - `tenants.owner_id` と、オーナーの所属 3 列（`owner_department`・`owner_position`・`owner_team`）を消す
//! - 「オーナーは 1 テナントに 1 人」は部分 UNIQUE `idx_tenant_members_owner` で守る
//! - 招待のロールは `tenant_invitations_role_check` で `Owner` を拒む
//!
//! オーナーが既に所属行を持つテナントは、その行のロールだけを `Owner` に変える（所属は行の値のまま）。
//! オーナーが BOT のテナントがあれば、何も書かずに止まる。
//!
//! `down` は、`up` の前にオーナーが持っていた所属行（とそのロール）を戻さない。所属は `tenants` の
//! 列へ移るので、表示と権限は `up` の前と同じになる。

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, Statement};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();

        // 検査が先。止まるときに何も書いていない状態にする
        let bot_owned: Vec<String> = db
            .query_all_raw(Statement::from_string(
                manager.get_database_backend(),
                "SELECT t.id::text AS id
                   FROM tenants t JOIN users u ON u.id = t.owner_id
                  WHERE u.account_kind = 'bot'
                  ORDER BY 1
                  LIMIT 20",
            ))
            .await?
            .into_iter()
            .map(|row| row.try_get("", "id"))
            .collect::<Result<_, _>>()?;
        if !bot_owned.is_empty() {
            return Err(DbErr::Custom(format!(
                "オーナーが BOT のテナントがある（tenant_id: {}）。\
                 owner_id を人の利用者へ付け替えてから、up を流し直す",
                bot_owned.join(", ")
            )));
        }

        db.execute_unprepared(
            r#"ALTER TABLE tenant_members DROP CONSTRAINT tenant_members_role_check;
             ALTER TABLE tenant_members ADD CONSTRAINT tenant_members_role_check
                 CHECK (role IN ('Owner', 'Admin', 'Member', 'Viewer'));
             UPDATE tenant_members m SET role = 'Owner'
               FROM tenants t WHERE m.tenant_id = t.id AND m.user_id = t.owner_id;
             INSERT INTO tenant_members (id, tenant_id, user_id, role, department, "position", team)
               SELECT gen_random_uuid(), t.id, t.owner_id, 'Owner',
                      t.owner_department, t.owner_position, t.owner_team
                 FROM tenants t
                WHERE NOT EXISTS (SELECT 1 FROM tenant_members m
                                   WHERE m.tenant_id = t.id AND m.user_id = t.owner_id);
             CREATE UNIQUE INDEX idx_tenant_members_owner
                 ON tenant_members (tenant_id) WHERE role = 'Owner';
             ALTER TABLE tenant_invitations ADD CONSTRAINT tenant_invitations_role_check
                 CHECK (role IN ('Admin', 'Member', 'Viewer'));
             DROP INDEX idx_tenants_owner;
             ALTER TABLE tenants
                 DROP CONSTRAINT tenants_owner_id_fkey,
                 DROP COLUMN owner_id,
                 DROP COLUMN owner_department,
                 DROP COLUMN owner_position,
                 DROP COLUMN owner_team;"#,
        )
        .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Owner の行が無いテナントがあれば SET NOT NULL で落ち、全部戻る
        manager
            .get_connection()
            .execute_unprepared(
                r#"ALTER TABLE tenants
                     ADD COLUMN owner_id uuid,
                     ADD COLUMN owner_department text,
                     ADD COLUMN owner_position text,
                     ADD COLUMN owner_team text;
                 UPDATE tenants t
                    SET owner_id = m.user_id, owner_department = m.department,
                        owner_position = m."position", owner_team = m.team
                   FROM tenant_members m WHERE m.tenant_id = t.id AND m.role = 'Owner';
                 ALTER TABLE tenants ALTER COLUMN owner_id SET NOT NULL;
                 ALTER TABLE tenants ADD CONSTRAINT tenants_owner_id_fkey
                     FOREIGN KEY (owner_id) REFERENCES users(id);
                 CREATE INDEX idx_tenants_owner ON tenants USING btree (owner_id);
                 DELETE FROM tenant_members WHERE role = 'Owner';
                 DROP INDEX idx_tenant_members_owner;
                 ALTER TABLE tenant_members DROP CONSTRAINT tenant_members_role_check;
                 ALTER TABLE tenant_members ADD CONSTRAINT tenant_members_role_check
                     CHECK (role IN ('Admin', 'Member', 'Viewer'));
                 ALTER TABLE tenant_invitations DROP CONSTRAINT tenant_invitations_role_check;"#,
            )
            .await?;
        Ok(())
    }
}
