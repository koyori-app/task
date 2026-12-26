//! テナントのメンバー（所属行）の管理。

use crate::db_handle::DbConn;
use std::collections::HashMap;

use sea_orm::prelude::Uuid;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, QueryFilter, QuerySelect, TransactionTrait,
};

use crate::access::{explicit_member_project_ids, require_can_manage_role, visible_project_ids};
use crate::audit::{self, AuditOrigin};
use crate::user_guard::lock_user_ref;
use common::db::is_postgres_unique_violation;
use common::error::AppError;
use common::ids::TenantId;
use entity::tenant_members::TenantRole;
use entity::{project_members, projects, tenant_members, users};
use payload::tenant_members::UpdateTenantMemberRequest;

/// 部署・役職・チームの入力を保存する値にする。前後の空白を除き、空なら NULL
fn org_profile_value(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

async fn find_member_row<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<Option<tenant_members::Model>, AppError> {
    Ok(tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .one(db)
        .await?)
}

/// 対象の行を `FOR UPDATE` で押さえて引く。今のロールの判定と書き込みの間に、
/// 並んだ昇格・降格を挟ませない。
async fn find_member_for_update<C: ConnectionTrait>(
    txn: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<tenant_members::Model, AppError> {
    tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .lock_exclusive()
        .one(txn)
        .await?
        .ok_or(AppError::NotFound)
}

/// テナントの所属行を、表示用の利用者と組にして返す。オーナーの行が先頭。
///
/// FK があるため利用者は必ず居るはずで、居なければ握り潰さず 500 にする。
pub async fn list_members<C: DbConn>(
    db: &C,
    tenant_id: TenantId,
) -> Result<Vec<(tenant_members::Model, users::Model)>, AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let members = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .all(db)
        .await?;
    let user_ids: Vec<Uuid> = members.iter().map(|m| m.user_id).collect();
    let mut users_by_id: HashMap<Uuid, users::Model> = users::Entity::find()
        .filter(users::Column::Id.is_in(user_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|u| (u.id, u))
        .collect();
    let mut rows = members
        .into_iter()
        .map(|m| {
            let user = users_by_id
                .remove(&m.user_id)
                .ok_or_else(|| anyhow::anyhow!("tenant member {} has no user row", m.user_id))?;
            Ok((m, user))
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    // オーナーの行を先頭に出す（ほかの並びは保つ）
    rows.sort_by_key(|(member, _)| !member.role.is_owner());
    Ok(rows)
}

/// テナントに関わる利用者（所属行あり、または明示のプロジェクトメンバー）と、その所属行。
/// 所属行が無ければ客分。
pub async fn user_profile<C: DbConn>(
    db: &C,
    tenant_id: TenantId,
    user_id: Uuid,
) -> Result<(users::Model, Option<tenant_members::Model>), AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let member = find_member_row(db, tenant_id, user_id).await?;
    // users はテナント横断の表なので、テナントに関わらない人は 403 ではなく 404 にして存在を明かさない
    let visible = member.is_some()
        || !explicit_member_project_ids(db, tenant_id, user_id)
            .await?
            .is_empty();
    if !visible {
        return Err(AppError::NotFound);
    }
    let user = users::Entity::find_by_id(user_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((user, member))
}

/// メンバーの追加・ロール変更・除名を監査ログに 1 行残す。
/// `audit_logs.tenant_id` はテナントを消すと NULL になるので、テナントの ID を metadata にも残す。
#[allow(clippy::too_many_arguments)]
async fn record_role_audit<C: ConnectionTrait>(
    txn: &C,
    actor_id: Uuid,
    action: &str,
    tenant_id: Uuid,
    user: &users::Model,
    before: Option<&TenantRole>,
    after: Option<&TenantRole>,
    origin: AuditOrigin,
) -> Result<(), DbErr> {
    audit::record(
        txn,
        actor_id,
        action,
        "user",
        &user.id.to_string(),
        Some(tenant_id),
        Some(serde_json::json!({
            "tenant_id": tenant_id,
            "username": user.username,
            "before": before,
            "after": after,
        })),
        origin,
    )
    .await
}

/// テナントにメンバーを足す。既にメンバーなら `Conflict`。`Admin` として足せるのはオーナーだけ。
pub async fn add_member(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: TenantId,
    actor_id: Uuid,
    user_id: Uuid,
    role: TenantRole,
    origin: AuditOrigin,
) -> Result<(tenant_members::Model, users::Model), AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let txn = db.begin().await?;
    let user = lock_user_ref(&txn, user_id)
        .await?
        .ok_or(AppError::NotFound)?;
    // 強制削除した利用者は、居ない利用者と同じに扱う。通常の停止中の利用者は足せる
    if user.is_tombstone() {
        return Err(AppError::NotFound);
    }

    if user.is_bot() && user.bot_tenant_id != Some(tenant_id) {
        return Err(AppError::Forbidden);
    }
    if user.is_bot() && !role.allowed_for_bot() {
        return Err(AppError::BadRequestDetail("bot-role-too-strong".into()));
    }
    // `Owner` の行を作るのはテナントの作成だけ
    if role.is_owner() {
        return Err(AppError::BadRequestDetail(
            "owner-role-not-assignable".into(),
        ));
    }
    require_can_manage_role(&txn, tenant_id, actor_id, &role).await?;
    // 二重追加は UNIQUE (tenant_id, user_id) に任せる。
    // 事前に引いてから INSERT すると、同時に 2 回追加されたときに 500 になる
    let member = match (tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(user_id),
        role: Set(role),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    })
    .insert(&txn)
    .await
    {
        Ok(member) => member,
        Err(e) if is_postgres_unique_violation(&e) => return Err(AppError::Conflict),
        Err(e) => return Err(e.into()),
    };
    record_role_audit(
        &txn,
        actor_id,
        "tenant.member.add",
        tenant_id,
        &user,
        None,
        Some(&member.role),
        origin,
    )
    .await?;
    txn.commit().await?;
    Ok((member, user))
}

/// メンバーのロール・所属を変える。省略した欄は変えない。
///
/// `Admin` の付け外しはオーナーだけ（自分の `Admin` を降ろすのは除く）。ロールが動かない
/// 更新では見ないので、他の Admin の所属は Admin も変えられる。
pub async fn update_member(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: TenantId,
    actor_id: Uuid,
    user_id: Uuid,
    payload: UpdateTenantMemberRequest,
    origin: AuditOrigin,
) -> Result<(tenant_members::Model, users::Model), AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let txn = db.begin().await?;
    // 監査ログの外部キーがテナント行を取る。所属の行より先に取らないと、テナントの削除と逆順になる
    crate::project_members::lock_membership_changes(&txn, tenant_id).await?;
    let member = find_member_for_update(&txn, tenant_id, user_id).await?;
    // オーナーの行は本人だけが触れる（Admin に所属もロールも変えさせない）
    if member.role.is_owner() && actor_id != user_id {
        return Err(AppError::Forbidden);
    }
    let user = users::Entity::find_by_id(user_id)
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("tenant member {user_id} has no user row"))?;
    if user.is_bot()
        && payload
            .role
            .as_ref()
            .is_some_and(|role| !role.allowed_for_bot())
    {
        return Err(AppError::BadRequestDetail("bot-role-too-strong".into()));
    }
    // `Owner` の行は作成の後に増えも減りもしない（譲渡の口は無い）
    if payload
        .role
        .as_ref()
        .is_some_and(|role| role.is_owner() != member.role.is_owner())
    {
        return Err(AppError::BadRequestDetail(
            "owner-role-not-assignable".into(),
        ));
    }
    if let Some(next) = payload.role.as_ref().filter(|next| **next != member.role) {
        require_can_manage_role(&txn, tenant_id, actor_id, next).await?;
        // 自分のロールは手放せる。付ける側（上の行）に本人の例外は無い
        if actor_id != user_id {
            require_can_manage_role(&txn, tenant_id, actor_id, &member.role).await?;
        }
    }
    let before = member.role.clone();
    let mut active: tenant_members::ActiveModel = member.into();
    if let Some(role) = payload.role {
        active.role = Set(role);
    }
    if let Some(department) = payload.department {
        active.department = Set(org_profile_value(&department));
    }
    if let Some(position) = payload.position {
        active.position = Set(org_profile_value(&position));
    }
    if let Some(team) = payload.team {
        active.team = Set(org_profile_value(&team));
    }
    let updated = active.update(&txn).await?;
    if before != updated.role {
        record_role_audit(
            &txn,
            actor_id,
            "tenant.member.role.change",
            tenant_id,
            &user,
            Some(&before),
            Some(&updated.role),
            origin,
        )
        .await?;
    }
    txn.commit().await?;
    Ok((updated, user))
}

