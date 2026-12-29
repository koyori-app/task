//! テナント / プロジェクトのアクセス判定（#568）。
//!
//! 認可（handler）と通知の宛先抽出（service）が同じルールを見る必要があるため、
//! ここに一本化する。handler 側は `auth_helpers` が再公開している。

use crate::db_handle::DbConn;
use std::collections::{HashMap, HashSet};

use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, QueryTrait,
    prelude::Uuid,
};

use common::error::AppError;
use common::ids::{ProjectId, TenantId};
use entity::tenant_members::TenantRole;
use entity::{project_members, projects, tenant_members, tenants, users};
use sea_orm::sea_query::Expr;

/// プロジェクト一覧に出しうるプロジェクト（そのテナントの、個人プロジェクトでない物。個人プロジェクトは
/// 持ち主（`personal_owner_id`）の有無で見分ける）。
///
/// プロジェクト一覧（`list_projects`）と、表示用 ID でタスクを引く口（`get_task_by_display_ids`）が
/// 同じ規則を使うために、ここに一つだけ置く。誰に見えるかの絞り込みはこの外で行う
/// （一覧は所属と明示の指定で絞り、タスクの口は `ensure_tenant_access` が決める）。
pub fn listable_projects(tenant_id: Uuid) -> sea_orm::Select<projects::Entity> {
    projects::Entity::find()
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(projects::Column::PersonalOwnerId.is_null())
}

/// その人のこのテナントでのロール。所属行が無ければ `None`。
///
/// オーナーの判定はここを通す（`Owner` の行は 1 テナントに 1 行）。
pub async fn tenant_role<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<Option<TenantRole>, sea_orm::DbErr> {
    let db = db.conn();
    tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .select_only()
        .column(tenant_members::Column::Role)
        .into_tuple::<TenantRole>()
        .one(db)
        .await
}

/// オーナーまたはテナント `Admin` か（[`TenantRole::can_administer`]）。テナントが無ければ NotFound。
pub async fn is_tenant_admin<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let db = db.conn();
    crate::tenants::find(db, tenant_id).await?;
    Ok(tenant_role(db, tenant_id, user_id)
        .await?
        .is_some_and(|role| role.can_administer()))
}

/// `actor_id` がこのテナントで `role` を付け外しできなければ `Forbidden`。
///
/// 規則は [`TenantRole::can_manage_role`]。今のロールを見て判定するときは、対象の行を
/// 押さえたトランザクションの中で呼ぶ。
pub async fn require_can_manage_role<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    actor_id: Uuid,
    role: &TenantRole,
) -> Result<(), AppError> {
    let db = db.conn();
    match tenant_role(db, tenant_id, actor_id).await? {
        Some(actor) if actor.can_manage_role(role) => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

/// テナントのオーナー（`Owner` の行の利用者）。
pub async fn tenant_owner_id<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
) -> Result<Option<Uuid>, sea_orm::DbErr> {
    let db = db.conn();
    Ok(tenant_owner_ids(db, &[tenant_id]).await?.remove(&tenant_id))
}

/// テナントごとのオーナー（一覧用。1 クエリ）。
pub async fn tenant_owner_ids<C: ConnectionTrait>(
    db: &C,
    tenant_ids: &[Uuid],
) -> Result<HashMap<Uuid, Uuid>, sea_orm::DbErr> {
    if tenant_ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.is_in(tenant_ids.iter().copied()))
        .filter(tenant_members::Column::Role.eq(TenantRole::Owner))
        .select_only()
        .column(tenant_members::Column::TenantId)
        .column(tenant_members::Column::UserId)
        .into_tuple::<(Uuid, Uuid)>()
        .all(db)
        .await?
        .into_iter()
        .collect())
}

/// テナントに所属行があるか（オーナーも `Owner` の行を持つので含む）。
pub async fn is_tenant_member<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    Ok(tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .one(db)
        .await?
        .is_some())
}

/// プロジェクトメンバーとして明示指定されているか（テナント所属も公開規則も見ない）。
///
/// テナントに行が無い利用者（project-only の客分）を名指しのプロジェクトへ通す判定にも
/// 使うため、「メンバー未指定＝テナント全体に開放」の規則はここでは扱わない。
pub async fn is_project_member<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    Ok(project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .filter(project_members::Column::UserId.eq(user_id))
        .one(db)
        .await?
        .is_some())
}

/// 客分の口になる明示 ACE は、共有プロジェクトの行だけ。
///
/// 個人プロジェクト（Inbox）の本人の行は `my_tasks::seed_personal_project_defaults` が
/// 自動で作るもので、管理者が手で置いた ACE ではない。テナントに居る間の入口は
/// [`tenant_member_can_enter`] の個人プロジェクトの分岐（本人なら通す）が担うので、
/// この行は継承（在籍）が前提の付随物にすぎない。除名の後まで効かせると、
/// テナントを去った人がそのテナントの Inbox に客分として入り続け、テナント一覧に
/// Guest として出て、2FA 強制の対象にもなる。客分の判定はすべてここを通し、
/// 個人プロジェクトを外す（docs/dev/design/tenant-project-authz.md の「除名が消すもの」）
pub async fn is_shared_project_explicit_member<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    if !is_project_member(db, project_id, user_id).await? {
        return Ok(false);
    }
    Ok(projects::Entity::find_by_id(project_id)
        .one(db)
        .await?
        .is_some_and(|p| !p.is_personal()))
}

