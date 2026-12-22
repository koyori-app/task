//! プロジェクトのメンバー（明示 ACE）の管理と、プロジェクトを管理できる人の判定。

use crate::db_handle::DbConn;
use std::collections::{HashMap, HashSet};

use sea_orm::prelude::Uuid;
use sea_orm::sea_query::LockType;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};

use crate::access::tenant_role;
use common::error::AppError;
use common::ids::{ProjectId, TenantId};
use entity::project_members::ProjectRole;
use entity::tenant_members::TenantRole;
use entity::{project_members, projects, task_watchers, tasks, tenant_members, tenants, users};

/// `ids` の利用者を名前の昇順で返す。`names` があれば、その名前に一致した利用者だけにする。
pub async fn users_matching_names<C: DbConn>(
    db: &C,
    ids: Vec<Uuid>,
    names: Option<&[String]>,
) -> Result<Vec<users::Model>, AppError> {
    let db = db.conn();
    let users = users::Entity::find()
        .filter(users::Column::Id.is_in(ids))
        .order_by_asc(users::Column::Username)
        .all(db)
        .await?;
    // 突き合わせは DB ではなくここで行う。SQL の lower() と Rust の大文字小文字の
    // 扱いがずれると、CLI が名前で引けたり引けなかったりする
    Ok(users
        .into_iter()
        .filter(|user| match names {
            Some(names) => names
                .iter()
                .any(|name| user.username.eq_ignore_ascii_case(name)),
            None => true,
        })
        .collect())
}

/// 利用者ごとのテナントの所属行。所属は所属行にある（オーナーも持つ）
pub async fn org_members_by_user<C: DbConn>(
    db: &C,
    tenant_id: TenantId,
    user_ids: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, tenant_members::Model>, AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    Ok(tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.is_in(user_ids))
        .all(db)
        .await?
        .into_iter()
        .map(|member| (member.user_id, member))
        .collect())
}

async fn get_project_in_tenant<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<projects::Model, AppError> {
    projects::Entity::find_by_id(project_id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// プロジェクトのメンバー・Webhook を管理できる人: テナントオーナー、プロジェクト `Admin` の ACE、
/// そして共有プロジェクトのテナント `Admin`（閉じたプロジェクトも含む）。
///
/// 呼び出し元は先に `ensure_tenant_access(Some(project_id))` を通すこと（PAT の束縛はそちらが
/// 保証する）。ただしそれはロックの外で走るので、書き込む側はロックの中でこれを呼び、ロールを
/// 読み直す。ロック待ちの間に降格・除名された人には管理させない。
/// 個人プロジェクト（Inbox）はテナント `Admin` のロールでは触れない。
pub async fn require_project_admin<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    project_admin_ground(db, tenant_id, project_id, user_id)
        .await?
        .map(|_| ())
        .ok_or(AppError::Forbidden)
}

/// プロジェクトを管理できる根拠。強い順に見る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectAdminGround {
    /// テナントオーナー。
    TenantOwner,
    /// 共有プロジェクトのテナント `Admin`。
    TenantAdmin,
    /// プロジェクト `Admin` の ACE だけ。プロジェクトの中の権限で、テナントの信頼ではない。
    ProjectAce,
}

/// [`require_project_admin`] の判定を、通った根拠つきで返す。管理できなければ `None`。
///
/// テナントの信頼（オーナー・テナント `Admin`）と ACE を見分けたい呼び出し元のためのもの。
/// プロジェクトがテナントに無ければ 404。
pub async fn project_admin_ground<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<Option<ProjectAdminGround>, AppError> {
    let db = db.conn();
    let project = get_project_in_tenant(db, tenant_id, project_id).await?;
    match tenant_role(db, tenant_id, user_id).await? {
        Some(TenantRole::Owner) => return Ok(Some(ProjectAdminGround::TenantOwner)),
        Some(TenantRole::Admin) if !project.is_personal() => {
            return Ok(Some(ProjectAdminGround::TenantAdmin));
        }
        _ => {}
    }
    let member = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::UserId.eq(user_id))
        .one(db)
        .await?;
    if member.is_some_and(|m| m.role == ProjectRole::Admin) {
        return Ok(Some(ProjectAdminGround::ProjectAce));
    }
    Ok(None)
}

async fn find_member<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<project_members::Model, AppError> {
    project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::UserId.eq(user_id))
        .one(db)
        .await?
        .ok_or(AppError::NotFound)
}