/// テナントからメンバーを外す。ボットとオーナーの行は外せない。
/// 他の `Admin` を外せるのはオーナーだけ（自分が抜けるのは除く）。
pub async fn remove_member(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: TenantId,
    actor_id: Uuid,
    user_id: Uuid,
    origin: AuditOrigin,
) -> Result<(), AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    // プロジェクト側の「最後の Admin を残す」判定は、テナントに在籍している Admin だけを
    // 数える（`project_members::would_drop_last_admin`）。除名はその数え方の入力を変えるので、
    // 判定と同じロックの内側で行う。外すと、降格が「まだ B が居る」を読んだ後・書く前に
    // B を除名でき、降格が消えた相手を数えたまま通る。
    //
    // ここで Admin 数を数え直して 409 にはしない。除名は「この人はもう居ない」という
    // 宣言で、それをプロジェクトのロールで止めると、対象が単独 Admin のプロジェクトを
    // 全部直すまでオフボーディングできなくなる。Admin が全員抜けたプロジェクトは
    // テナントオーナー（共有プロジェクトならテナント Admin も）が直せる（`project_members::require_project_admin` は
    // オーナーを無条件で通す）。詳細は `lock_membership_changes` の doc を見る
    let txn = db.begin().await?;
    crate::project_members::lock_membership_changes(&txn, tenant_id).await?;

    let member = find_member_for_update(&txn, tenant_id, user_id).await?;
    let user = users::Entity::find_by_id(user_id)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;
    // オーナーの行は外せない（テナントの持ち主を失わせない）
    if user.is_bot() || member.role.is_owner() {
        return Err(AppError::Forbidden);
    }
    // 自分から抜けるのは、ロールを問わず許す
    if actor_id != user_id {
        require_can_manage_role(&txn, tenant_id, actor_id, &member.role).await?;
    }

    // 除名が消すのはテナント所属（継承）だけ。`project_members` の行はプロジェクト単位の
    // 明示 ACE であり、NTFS / NFSv4 の ACL と同じく継承元と独立して残る
    // （docs/dev/design/tenant-project-authz.md の「継承と明示」）。残った行の持ち主は
    // project-only の客分になり、名指しされたプロジェクトの中だけ引き続き入れる。
    // 副次的に、その人しか指定されていなかったプロジェクトがメンバー 0 人になって
    // 「メンバー未指定＝テナント全体に開放」へ戻ることも防ぎ、再参加時は元の割り当てが戻る。
    // 残る明示 ACE は `explicit_projects` で除名の前後どちらでも確かめられる。
    // 通知の宛先はテナントに居る人だけに絞られる（`service::access`。客分には飛ばない）
    tenant_members::Entity::delete_by_id(member.id)
        .exec(&txn)
        .await?;
    record_role_audit(
        &txn,
        actor_id,
        "tenant.member.remove",
        tenant_id,
        &user,
        Some(&member.role),
        None,
        origin,
    )
    .await?;
    txn.commit().await?;
    Ok(())
}