/// project-only の客分として関わるテナント（自分が `project_members` に明示指定されている
/// 共有プロジェクトを持つテナント）の id 集合。テナント一覧の印付けに使う。
///
/// オーナー・テナントメンバーであるテナントもここに含まれうる（明示指定は絞り込みとしても
/// 使われるため）。除く判定は呼び出し側で行う。
/// 個人プロジェクトの行は数えない（`is_shared_project_explicit_member` の doc）。
pub async fn guest_tenant_ids<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    let project_ids: Vec<Uuid> = project_members::Entity::find()
        .filter(project_members::Column::UserId.eq(user_id))
        .select_only()
        .column(project_members::Column::ProjectId)
        .into_tuple()
        .all(db)
        .await?;
    if project_ids.is_empty() {
        return Ok(HashSet::new());
    }
    Ok(projects::Entity::find()
        .filter(projects::Column::Id.is_in(project_ids))
        .filter(projects::Column::PersonalOwnerId.is_null())
        .select_only()
        .column(projects::Column::TenantId)
        .distinct()
        .into_tuple::<Uuid>()
        .all(db)
        .await?
        .into_iter()
        .collect())
}

/// そのテナント配下で自分が `project_members` に明示指定されている共有 project の id 集合。
///
/// project-only の客分に開く一覧系 2 口（プロジェクト一覧・My Tasks）の絞り込みに使う。
/// 公開規則（メンバー未指定＝テナント全体に開放）はここでは見ない —
/// 公開 project は客分に開かないため、明示指定の行だけを数える。
/// 個人プロジェクトの行も数えない（`is_shared_project_explicit_member` の doc）。
pub async fn explicit_member_project_ids<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    let db = db.conn();
    let project_ids: Vec<Uuid> = project_members::Entity::find()
        .filter(project_members::Column::UserId.eq(user_id))
        .select_only()
        .column(project_members::Column::ProjectId)
        .into_tuple()
        .all(db)
        .await?;
    if project_ids.is_empty() {
        return Ok(HashSet::new());
    }
    Ok(projects::Entity::find()
        .filter(projects::Column::Id.is_in(project_ids))
        .filter(projects::Column::TenantId.eq(tenant_id))
        .filter(projects::Column::PersonalOwnerId.is_null())
        .select_only()
        .column(projects::Column::Id)
        .into_tuple::<Uuid>()
        .all(db)
        .await?
        .into_iter()
        .collect())
}

/// テナントのメンバーがそのプロジェクトに入れるか。プロジェクトに入れる人の決まりは、
/// すべてこの関数を通す（TASK-501）。`role` は、そのプロジェクトが属するテナントでのロール。
///
/// - オーナーは、他人の個人プロジェクトも含めて全部に入れる
/// - テナント `Admin` は、継承や載っているかに関わらず、共有プロジェクトの全部に入れる（TASK-733）
/// - `project_members` に載っている人は、載った役で入れる
/// - 共有プロジェクトがテナントのメンバーを継承する（`inherit_tenant_members` が真）なら、
///   載っていないテナントのメンバーも入れる。載せても他の人は外れない
/// - 継承しないなら、`Member` と `Viewer` は載っている人だけが入れる
/// - 個人プロジェクト（Inbox）は継承の対象外で、テナント `Admin` にも開かない。作成時には本人が
///   `project_members` に入る（`my_tasks::seed_personal_project_defaults`）が、テナントメンバーの
///   削除や利用者の削除でその行は消えうるため、行の有無に頼らず持ち主の有無で閉じる
pub fn tenant_member_can_enter(
    project: &projects::Model,
    role: &TenantRole,
    user_id: Uuid,
    listed_in_project: bool,
) -> bool {
    can_enter(
        role,
        project.personal_owner_id,
        project.inherit_tenant_members,
        user_id,
        listed_in_project,
    )
}

fn can_enter(
    role: &TenantRole,
    personal_owner_id: Option<Uuid>,
    inherit_tenant_members: bool,
    user_id: Uuid,
    listed_in_project: bool,
) -> bool {
    if role.is_owner() || listed_in_project {
        return true;
    }
    match personal_owner_id {
        Some(owner) => owner == user_id,
        None => inherit_tenant_members || role.can_administer(),
    }
}

/// 要求 1 回分の所属と 2FA の射影（TASK-642）。テナント・在籍・指定プロジェクト・
/// 明示所属・2FA を 1 本の SELECT（同一スナップショット）で取る。判定の順序は呼び出し側が持つ。
#[derive(Debug, Clone)]
pub struct TenantAccessSnapshot {
    /// 要求した利用者のこのテナントでのロール。所属行が無ければ `None`
    pub role: Option<TenantRole>,
    pub require_2fa: bool,
    /// 指定したプロジェクトが（どのテナントにでも）実在するときだけ `Some`
    pub project: Option<ProjectAccessFacts>,
    /// `login_session::user_satisfies_2fa` と同じ条件（TOTP 有効かつ検証済み、またはパスキー）
    pub satisfies_2fa: bool,
}

#[derive(Debug, Clone)]
pub struct ProjectAccessFacts {
    /// プロジェクトが要求のテナントに属するか。別テナントの明示 guest と無関係者を区別する
    pub in_tenant: bool,
    personal_owner_id: Option<Uuid>,
    inherit_tenant_members: bool,
    /// `project_members` に明示指定があるか
    pub listed: bool,
}

impl ProjectAccessFacts {
    /// [`tenant_member_can_enter`] と同じ決まり
    pub fn tenant_member_can_enter(&self, role: &TenantRole, user_id: Uuid) -> bool {
        can_enter(
            role,
            self.personal_owner_id,
            self.inherit_tenant_members,
            user_id,
            self.listed,
        )
    }

    /// [`is_shared_project_explicit_member`] と同じ決まり
    pub fn is_shared_explicit_member(&self) -> bool {
        self.listed && !self.is_personal()
    }

    /// 個人プロジェクト（Inbox）か。持ち主がいることがその印
    pub fn is_personal(&self) -> bool {
        self.personal_owner_id.is_some()
    }
}