/// 「最後の Admin を残す」判定に関わる書き込みを、テナント単位で直列化する。
///
/// 判定は数えてから書くので、掴まないと読みと書きの間に割り込まれる。
///
/// - 同じプロジェクトで A と B が同時に相手を Viewer へ落とすと、双方が
///   「まだもう 1 人いる」を読んで両方通る
/// - 降格が B を在籍中の Admin として数えている最中に B が除名されると、
///   降格は消えた相手を数えたまま通る
/// - 削除が「最後の 1 行」と数えている最中に追加が通ると、Admin の居ない
///   明示 ACE（Viewer だけ）が残る
///
/// 掴むのはプロジェクト行ではなく**テナント行**。判定([`would_drop_last_admin`])が
/// 読むのは `project_members` と `tenant_members` の両方で、後者はプロジェクト行を
/// 掴んでも守れない。テナント行なら 1 つで両方を覆えるので、複数のロックと
/// その取得順序を持たずに済む。
///
/// この関数は [`add_member`] と [`crate::tenant_members::remove_member`] からも呼ぶ。
/// 片側だけが掴んでも直列化にならない。
///
/// # このロックが保証しないこと
///
/// **「在籍している Admin が常に 1 人以上いる」は保証しない。** 直列化しても
/// 「A を降格 →（別の操作として）B を除名」の順は両方とも正当で、結果として
/// 在籍 Admin は 0 人になりうる。除名を 409 で止めれば揃うが、対象が単独 Admin の
/// プロジェクトを全部直すまでテナントから外せなくなり、退職者のオフボーディングが
/// 止まる。`admin_users::delete_user_cascade`（強制削除）は 409 を返せないので、
/// どのみち同じ状態には到達する。
///
/// 実際に維持しているのは**「そのプロジェクトを管理できる人が常に居る」**で、
/// [`require_project_admin`] がテナントオーナーを無条件で通すことで成立している
/// （テナント Admin も共有プロジェクトを直せるが、降格・除名されうるので保証主体ではない）。
/// Admin が全員テナントから抜けた状態は想定内で、[`would_drop_last_admin`] が
/// 在籍者だけを数えるのはまさにそこから復旧できるようにするため。
///
/// 同じテナントの別プロジェクトのメンバー操作まで待たされるが、管理操作は
/// 頻度が低いので実害がない。
pub async fn lock_membership_changes<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
) -> Result<(), AppError> {
    tenants::Entity::find_by_id(tenant_id)
        .lock(LockType::Update)
        .one(db)
        .await?;
    Ok(())
}

/// 対象を Admin から外すと、テナントに残っている Admin が居なくなるか。
///
/// テナントから外した人の `project_members` の行はあえて残している
/// （`tenant_members::remove_member`）。単純に Admin の行数を数えると、
/// もう管理操作を実行できない人が最後の Admin 枠を占有し、その人を消すことも降格することも
/// 409 で弾かれてプロジェクトを直せなくなる。数えるのはテナントに残っている Admin だけにする。
async fn would_drop_last_admin<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    target_user_id: Uuid,
) -> Result<bool, AppError> {
    let admin_ids: Vec<Uuid> = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::Role.eq(ProjectRole::Admin))
        .select_only()
        .column(project_members::Column::UserId)
        .into_tuple()
        .all(db)
        .await?;
    if admin_ids.is_empty() {
        return Ok(false);
    }

    // 在籍確認は 1 人ずつ引かずまとめて引く（Admin の人数分クエリを出さない）
    let member_ids: HashSet<Uuid> = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.is_in(admin_ids.clone()))
        .select_only()
        .column(tenant_members::Column::UserId)
        .into_tuple::<Uuid>()
        .all(db)
        .await?
        .into_iter()
        .collect();

    let active = |user_id: Uuid| member_ids.contains(&user_id);
    let target_is_active_admin = admin_ids.contains(&target_user_id) && active(target_user_id);
    let remaining = admin_ids
        .iter()
        .filter(|id| **id != target_user_id && active(**id))
        .count();
    Ok(target_is_active_admin && remaining == 0)
}

/// プロジェクトのメンバー行を、表示用の利用者と組にして返す。管理できる人だけが読める。
///
/// FK があるため利用者は必ず居るはずで、居なければ握り潰さず 500 にする。
pub async fn list_members<C: DbConn>(
    db: &C,
    tenant_id: TenantId,
    project_id: ProjectId,
    actor_id: Uuid,
) -> Result<Vec<(project_members::Model, users::Model)>, AppError> {
    let db = db.conn();
    let project_id: Uuid = project_id.into();
    require_project_admin(db, tenant_id.into(), project_id, actor_id).await?;
    let members = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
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
    members
        .into_iter()
        .map(|m| {
            let user = users_by_id
                .remove(&m.user_id)
                .ok_or_else(|| anyhow::anyhow!("project member {} has no user row", m.user_id))?;
            Ok((m, user))
        })
        .collect()
}