/// その人が持つ明示 ACE のうち、`actor_id` に見えるもの（`key` の昇順）と見えないものの数。
pub struct ExplicitProjects {
    pub visible: Vec<(project_members::Model, projects::Model)>,
    pub hidden_count: u64,
}

/// 対象がテナントに居るかは問わない（除名した後に「まだ何が残っているか」を確かめる用途がある）。
pub async fn explicit_projects<C: DbConn>(
    db: &C,
    tenant_id: TenantId,
    actor_id: Uuid,
    user_id: Uuid,
) -> Result<ExplicitProjects, AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let rows = project_members::Entity::find()
        .filter(project_members::Column::UserId.eq(user_id))
        .find_also_related(projects::Entity)
        .all(db)
        .await?;
    // 個人プロジェクト（Inbox）の自動生成行は客分の口にならないので、残る ACE にも数えない
    // （`access::is_shared_project_explicit_member` の doc）
    let mut aces: Vec<(project_members::Model, projects::Model)> = rows
        .into_iter()
        .filter_map(|(m, p)| {
            p.filter(|p| p.tenant_id == tenant_id && !p.is_personal())
                .map(|p| (m, p))
        })
        .collect();

    // 非公開プロジェクトの名前や key を、そのプロジェクトに入れない人へ出さない。
    // この口を呼べるオーナーとテナント Admin は共有プロジェクトの全部に入れるので、
    // 今は何も隠れず `hidden_count` は 0 になる
    let visible = visible_project_ids(
        db,
        tenant_id,
        aces.iter().map(|(_, p)| p.id).collect(),
        actor_id,
    )
    .await?;
    let hidden_count = aces
        .iter()
        .filter(|(_, p)| !visible.contains(&p.id))
        .count() as u64;
    aces.retain(|(_, p)| visible.contains(&p.id));
    aces.sort_by(|a, b| a.1.key.cmp(&b.1.key));
    Ok(ExplicitProjects {
        visible: aces,
        hidden_count,
    })
}