/// [`TenantAccessSnapshot`] を取る。テナントが無ければ `None`。
/// `totp_enabled` は認証時に読んだ利用者行の値（users を読み直さない）。
pub async fn tenant_access_snapshot<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
    totp_enabled: bool,
) -> Result<Option<TenantAccessSnapshot>, AppError> {
    use sea_orm::{DbBackend, Statement};
    // LEFT JOIN は指定 ID だけで結び、テナント一致は別の真偽で返す
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            r#"SELECT (SELECT tm.role FROM tenant_members tm
                 WHERE tm.tenant_id = t.id AND tm.user_id = $2) AS role,
                t.require_2fa,
                p.id AS project_id,
                p.tenant_id = t.id AS project_in_tenant,
                p.personal_owner_id, p.inherit_tenant_members,
                EXISTS (SELECT 1 FROM project_members pm
                        WHERE pm.project_id = p.id AND pm.user_id = $2) AS listed,
                (($4 AND EXISTS (SELECT 1 FROM totp_credentials tc
                                 WHERE tc.user_id = $2 AND tc.is_verified))
                 OR EXISTS (SELECT 1 FROM passkeys pk WHERE pk.user_id = $2)) AS satisfies_2fa
            FROM tenants t
            LEFT JOIN projects p ON p.id = $3
            WHERE t.id = $1"#,
            [
                tenant_id.into(),
                user_id.into(),
                project_id.into(),
                totp_enabled.into(),
            ],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let project = match row.try_get::<Option<Uuid>>("", "project_id")? {
        Some(_) => Some(ProjectAccessFacts {
            in_tenant: row.try_get("", "project_in_tenant")?,
            personal_owner_id: row.try_get("", "personal_owner_id")?,
            inherit_tenant_members: row.try_get("", "inherit_tenant_members")?,
            listed: row.try_get("", "listed")?,
        }),
        None => None,
    };
    Ok(Some(TenantAccessSnapshot {
        role: row.try_get("", "role")?,
        require_2fa: row.try_get("", "require_2fa")?,
        project,
        satisfies_2fa: row.try_get("", "satisfies_2fa")?,
    }))
}

/// 認可を受ける主体。認証時に読んだ利用者行の値をそのまま渡す。
#[derive(Clone, Copy, Debug)]
pub struct AccessSubject {
    pub user_id: Uuid,
    pub is_bot: bool,
    pub totp_enabled: bool,
}