/// プロジェクトにメンバーを足す。既にメンバーなら `Conflict`。
pub async fn add_member(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: TenantId,
    project_id: ProjectId,
    actor_id: Uuid,
    user_id: Uuid,
    role: ProjectRole,
) -> Result<(project_members::Model, users::Model), AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let project_id: Uuid = project_id.into();
    // 認可はロックの後で見る。ロック待ちの間に自分の Admin 行が消されると、
    // 権限を失ったまま追加が通ってしまう
    let txn = db.begin().await?;
    lock_membership_changes(&txn, tenant_id).await?;
    require_project_admin(&txn, tenant_id, project_id, actor_id).await?;

    let user = users::Entity::find_by_id(user_id)
        .one(&txn)
        .await?
        .ok_or(AppError::NotFound)?;

    if user.is_bot() && user.bot_tenant_id != Some(tenant_id) {
        return Err(AppError::Forbidden);
    }
    if user.is_bot() && !role.allowed_for_bot() {
        return Err(AppError::BadRequestDetail("bot-role-too-strong".into()));
    }
    // テナントに居るかは問わない。明示 ACE はテナント所属（継承）と独立に置ける
    // （docs/dev/design/tenant-project-authz.md の「継承と明示」）。テナントに居ない人を
    // 招けば、その人はその場で project-only の客分になる。GitHub の outside collaborator
    // と同じ形で、招けるのはプロジェクト Admin・オーナー・テナント Admin だけ（`require_project_admin`）。
    // テナント側で客分の招待を締める旗は別 Issue で扱う。
    // テナント行のロックは「最後の 1 行」の削除（`remove_member`）との競合のため。
    // 削除が他の行は無いと数えた後に追加が通ると、Admin の居ない明示 ACE（Viewer だけ）が残る
    let existing = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::UserId.eq(user_id))
        .one(&txn)
        .await?;
    if existing.is_some() {
        return Err(AppError::Conflict);
    }

    let member = project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(role),
    };
    let model = member.insert(&txn).await?;
    txn.commit().await?;
    Ok((model, user))
}

/// メンバーのロールを変える。最後の在籍 Admin の降格は `Conflict`。
pub async fn update_member(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: TenantId,
    project_id: ProjectId,
    actor_id: Uuid,
    member_user_id: Uuid,
    role: ProjectRole,
) -> Result<(project_members::Model, users::Model), AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let project_id: Uuid = project_id.into();
    // 数えてから書くので、同じプロジェクトのメンバー変更を直列化する。
    // 認可もロックの後で見る（待っている間に自分の Admin 行が消されうる）
    let txn = db.begin().await?;
    lock_membership_changes(&txn, tenant_id).await?;
    require_project_admin(&txn, tenant_id, project_id, actor_id).await?;
    let current = find_member(&txn, project_id, member_user_id).await?;
    if role != ProjectRole::Admin
        && would_drop_last_admin(&txn, tenant_id, project_id, member_user_id).await?
    {
        return Err(AppError::Conflict);
    }
    let user = users::Entity::find_by_id(member_user_id)
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("project member {member_user_id} has no user row"))?;
    if user.is_bot() && !role.allowed_for_bot() {
        return Err(AppError::BadRequestDetail("bot-role-too-strong".into()));
    }
    let mut active: project_members::ActiveModel = current.into();
    active.role = Set(role);
    let updated = active.update(&txn).await?;
    txn.commit().await?;
    Ok((updated, user))
}

/// メンバーを外す。最後の在籍 Admin と、継承しない共有プロジェクトの最後の 1 行は `Conflict`。
pub async fn remove_member(
    db: &impl DbConn<Conn = DatabaseConnection>,
    tenant_id: TenantId,
    project_id: ProjectId,
    actor_id: Uuid,
    member_user_id: Uuid,
) -> Result<(), AppError> {
    let db = db.conn();
    let tenant_id: Uuid = tenant_id.into();
    let project_id: Uuid = project_id.into();
    // 数えてから書くので、同じプロジェクトのメンバー変更を直列化する。
    // 認可もロックの後で見る（待っている間に自分の Admin 行が消されうる）
    let txn = db.begin().await?;
    lock_membership_changes(&txn, tenant_id).await?;
    require_project_admin(&txn, tenant_id, project_id, actor_id).await?;
    let project = get_project_in_tenant(&txn, tenant_id, project_id).await?;
    let member = find_member(&txn, project_id, member_user_id).await?;
    let others = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::UserId.ne(member_user_id))
        .count(&txn)
        .await?;
    // 継承しない共有プロジェクトの最後の 1 行は、役にかかわらず外せない。外すとオーナーと Admin のほかは誰も入れなくなる
    if !project.is_personal() && !project.inherit_tenant_members && others == 0 {
        return Err(AppError::Conflict);
    }
    // テナントのメンバーを継承する共有プロジェクトの最後の 1 行は、Admin でも外せる（TASK-217）。
    // 外してもテナント全員が入れたままで、管理はテナントのオーナーが引き継ぐ
    let leaves_inherited = !project.is_personal() && project.inherit_tenant_members && others == 0;
    if !leaves_inherited
        && would_drop_last_admin(&txn, tenant_id, project_id, member_user_id).await?
    {
        return Err(AppError::Conflict);
    }
    // プロジェクト配下タスクの watcher を削除してから member を削除
    let task_ids: Vec<Uuid> = tasks::Entity::find()
        .select_only()
        .column(tasks::Column::Id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .into_tuple::<Uuid>()
        .all(&txn)
        .await?;
    if !task_ids.is_empty() {
        task_watchers::Entity::delete_many()
            .filter(task_watchers::Column::UserId.eq(member_user_id))
            .filter(task_watchers::Column::TaskId.is_in(task_ids))
            .exec(&txn)
            .await?;
    }
    project_members::Entity::delete_by_id(member.id)
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(())
}