/// セッションと PAT の双方が通る唯一の所属判定。所属と 2FA は
/// [`tenant_access_snapshot`] の 1 往復で取り、判定の順序はここで保つ。
/// PAT の束縛は認証情報を持つ呼び出し側（handler）が先に見る。
///
/// project にだけ参加しテナントに参加しない客分（project-only guest）は、
/// 名指しされたプロジェクトの中だけ通る。名指しの無いテナント全体の口は 403
/// （docs/dev/design/tenant-project-authz.md の「継承と明示」）。
///
/// 所属があっても、テナントが 2FA を強制していて利用者が 2FA を満たさなければ 403
/// （`2fa-setup-required`）。強制前に得たセッション・PAT・Device Token もここで止める。
/// BOT は強制の対象から外す（TOTP もパスキーも持てない）。
pub async fn authorize_tenant<C: DbConn>(
    db: &C,
    subject: AccessSubject,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<TenantAccessSnapshot, AppError> {
    let db = db.conn();
    let snapshot = tenant_access_snapshot(
        db,
        subject.user_id,
        tenant_id,
        project_id,
        subject.totp_enabled,
    )
    .await?
    .ok_or(AppError::NotFound)?;
    // 2FA は所属が決まった後に見る（無関係な利用者へテナントの強制設定を漏らさない）
    check_tenant_membership(&snapshot, subject.user_id, project_id)?;
    if snapshot.require_2fa && !subject.is_bot && !snapshot.satisfies_2fa {
        return Err(AppError::ForbiddenDetail("2fa-setup-required".into()));
    }
    Ok(snapshot)
}

/// 所属判定（オーナー・テナントメンバー・客分）。順序と 403 / 404 の境界は従来と同じ。
fn check_tenant_membership(
    snapshot: &TenantAccessSnapshot,
    user_id: Uuid,
    project_id: Option<Uuid>,
) -> Result<(), AppError> {
    // 指定プロジェクトが要求のテナントに無ければ 404
    let project_in_tenant = || {
        snapshot
            .project
            .as_ref()
            .filter(|project| project.in_tenant)
            .ok_or(AppError::NotFound)
    };
    // テナントに入れるのはメンバーだけ。プロジェクト単位の絞り込みはその内側で行う。
    // この 403 だけ理由を名指しする: メンバー行が無い状態は、データ側の
    // 不整合 (tenant_members の欠落) でも起きるため、一般の 403
    // (プロジェクト非公開・スコープ不足) と見分けられないと「PAT が全 API で 403」の
    // 原因へ利用者が辿り着けない。権限は一切広げない — status は 403 のまま、body の
    // message だけを tenant-membership-missing にする
    let Some(role) = &snapshot.role else {
        // project-only の客分: テナントに行が無くても、名指しされたプロジェクトの
        // `project_members` に明示指定があればそのプロジェクトの中だけ通す。
        // 「メンバー未指定＝テナント全体に開放」の規則はテナントメンバー限りなので
        // 公開規則ではなく明示指定だけを見る。個人プロジェクト（Inbox）の自動生成行は
        // 客分の口にならない（`is_shared_project_explicit_member` の doc）。
        // 存在探りを許さないため、明示指定の確認をプロジェクト実在確認より先に行う
        // （無関係な利用者への応答は従来どおり 403 のまま変わらない）
        if project_id.is_some()
            && snapshot
                .project
                .as_ref()
                .is_some_and(|project| project.is_shared_explicit_member())
        {
            project_in_tenant()?;
            return Ok(());
        }
        return Err(AppError::ForbiddenDetail(
            "tenant-membership-missing".into(),
        ));
    };

    if project_id.is_none() {
        return Ok(());
    }
    if project_in_tenant()?.tenant_member_can_enter(role, user_id) {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

/// 「この要求の頭で、この利用者がこのテナントのこのプロジェクトに入れた」ことの証明。
///
/// 作れるのは [`ProjectAccess::authorize`] が `Ok` を返したときだけ（フィールドは非公開で、
/// ほかの作り方は足さない）。PAT の束縛は呼び出し側（handler の extractor）が先に見る。
/// 証明するのは判定した時点の所属で、後の時点の権限は保証しない。ロックの中で
/// 見直す必要のある処理は自分で見直す。
#[derive(Debug, Clone)]
pub struct ProjectAccess {
    tenant_id: TenantId,
    project_id: ProjectId,
    user_id: Uuid,
    is_tenant_owner: bool,
}

impl ProjectAccess {
    pub async fn authorize<C: DbConn>(
        db: &C,
        subject: AccessSubject,
        tenant_id: TenantId,
        project_id: ProjectId,
    ) -> Result<Self, AppError> {
        let db = db.conn();
        let snapshot =
            authorize_tenant(db, subject, tenant_id.into(), Some(project_id.into())).await?;
        Ok(Self {
            tenant_id,
            project_id,
            user_id: subject.user_id,
            is_tenant_owner: snapshot.role.is_some_and(|role| role.is_owner()),
        })
    }

    pub fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    pub fn project_id(&self) -> ProjectId {
        self.project_id
    }

    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    pub fn is_tenant_owner(&self) -> bool {
        self.is_tenant_owner
    }
}

/// 公開読み取りの追加設定。公開が効いているときだけ返る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicOptions {
    pub attachments: bool,
    pub reviews: bool,
}

/// 公開読み取りを求める入口の種類。失敗時の応答と追加設定の要否が変わる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadKind {
    /// 通常の公開対象 GET。匿名で実在する非公開は 401。
    Standard,
    /// 添付一覧・詳細・content。公開時は `public_attachments` が要る。
    Attachments,
    /// レビューの読み取り。公開時は `public_reviews` が要る。
    Reviews,
    /// `/public` の逆引き。所属者にも公開必須で、非公開は 404。
    Lookup,
}

/// 要求 1 回分の読み取り権限。所属で通ったか、公開で通ったかを区別する。
#[derive(Debug, Clone)]
pub struct ProjectRead {
    tenant_id: TenantId,
    project_id: ProjectId,
    viewer: ProjectReadViewer,
}

#[derive(Debug, Clone, Copy)]
enum ProjectReadViewer {
    Member { user_id: Uuid },
    Public { options: PublicOptions },
}

impl ProjectRead {
    pub fn tenant_id(&self) -> TenantId {
        self.tenant_id
    }

    pub fn project_id(&self) -> ProjectId {
        self.project_id
    }

    /// 所属で通ったときだけ利用者 ID を返す。公開で通ったときは `None`。
    pub fn user_id(&self) -> Option<Uuid> {
        match self.viewer {
            ProjectReadViewer::Member { user_id } => Some(user_id),
            ProjectReadViewer::Public { .. } => None,
        }
    }

    pub fn is_public(&self) -> bool {
        matches!(self.viewer, ProjectReadViewer::Public { .. })
    }

    pub fn public_options(&self) -> Option<PublicOptions> {
        match self.viewer {
            ProjectReadViewer::Public { options } => Some(options),
            ProjectReadViewer::Member { .. } => None,
        }
    }

    /// 添付のメタデータ・本文を読めるか。所属なら常に可、公開なら `public_attachments` が要る。
    pub fn can_read_attachments(&self) -> bool {
        match self.viewer {
            ProjectReadViewer::Member { .. } => true,
            ProjectReadViewer::Public { options } => options.attachments,
        }
    }

    /// レビューを読めるか。所属なら常に可、公開なら `public_reviews` が要る。
    pub fn can_read_reviews(&self) -> bool {
        match self.viewer {
            ProjectReadViewer::Member { .. } => true,
            ProjectReadViewer::Public { options } => options.reviews,
        }
    }
}

struct ProjectPublicRow {
    is_personal: bool,
    is_public: bool,
    public_attachments: bool,
    public_reviews: bool,
}

async fn project_public_row<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<Option<ProjectPublicRow>, AppError> {
    use sea_orm::{DbBackend, Statement};
    let row = db
        .conn()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            r#"SELECT p.personal_owner_id IS NOT NULL AS is_personal,
                (t.allow_public_projects AND p.is_public AND p.personal_owner_id IS NULL)
                    AS is_public,
                p.public_attachments, p.public_reviews
            FROM projects p JOIN tenants t ON t.id = p.tenant_id
            WHERE p.id = $1 AND p.tenant_id = $2"#,
            [project_id.into(), tenant_id.into()],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(ProjectPublicRow {
        is_personal: row.try_get("", "is_personal")?,
        is_public: row.try_get("", "is_public")?,
        public_attachments: row.try_get("", "public_attachments")?,
        public_reviews: row.try_get("", "public_reviews")?,
    }))
}

/// そのプロジェクトが公開されているか。公開が効いていれば [`PublicOptions`] を返す。
/// 実在する非公開（個人プロジェクトを含む）は `None`、存在しない・別テナントは `NotFound`。
pub async fn project_is_public<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<Option<PublicOptions>, AppError> {
    let row = project_public_row(db, tenant_id, project_id)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok(row.is_public.then_some(PublicOptions {
        attachments: row.public_attachments,
        reviews: row.public_reviews,
    }))
}

fn public_read(tenant_id: Uuid, project_id: Uuid, options: PublicOptions) -> ProjectRead {
    ProjectRead {
        tenant_id: tenant_id.into(),
        project_id: project_id.into(),
        viewer: ProjectReadViewer::Public { options },
    }
}

async fn public_project_read<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    kind: ReadKind,
) -> Result<Option<ProjectRead>, AppError> {
    let Some(row) = project_public_row(db, tenant_id, project_id).await? else {
        return Ok(None);
    };
    if !row.is_public {
        return Ok(None);
    }
    let options = PublicOptions {
        attachments: row.public_attachments,
        reviews: row.public_reviews,
    };
    let allowed = match kind {
        ReadKind::Standard | ReadKind::Lookup => true,
        ReadKind::Attachments => options.attachments,
        ReadKind::Reviews => options.reviews,
    };
    Ok(allowed.then(|| public_read(tenant_id, project_id, options)))
}

/// 読み取りの認可。所属（`authorize_tenant` と同じ判定）を先に見て、所属判定だけで
/// 拒否された人と匿名だけ公開を調べる。認証・スコープ・束縛・2FA の拒否は公開で覆さない。
///
/// - 匿名相当: 通常 GET は実在する共有プロジェクトの非公開なら 401、存在しない・個人は 404。
///   添付・レビュー・逆引きは非公開なら 404。
/// - 認証済み: 所属で通れば従来どおり。所属拒否は公開が効いていれば公開で通し、
///   効いていなければ元の 403 を返す（逆引きは 404）。
/// - `/public`（[`ReadKind::Lookup`]）は所属者にも公開必須。追加設定は見ない。
pub async fn authorize_project_read<C: DbConn>(
    db: &C,
    subject: Option<AccessSubject>,
    tenant_id: Uuid,
    project_id: Uuid,
    kind: ReadKind,
) -> Result<ProjectRead, AppError> {
    let db = db.conn();
    match subject {
        Some(subject) => {
            let snapshot = tenant_access_snapshot(
                db,
                subject.user_id,
                tenant_id,
                Some(project_id),
                subject.totp_enabled,
            )
            .await?
            .ok_or(AppError::NotFound)?;
            match check_tenant_membership(&snapshot, subject.user_id, Some(project_id)) {
                Ok(()) => {
                    if snapshot.require_2fa && !subject.is_bot && !snapshot.satisfies_2fa {
                        return Err(AppError::ForbiddenDetail("2fa-setup-required".into()));
                    }
                    if kind == ReadKind::Lookup {
                        return public_project_read(db, tenant_id, project_id, ReadKind::Lookup)
                            .await?
                            .ok_or(AppError::NotFound);
                    }
                    Ok(ProjectRead {
                        tenant_id: tenant_id.into(),
                        project_id: project_id.into(),
                        viewer: ProjectReadViewer::Member {
                            user_id: subject.user_id,
                        },
                    })
                }
                Err(err @ (AppError::Forbidden | AppError::ForbiddenDetail(_))) => {
                    // 2FA は所属が決まった後に見る。ここは所属で拒否された人なので、
                    // 公開の判定へ進める（無関係な利用者へ強制設定を漏らさない）
                    let Some(row) = project_public_row(db, tenant_id, project_id).await? else {
                        // 逆引きは 404。通常 GET は元の 403（存在を隠す境界を維持する）。
                        return if kind == ReadKind::Lookup {
                            Err(AppError::NotFound)
                        } else {
                            Err(err)
                        };
                    };
                    if !row.is_public {
                        // 非公開なら通常は元の 403、逆引きは 404。
                        return if kind == ReadKind::Lookup {
                            Err(AppError::NotFound)
                        } else {
                            Err(err)
                        };
                    }
                    let options = PublicOptions {
                        attachments: row.public_attachments,
                        reviews: row.public_reviews,
                    };
                    let allowed = match kind {
                        ReadKind::Standard | ReadKind::Lookup => true,
                        ReadKind::Attachments => options.attachments,
                        ReadKind::Reviews => options.reviews,
                    };
                    if allowed {
                        Ok(public_read(tenant_id, project_id, options))
                    } else {
                        // 公開はされているが追加設定が無効な添付・レビューは 404。
                        Err(AppError::NotFound)
                    }
                }
                Err(err) => Err(err),
            }
        }
        None => {
            let Some(row) = project_public_row(db, tenant_id, project_id).await? else {
                return Err(AppError::NotFound);
            };
            if kind == ReadKind::Standard {
                if row.is_personal {
                    return Err(AppError::NotFound);
                }
                if !row.is_public {
                    return Err(AppError::Unauthorized);
                }
                return Ok(public_read(
                    tenant_id,
                    project_id,
                    PublicOptions {
                        attachments: row.public_attachments,
                        reviews: row.public_reviews,
                    },
                ));
            }
            public_project_read(db, tenant_id, project_id, kind)
                .await?
                .ok_or(AppError::NotFound)
        }
    }
}

/// 単一プロジェクトの所属と 2FA の判定を、横断一覧に必要な集合へ適用する。
/// トークンの束縛は認証情報を持つ呼び出し側で適用する。
pub async fn accessible_projects_across_tenants<C: DbConn>(
    db: &C,
    user_id: Uuid,
) -> Result<(Vec<projects::Model>, HashMap<Uuid, tenants::Model>), AppError> {
    let db = db.conn();
    let tenant_memberships = tenant_members::Entity::find()
        .filter(tenant_members::Column::UserId.eq(user_id))
        .select_only()
        .column(tenant_members::Column::TenantId);
    let roles: HashMap<Uuid, TenantRole> = tenant_memberships
        .clone()
        .column(tenant_members::Column::Role)
        .into_tuple::<(Uuid, TenantRole)>()
        .all(db)
        .await?
        .into_iter()
        .collect();

    let project_memberships = project_members::Entity::find()
        .filter(project_members::Column::UserId.eq(user_id))
        .select_only()
        .column(project_members::Column::ProjectId);
    let explicit: HashSet<_> = project_memberships
        .clone()
        .into_tuple::<Uuid>()
        .all(db)
        .await?
        .into_iter()
        .collect();

    let shared_projects = projects::Entity::find()
        .filter(projects::Column::PersonalOwnerId.is_null())
        .filter(projects::Column::Id.in_subquery(project_memberships.into_query()));
    let related_tenants = Condition::any()
        .add(tenants::Column::Id.in_subquery(tenant_memberships.into_query()))
        .add(
            tenants::Column::Id.in_subquery(
                shared_projects
                    .clone()
                    .select_only()
                    .column(projects::Column::TenantId)
                    .into_query(),
            ),
        );
    let mut tenants: HashMap<_, _> = tenants::Entity::find()
        .filter(related_tenants)
        .all(db)
        .await?
        .into_iter()
        .map(|tenant| (tenant.id, tenant))
        .collect();

    if tenants.values().any(|tenant| tenant.require_2fa) {
        let is_bot = users::Entity::find_by_id(user_id)
            .one(db)
            .await?
            .is_some_and(|user| user.is_bot());
        if !is_bot && !crate::login_session::user_satisfies_2fa(db, user_id).await? {
            tenants.retain(|_, tenant| !tenant.require_2fa);
        }
    }
    if tenants.is_empty() {
        return Ok((Vec::new(), tenants));
    }

    let owned_or_member = tenants
        .values()
        .filter(|tenant| roles.contains_key(&tenant.id))
        .map(|tenant| tenant.id)
        .collect::<Vec<_>>();
    let projects = projects::Entity::find()
        .filter(
            Condition::any()
                .add(Expr::cust_with_values(
                    "tenant_id = ANY($1)",
                    [owned_or_member],
                ))
                .add(
                    projects::Column::Id.in_subquery(
                        shared_projects
                            .select_only()
                            .column(projects::Column::Id)
                            .into_query(),
                    ),
                ),
        )
        .all(db)
        .await?
        .into_iter()
        .filter(|project| {
            let Some(tenant) = tenants.get(&project.tenant_id) else {
                return false;
            };
            let listed = explicit.contains(&project.id);
            match roles.get(&tenant.id) {
                Some(role) => tenant_member_can_enter(project, role, user_id, listed),
                None => !project.is_personal() && listed,
            }
        })
        .collect();
    Ok((projects, tenants))
}

/// テナントのメンバーとしてそのプロジェクトに入れるか。決まりは [`tenant_member_can_enter`] にある。
///
/// ファイル ID だけで引ける配信経路があるため、所属もここで確かめる。`tenant_id` の
/// メンバーでない人（ゲストを含む）と、`tenant_id` に無いプロジェクトは `false`。
pub async fn can_access_project<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let db = db.conn();
    match tenant_role(db, tenant_id, user_id).await? {
        Some(role) => role_can_access_project(db, tenant_id, &role, project_id, user_id).await,
        None => Ok(false),
    }
}

/// プロジェクトに所属者として入れるか。[`can_access_project`] に、テナントに居ない
/// プロジェクトだけのゲスト（[`is_shared_project_explicit_member`]）を足したもの
pub async fn can_enter_project<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let db = db.conn();
    Ok(
        can_access_project(db, tenant_id, project_id, user_id).await?
            || is_shared_project_explicit_member(db, project_id, user_id).await?,
    )
}

/// [`can_access_project`] の、`tenant_id` でのロールを読み込み済みの呼び出し側向け。
pub async fn role_can_access_project<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    role: &TenantRole,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<bool, AppError> {
    let Some(project) = projects::Entity::find_by_id(project_id)
        .filter(projects::Column::TenantId.eq(tenant_id))
        .one(db)
        .await?
    else {
        return Ok(false);
    };
    let listed = is_project_member(db, project_id, user_id).await?;
    Ok(tenant_member_can_enter(&project, role, user_id, listed))
}

/// そのプロジェクトのタスクに担当者として指定できる利用者。
///
/// 判定規則は [`require_project_access`] と同じ [`tenant_member_can_enter`]。
/// 1 人ずつ問い合わせると人数分のクエリになるため、候補一覧はここで集合として返す。
///
/// **テナントに入れることは呼び出し側で確認済みの前提。**
pub async fn assignable_user_ids<C: DbConn>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
) -> Result<Vec<Uuid>, AppError> {
    let db = db.conn();
    let Some(project) = projects::Entity::find_by_id(project_id).one(db).await? else {
        return Ok(Vec::new());
    };

    // このプロジェクトに明示指定されている利用者。入れるかは tenant_member_can_enter が決める
    let named: HashSet<Uuid> = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .select_only()
        .column(project_members::Column::UserId)
        .into_tuple::<Uuid>()
        .all(db)
        .await?
        .into_iter()
        .collect();

    let members: Vec<(Uuid, TenantRole)> = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .select_only()
        .column(tenant_members::Column::UserId)
        .column(tenant_members::Column::Role)
        .into_tuple()
        .all(db)
        .await?;

    let mut ids = Vec::with_capacity(members.len());
    for (user_id, role) in members {
        if role.is_owner() {
            // オーナーはプロジェクト指定に関係なく可（require_project_access と同じ）。並びは先頭
            ids.insert(0, user_id);
        } else if tenant_member_can_enter(&project, &role, user_id, named.contains(&user_id)) {
            ids.push(user_id);
        }
    }
    Ok(ids)
}

/// 候補プロジェクトのうち、そのユーザーに見えるものを返す。
///
/// [`can_access_project`] をプロジェクトごとに呼ぶと件数分のクエリが出るため、
/// 一覧系ではこちらを使う。`tenant_id` のメンバーでない人には空を返し、
/// 別のテナントのプロジェクトは候補にあっても外す。
pub async fn visible_project_ids<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    candidate_ids: Vec<Uuid>,
    user_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    if candidate_ids.is_empty() {
        return Ok(HashSet::new());
    }

    let candidates = projects::Entity::find()
        .filter(projects::Column::Id.is_in(candidate_ids))
        .all(db)
        .await?;
    visible_among_projects(db, tenant_id, &candidates, user_id).await
}

/// 読み込み済みのプロジェクトのうち、そのユーザーに見えるものを返す。決まりは
/// [`visible_project_ids`] と同じで、プロジェクトの行を読み直さない（呼び出し側で読んだ行を使う）。
pub async fn visible_among_projects<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    candidates: &[projects::Model],
    user_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }

    let Some(role) = tenant_role(db, tenant_id, user_id).await? else {
        return Ok(HashSet::new());
    };

    // 自分が指定されているもの
    let mine: HashSet<Uuid> = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.is_in(candidates.iter().map(|p| p.id)))
        .filter(project_members::Column::UserId.eq(user_id))
        .select_only()
        .column(project_members::Column::ProjectId)
        .into_tuple::<Uuid>()
        .all(db)
        .await?
        .into_iter()
        .collect();

    // 決まりは 1 件ずつの判定と同じ tenant_member_can_enter で見る
    Ok(candidates
        .iter()
        .filter(|project| {
            project.tenant_id == tenant_id
                && tenant_member_can_enter(project, &role, user_id, mine.contains(&project.id))
        })
        .map(|project| project.id)
        .collect())
}

/// オーナーかテナントメンバーとして入れるプロジェクトの `(tenant_id, project_id)`（通知の視界。TASK-645）。
///
/// [`tenant_member_can_enter`] と同じ決まり（オーナー・明示所属・個人プロジェクトの本人・継承・
/// 共有プロジェクトのテナント `Admin`）を SQL に移したもの。決まりを変えるときは両方を直す。project-only の客分は含めない。
/// 2FA を強制するテナントは、本人が 2FA（`totp_enabled` かつ検証済み TOTP、またはパスキー）を
/// 満たすまで外す。BOT の例外は設けない（通知一覧の従来の扱い）。1 往復で返す。
pub async fn owned_or_member_visible_projects<C: ConnectionTrait>(
    db: &C,
    user_id: Uuid,
    totp_enabled: bool,
) -> Result<Vec<(Uuid, Uuid)>, AppError> {
    use sea_orm::{DbBackend, Statement};
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            r#"SELECT p.tenant_id, p.id
            FROM tenants t
            JOIN projects p ON p.tenant_id = t.id
            WHERE EXISTS (SELECT 1 FROM tenant_members tm
                          WHERE tm.tenant_id = t.id AND tm.user_id = $1)
              AND (NOT t.require_2fa
                   OR ($2 AND EXISTS (SELECT 1 FROM totp_credentials tc
                                      WHERE tc.user_id = $1 AND tc.is_verified))
                   OR EXISTS (SELECT 1 FROM passkeys pk WHERE pk.user_id = $1))
              AND (EXISTS (SELECT 1 FROM tenant_members tm
                           WHERE tm.tenant_id = t.id AND tm.user_id = $1 AND tm.role = 'Owner')
                   OR EXISTS (SELECT 1 FROM project_members pm
                              WHERE pm.project_id = p.id AND pm.user_id = $1)
                   OR p.personal_owner_id = $1
                   OR (p.personal_owner_id IS NULL
                       AND (p.inherit_tenant_members
                            OR EXISTS (SELECT 1 FROM tenant_members tm
                                       WHERE tm.tenant_id = t.id AND tm.user_id = $1
                                         AND tm.role = 'Admin'))))"#,
            [user_id.into(), totp_enabled.into()],
        ))
        .await?;
    rows.into_iter()
        .map(|row| Ok((row.try_get("", "tenant_id")?, row.try_get("", "id")?)))
        .collect()
}

/// そのプロジェクトに入れるテナントのメンバーの全体（オーナーとテナント `Admin` を含む）。
///
/// 通知やメンションの宛先を絞るために使う。決まりは [`tenant_member_can_enter`]。
pub async fn project_accessible_user_ids<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<HashSet<Uuid>, AppError> {
    let Some(project) = projects::Entity::find_by_id(project_id).one(db).await? else {
        return Ok(HashSet::new());
    };

    let tenant_roles: Vec<(Uuid, TenantRole)> = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(project.tenant_id))
        .select_only()
        .column(tenant_members::Column::UserId)
        .column(tenant_members::Column::Role)
        .into_tuple()
        .all(db)
        .await?;

    let members: HashSet<Uuid> = project_members::Entity::find()
        .filter(project_members::Column::ProjectId.eq(project_id))
        .select_only()
        .column(project_members::Column::UserId)
        .into_tuple::<Uuid>()
        .all(db)
        .await?
        .into_iter()
        .collect();
    // テナントから外れた人の行は残る（`tenant_members::remove_member`）ので、宛先はテナントの
    // メンバーから選ぶ。入れるかは tenant_member_can_enter が決める
    let mut ids: HashSet<Uuid> = tenant_roles
        .into_iter()
        .filter(|(user_id, role)| {
            tenant_member_can_enter(&project, role, *user_id, members.contains(user_id))
        })
        .map(|(user_id, _)| user_id)
        .collect();
    // 個人プロジェクトに本人の行が無い時は、テナントの在籍を問わず本人を宛先にする（従来どおり）
    if members.is_empty() {
        ids.extend(project.personal_owner_id);
    }
    Ok(ids)
}

/// **指定した利用者**がそのプロジェクトに入れるかを確認する。
///
/// リクエスト元自身の認可は `AuthUser::ensure_tenant_access` が同じ判定を含んでいるので、
/// ここを重ねて呼ぶ必要はない。担当者の追加など、自分以外を検証するときだけ使う。
pub async fn require_project_access<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    if can_access_project(db, tenant_id, project_id, user_id).await? {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

/// **指定した利用者**を担当者に足せるかを確認する。[`require_project_access`] に加えて、強制削除した
/// 利用者を拒否する。担当の行を足すのと同じトランザクションで、既存のタスクの行を取る前に呼ぶ
/// （[`crate::user_guard`]）。タスクの行の後で確かめるなら [`require_assignable_locked`] を使う。
pub async fn require_assignable<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let user = crate::user_guard::lock_user_ref(db, user_id).await?;
    require_assignable_locked(db, tenant_id, project_id, user.as_ref()).await
}

/// [`require_assignable`] のうち、ロックを取らない判定だけ。`user` には、同じトランザクションで
/// ロックを取った文が返した行だけを渡す。
pub async fn require_assignable_locked<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    project_id: Uuid,
    user: Option<&users::Model>,
) -> Result<(), AppError> {
    match user {
        Some(user) if !user.is_tombstone() => {
            require_project_access(db, tenant_id, project_id, user.id).await
        }
        _ => Err(AppError::Forbidden),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppError, ProjectAccessFacts, TenantAccessSnapshot, TenantRole, can_enter,
        check_tenant_membership,
    };
    use uuid::Uuid;

    fn snapshot(
        role: Option<TenantRole>,
        project: Option<ProjectAccessFacts>,
    ) -> TenantAccessSnapshot {
        TenantAccessSnapshot {
            role,
            require_2fa: false,
            project,
            satisfies_2fa: false,
        }
    }

    fn project(
        in_tenant: bool,
        personal_owner_id: Option<Uuid>,
        inherit_tenant_members: bool,
        listed: bool,
    ) -> Option<ProjectAccessFacts> {
        Some(ProjectAccessFacts {
            in_tenant,
            personal_owner_id,
            inherit_tenant_members,
            listed,
        })
    }

    #[test]
    fn membership_keeps_the_403_and_404_boundaries() {
        let me = Uuid::from_u128(1);
        let pid = Some(Uuid::from_u128(9));
        let check = |s: TenantAccessSnapshot| check_tenant_membership(&s, me, pid);

        // オーナーでも、別テナントのプロジェクトは 404
        assert!(matches!(
            check(snapshot(
                Some(TenantRole::Owner),
                project(false, None, true, false)
            )),
            Err(AppError::NotFound)
        ));
        assert!(
            check(snapshot(
                Some(TenantRole::Owner),
                project(true, None, false, false)
            ))
            .is_ok()
        );

        // テナントに行が無い: 共有プロジェクトの明示のメンバーだけ通る
        assert!(check(snapshot(None, project(true, None, false, true))).is_ok());
        // 個人プロジェクトの行は客分の口にならない
        assert!(matches!(
            check(snapshot(None, project(true, Some(me), false, true))),
            Err(AppError::ForbiddenDetail(d)) if d == "tenant-membership-missing"
        ));
        // 無関係な利用者には、プロジェクトの有無より先に 403
        assert!(matches!(
            check(snapshot(None, None)),
            Err(AppError::ForbiddenDetail(d)) if d == "tenant-membership-missing"
        ));

        // テナントのメンバー: 継承なし・未指定は 403、継承ありは通る
        assert!(matches!(
            check(snapshot(
                Some(TenantRole::Member),
                project(true, None, false, false)
            )),
            Err(AppError::Forbidden)
        ));
        assert!(
            check(snapshot(
                Some(TenantRole::Member),
                project(true, None, true, false)
            ))
            .is_ok()
        );
        // テナント Admin: 継承なしでも通る。他人の個人プロジェクトは 403、別テナントは 404
        let admin = |project| check(snapshot(Some(TenantRole::Admin), project));
        assert!(admin(project(true, None, false, false)).is_ok());
        assert!(matches!(
            admin(project(true, Some(Uuid::from_u128(2)), true, false)),
            Err(AppError::Forbidden)
        ));
        assert!(matches!(
            admin(project(false, None, true, false)),
            Err(AppError::NotFound)
        ));
        // プロジェクトの名指しが無ければ、メンバーは通り、行の無い人は 403
        assert!(
            check_tenant_membership(&snapshot(Some(TenantRole::Member), None), me, None).is_ok()
        );
        assert!(check_tenant_membership(&snapshot(None, None), me, None).is_err());
    }

    /// ロール × プロジェクトの種類の全部。載っている人はどれにも入れる。
    #[test]
    fn can_enter_covers_every_role_and_kind_of_project() {
        use TenantRole::{Admin, Member, Owner, Viewer};
        let me = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        let kinds = [
            ("共有・継承あり", None, true),
            ("共有・継承なし", None, false),
            ("自分の Inbox", Some(me), false),
            ("他人の Inbox", Some(other), false),
            // 継承の列が真でも Inbox は開かない
            ("他人の Inbox（継承の列が真）", Some(other), true),
        ];
        for (role, unlisted) in [
            (Owner, [true, true, true, true, true]),
            (Admin, [true, true, true, false, false]),
            (Member, [true, false, true, false, false]),
            (Viewer, [true, false, true, false, false]),
        ] {
            for ((kind, personal_owner_id, inherit), expected) in kinds.into_iter().zip(unlisted) {
                let enters = |listed| can_enter(&role, personal_owner_id, inherit, me, listed);
                assert_eq!(enters(false), expected, "{role:?} {kind}");
                assert!(enters(true), "{role:?} {kind} に載っている");
            }
        }
    }
}
