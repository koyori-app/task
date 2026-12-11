//! プロジェクトの連携行（`forge_integrations`）の読み書き。
//!
//! GitHub・Forgejo・GitLab の連携行は 1 つの表にある。GitHub の Webhook は App 全体で 1 つの
//! 秘密鍵なので、`(repo_owner, repo_name)` だけで引くと同名の Forgejo 連携のプロジェクトへ
//! GitHub のイベントが入る。この表はここの関数からだけ引き、GitHub の経路は必ず
//! `host = 'github'` で絞る。

use sea_orm::sea_query::{Expr, ExprTrait, Func};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QuerySelect,
    Select, Statement, TransactionSession, TransactionTrait, prelude::DateTimeWithTimeZone,
    prelude::Uuid,
};

use entity::forge_integrations;

pub const GITHUB_HOST: &str = "github";
pub const GITHUB_HOST_URL: &str = "https://github.com";
pub const FORGEJO_HOST: &str = "forgejo";
pub use common::forge_repo::GITLAB_HOST;

/// GitHub App の連携行
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubIntegration {
    pub id: Uuid,
    pub project_id: Uuid,
    pub installation_id: i64,
    pub repo_owner: String,
    pub repo_name: String,
    pub access_token_enc: String,
    pub token_expires_at: DateTimeWithTimeZone,
    pub created_by: Uuid,
    pub created_at: DateTimeWithTimeZone,
}

/// Forgejo の連携行
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgejoIntegration {
    pub id: Uuid,
    pub project_id: Uuid,
    pub host_url: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub repo_id: i64,
    pub webhook_id: i64,
    pub webhook_secret_enc: String,
    pub created_by: Uuid,
    pub created_at: DateTimeWithTimeZone,
}

/// GitLab の連携行。列の組は Forgejo と同じで、`repo_owner` は入れ子の group を含む名前空間
/// （`group/sub`）、`repo_id` は GitLab の project id
#[derive(Clone, PartialEq, Eq)]
pub struct GitlabIntegration {
    pub id: Uuid,
    pub project_id: Uuid,
    pub host_url: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub repo_id: i64,
    pub webhook_id: i64,
    pub webhook_secret_enc: String,
    pub created_by: Uuid,
    pub created_at: DateTimeWithTimeZone,
}

// 暗号化した署名の token（`webhook_secret_enc`）はログや誤りの文へ出さない
impl std::fmt::Debug for GitlabIntegration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabIntegration")
            .field("id", &self.id)
            .field("project_id", &self.project_id)
            .field("host_url", &self.host_url)
            .field("repo_owner", &self.repo_owner)
            .field("repo_name", &self.repo_name)
            .field("repo_id", &self.repo_id)
            .field("webhook_id", &self.webhook_id)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Integration {
    Github(GithubIntegration),
    Forgejo(ForgejoIntegration),
    Gitlab(GitlabIntegration),
}

impl Integration {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Github(row) => row.id,
            Self::Forgejo(row) => row.id,
            Self::Gitlab(row) => row.id,
        }
    }

    pub fn project_id(&self) -> Uuid {
        match self {
            Self::Github(row) => row.project_id,
            Self::Forgejo(row) => row.project_id,
            Self::Gitlab(row) => row.project_id,
        }
    }

    pub fn host(&self) -> &'static str {
        match self {
            Self::Github(_) => GITHUB_HOST,
            Self::Forgejo(_) => FORGEJO_HOST,
            Self::Gitlab(_) => GITLAB_HOST,
        }
    }

    pub fn host_url(&self) -> &str {
        match self {
            Self::Github(_) => GITHUB_HOST_URL,
            Self::Forgejo(row) => &row.host_url,
            Self::Gitlab(row) => &row.host_url,
        }
    }

    pub fn repo_owner(&self) -> &str {
        match self {
            Self::Github(row) => &row.repo_owner,
            Self::Forgejo(row) => &row.repo_owner,
            Self::Gitlab(row) => &row.repo_owner,
        }
    }

    pub fn repo_name(&self) -> &str {
        match self {
            Self::Github(row) => &row.repo_name,
            Self::Forgejo(row) => &row.repo_name,
            Self::Gitlab(row) => &row.repo_name,
        }
    }

    pub fn created_by(&self) -> Uuid {
        match self {
            Self::Github(row) => row.created_by,
            Self::Forgejo(row) => row.created_by,
            Self::Gitlab(row) => row.created_by,
        }
    }
}

fn shape_error(model: &forge_integrations::Model) -> DbErr {
    DbErr::Custom(format!(
        "forge_integrations {} の列の組が host = '{}' と合わない",
        model.id, model.host
    ))
}

/// 列の組が合わない行はエラーにする（CHECK があるので通常は起きない）
impl TryFrom<forge_integrations::Model> for Integration {
    type Error = DbErr;

    fn try_from(model: forge_integrations::Model) -> Result<Self, DbErr> {
        match model.host.as_str() {
            GITHUB_HOST => match (
                model.installation_id,
                model.access_token_enc.clone(),
                model.token_expires_at,
            ) {
                (Some(installation_id), Some(access_token_enc), Some(token_expires_at))
                    if model.host_url == GITHUB_HOST_URL =>
                {
                    Ok(Self::Github(GithubIntegration {
                        id: model.id,
                        project_id: model.project_id,
                        installation_id,
                        repo_owner: model.repo_owner,
                        repo_name: model.repo_name,
                        access_token_enc,
                        token_expires_at,
                        created_by: model.created_by,
                        created_at: model.created_at,
                    }))
                }
                _ => Err(shape_error(&model)),
            },
            FORGEJO_HOST => match (
                model.repo_id,
                model.webhook_id,
                model.webhook_secret_enc.clone(),
            ) {
                (Some(repo_id), Some(webhook_id), Some(webhook_secret_enc)) => {
                    Ok(Self::Forgejo(ForgejoIntegration {
                        id: model.id,
                        project_id: model.project_id,
                        host_url: model.host_url,
                        repo_owner: model.repo_owner,
                        repo_name: model.repo_name,
                        repo_id,
                        webhook_id,
                        webhook_secret_enc,
                        created_by: model.created_by,
                        created_at: model.created_at,
                    }))
                }
                _ => Err(shape_error(&model)),
            },
            GITLAB_HOST => match (
                model.repo_id,
                model.webhook_id,
                model.webhook_secret_enc.clone(),
            ) {
                (Some(repo_id), Some(webhook_id), Some(webhook_secret_enc))
                    if !model.host_url.is_empty() =>
                {
                    Ok(Self::Gitlab(GitlabIntegration {
                        id: model.id,
                        project_id: model.project_id,
                        host_url: model.host_url,
                        repo_owner: model.repo_owner,
                        repo_name: model.repo_name,
                        repo_id,
                        webhook_id,
                        webhook_secret_enc,
                        created_by: model.created_by,
                        created_at: model.created_at,
                    }))
                }
                _ => Err(shape_error(&model)),
            },
            _ => Err(shape_error(&model)),
        }
    }
}

pub fn into_github(model: forge_integrations::Model) -> Result<GithubIntegration, DbErr> {
    match Integration::try_from(model)? {
        Integration::Github(row) => Ok(row),
        other => Err(DbErr::Custom(format!(
            "forge_integrations {} は GitHub の行ではない",
            other.id()
        ))),
    }
}

/// GitHub の行だけを引く問い合わせ。条件を足してから [`github_all`] / [`github_one`] に渡す
pub fn github() -> Select<forge_integrations::Entity> {
    forge_integrations::Entity::find().filter(forge_integrations::Column::Host.eq(GITHUB_HOST))
}

pub async fn github_all<C: ConnectionTrait>(
    db: &C,
    query: Select<forge_integrations::Entity>,
) -> Result<Vec<GithubIntegration>, DbErr> {
    query.all(db).await?.into_iter().map(into_github).collect()
}

pub async fn github_one<C: ConnectionTrait>(
    db: &C,
    query: Select<forge_integrations::Entity>,
) -> Result<Option<GithubIntegration>, DbErr> {
    query.one(db).await?.map(into_github).transpose()
}

/// プロジェクトの連携行（ホストを問わない）
pub async fn find_for_project<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<Integration>, DbErr> {
    forge_integrations::Entity::find()
        .filter(forge_integrations::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .map(Integration::try_from)
        .transpose()
}

/// プロジェクトの連携行を排他ロックして引く（ホストを問わない）
pub async fn lock_for_project<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<Integration>, DbErr> {
    forge_integrations::Entity::find()
        .filter(forge_integrations::Column::ProjectId.eq(project_id))
        .lock_exclusive()
        .one(db)
        .await?
        .map(Integration::try_from)
        .transpose()
}

/// 複数のプロジェクトの連携行を 1 回で引く。連携の無いプロジェクトは結果に入らない
pub async fn find_for_projects<C: ConnectionTrait>(
    db: &C,
    project_ids: &[Uuid],
) -> Result<Vec<Integration>, DbErr> {
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    forge_integrations::Entity::find()
        .filter(forge_integrations::Column::ProjectId.is_in(project_ids.iter().copied()))
        .all(db)
        .await?
        .into_iter()
        .map(Integration::try_from)
        .collect()
}

/// プロジェクトの GitHub の連携行。Forgejo と連携しているプロジェクトは `None`（未連携と同じ）
pub async fn find_github_for_project<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<GithubIntegration>, DbErr> {
    github_one(
        db,
        github().filter(forge_integrations::Column::ProjectId.eq(project_id)),
    )
    .await
}

/// GitHub の連携行を新しく作る `ActiveModel`。`host` / `host_url` はここで必ず埋める
#[allow(clippy::too_many_arguments)]
pub fn new_github(
    project_id: Uuid,
    installation_id: i64,
    repo_owner: &str,
    repo_name: &str,
    access_token_enc: String,
    token_expires_at: DateTimeWithTimeZone,
    created_by: Uuid,
    created_at: DateTimeWithTimeZone,
) -> forge_integrations::ActiveModel {
    forge_integrations::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        host: Set(GITHUB_HOST.to_owned()),
        host_url: Set(GITHUB_HOST_URL.to_owned()),
        installation_id: Set(Some(installation_id)),
        repo_owner: Set(repo_owner.to_owned()),
        repo_name: Set(repo_name.to_owned()),
        access_token_enc: Set(Some(access_token_enc)),
        token_expires_at: Set(Some(token_expires_at)),
        repo_id: Set(None),
        webhook_id: Set(None),
        webhook_secret_enc: Set(None),
        created_by: Set(created_by),
        created_at: Set(created_at),
    }
}

/// GitHub の連携行のリポジトリとインストールのトークンを書き換える。`created_by` /
/// `created_at` と `id` は変えない。`host = 'github'` の行だけを書き換え、書いた行数を返す
pub async fn update_github<C: ConnectionTrait>(
    db: &C,
    id: Uuid,
    installation_id: i64,
    repo_owner: &str,
    repo_name: &str,
    access_token_enc: String,
    token_expires_at: DateTimeWithTimeZone,
) -> Result<u64, DbErr> {
    Ok(forge_integrations::Entity::update_many()
        .set(forge_integrations::ActiveModel {
            installation_id: Set(Some(installation_id)),
            repo_owner: Set(repo_owner.to_owned()),
            repo_name: Set(repo_name.to_owned()),
            access_token_enc: Set(Some(access_token_enc)),
            token_expires_at: Set(Some(token_expires_at)),
            ..Default::default()
        })
        .filter(forge_integrations::Column::Id.eq(id))
        .filter(forge_integrations::Column::Host.eq(GITHUB_HOST))
        .exec(db)
        .await?
        .rows_affected)
}

pub fn into_forgejo(model: forge_integrations::Model) -> Result<ForgejoIntegration, DbErr> {
    match Integration::try_from(model)? {
        Integration::Forgejo(row) => Ok(row),
        Integration::Github(row) => Err(DbErr::Custom(format!(
            "forge_integrations {} は Forgejo の行ではない",
            row.id
        ))),
        Integration::Gitlab(row) => Err(DbErr::Custom(format!(
            "forge_integrations {} は Forgejo の行ではない",
            row.id
        ))),
    }
}

pub fn into_gitlab(model: forge_integrations::Model) -> Result<GitlabIntegration, DbErr> {
    match Integration::try_from(model)? {
        Integration::Gitlab(row) => Ok(row),
        other => Err(DbErr::Custom(format!(
            "forge_integrations {} は GitLab の行ではない",
            other.id()
        ))),
    }
}

/// Forgejo の行だけを引く問い合わせ
fn forgejo() -> Select<forge_integrations::Entity> {
    forge_integrations::Entity::find().filter(forge_integrations::Column::Host.eq(FORGEJO_HOST))
}

/// コードの抜粋の候補を引く問い合わせ。ホストの `owner/name` を大文字小文字を区別せずに比べる
/// （GitHub も Forgejo も区別しない）。利用者での絞り込みと件数の上限は呼び出し側が足す
pub fn by_repo_ci(
    host: &str,
    host_url: &str,
    owner: &str,
    name: &str,
) -> Select<forge_integrations::Entity> {
    let lower = |column: forge_integrations::Column| {
        Expr::expr(Func::lower(Expr::col((forge_integrations::Entity, column))))
    };
    forge_integrations::Entity::find()
        .filter(forge_integrations::Column::Host.eq(host))
        .filter(forge_integrations::Column::HostUrl.eq(host_url))
        .filter(lower(forge_integrations::Column::RepoOwner).eq(owner.to_lowercase()))
        .filter(lower(forge_integrations::Column::RepoName).eq(name.to_lowercase()))
}

/// プロジェクトの Forgejo の連携行。GitHub と連携しているプロジェクトは `None`（未連携と同じ）
pub async fn find_forgejo_for_project<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<ForgejoIntegration>, DbErr> {
    forgejo()
        .filter(forge_integrations::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .map(into_forgejo)
        .transpose()
}

/// Webhook の受信用。同じリポジトリを複数のプロジェクトが連携できるので複数返る
pub async fn find_forgejo_by_repo_id<C: ConnectionTrait>(
    db: &C,
    host_url: &str,
    repo_id: i64,
) -> Result<Vec<ForgejoIntegration>, DbErr> {
    forgejo()
        .filter(forge_integrations::Column::HostUrl.eq(host_url))
        .filter(forge_integrations::Column::RepoId.eq(repo_id))
        .all(db)
        .await?
        .into_iter()
        .map(into_forgejo)
        .collect()
}

/// 接続の世代（行の `id`）で引く。解除・繋ぎ直しの後は `None`
pub async fn find_forgejo_by_id<C: ConnectionTrait>(
    db: &C,
    id: Uuid,
) -> Result<Option<ForgejoIntegration>, DbErr> {
    forgejo()
        .filter(forge_integrations::Column::Id.eq(id))
        .one(db)
        .await?
        .map(into_forgejo)
        .transpose()
}

/// 同じリポジトリ（`host_url`, `repo_id`）の連携行が持つ hook の id。残った hook の掃除で使う
pub async fn forgejo_webhook_ids<C: ConnectionTrait>(
    db: &C,
    host_url: &str,
    repo_id: i64,
) -> Result<Vec<i64>, DbErr> {
    Ok(find_forgejo_by_repo_id(db, host_url, repo_id)
        .await?
        .into_iter()
        .map(|row| row.webhook_id)
        .collect())
}

/// 接続の世代を書き込みのトランザクションの中で確かめる。
///
/// `None` は世代を持たない経路（GitHub・手動リンク）で常に `true`。`Some(id)` はその行を
/// `FOR SHARE` で読み、あれば `true`。共有ロックはコミットまで持つので、解除と繋ぎ直し
/// （行の排他ロックと DELETE）は、この書き込みのコミットを待つ
pub async fn hold_generation<C: ConnectionTrait>(
    txn: &C,
    generation: Option<Uuid>,
) -> Result<bool, DbErr> {
    let Some(id) = generation else {
        return Ok(true);
    };
    Ok(forge_integrations::Entity::find_by_id(id)
        .lock_shared()
        .one(txn)
        .await?
        .is_some())
}

/// Forgejo の連携行を新しく作る `ActiveModel`。行の `id` が接続の世代になる
#[allow(clippy::too_many_arguments)]
pub fn new_forgejo(
    project_id: Uuid,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    repo_id: i64,
    webhook_id: i64,
    webhook_secret_enc: String,
    created_by: Uuid,
) -> forge_integrations::ActiveModel {
    forge_integrations::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        host: Set(FORGEJO_HOST.to_owned()),
        host_url: Set(host_url.to_owned()),
        installation_id: Set(None),
        repo_owner: Set(repo_owner.to_owned()),
        repo_name: Set(repo_name.to_owned()),
        access_token_enc: Set(None),
        token_expires_at: Set(None),
        repo_id: Set(Some(repo_id)),
        webhook_id: Set(Some(webhook_id)),
        webhook_secret_enc: Set(Some(webhook_secret_enc)),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
    }
}

/// 改名・移管で変わった owner / name を Forgejo の行に書き戻す（[`rename`]）
pub async fn rename_forgejo<C: TransactionTrait>(
    db: &C,
    id: Uuid,
    repo_owner: &str,
    repo_name: &str,
) -> Result<(), DbErr> {
    rename(db, id, FORGEJO_HOST, repo_owner, repo_name).await
}

/// 改名・移動で変わった名前空間と名前を GitLab の行に書き戻す（[`rename`]）
pub async fn rename_gitlab<C: TransactionTrait>(
    db: &C,
    id: Uuid,
    repo_owner: &str,
    repo_name: &str,
) -> Result<(), DbErr> {
    rename(db, id, GITLAB_HOST, repo_owner, repo_name).await
}

/// 連携行の名前を書き換え、同じ transaction で、そのプロジェクトのラウンド（`reviews`）と
/// PR の行（`forge_pull_requests`）の旧い名前も新しい名前へ移す。PR の行の head のリポジトリが
/// 旧い名前（同じリポジトリの枝）なら、それも移す（改名の後の配信が書く値と揃える）。
///
/// ラウンドと PR の行は名前で引く（`RepoRef` と、ラウンドと PR の行の結び付き）。連携行だけを
/// 変えると、改名の前のラウンドが今の連携先の視界から外れ、マージ可否と未解決の件数が変わる。
/// 移すのは、同じプロジェクト・同じホスト（`host` / `host_url`）・旧い名前の行だけで、別の
/// プロジェクトや別のホストの同名の行は巻き込まない。プロジェクトの連携は一度に一つなので、
/// 連携を繋ぎ直す前の同じリポジトリのラウンド（`integration_id` は `NULL`）も移る。新しい名前で
/// 同じ PR 番号（ラウンドは同じ回）の行が既にあれば、一意の制約に当たるので旧い行はそのまま残す
/// （`repo` の絞り込みで旧い名前を渡せば読める）。
///
/// 連携行は他のホストの行なら触らない。行をロックしてから旧い名前を読むので、同じ連携の
/// 改名が重なっても、移す元の名前を取り違えない。
async fn rename<C: TransactionTrait>(
    db: &C,
    id: Uuid,
    host: &str,
    repo_owner: &str,
    repo_name: &str,
) -> Result<(), DbErr> {
    let txn = db.begin().await?;
    let Some(row) = forge_integrations::Entity::find_by_id(id)
        .filter(forge_integrations::Column::Host.eq(host))
        .lock_exclusive()
        .one(&txn)
        .await?
    else {
        return Ok(());
    };
    if row.repo_owner == repo_owner && row.repo_name == repo_name {
        return Ok(());
    }
    forge_integrations::Entity::update_many()
        .set(forge_integrations::ActiveModel {
            repo_owner: Set(repo_owner.to_owned()),
            repo_name: Set(repo_name.to_owned()),
            ..Default::default()
        })
        .filter(forge_integrations::Column::Id.eq(id))
        .exec(&txn)
        .await?;
    let values = [
        repo_owner.into(),
        repo_name.into(),
        row.project_id.into(),
        row.host.clone().into(),
        row.host_url.clone().into(),
        row.repo_owner.clone().into(),
        row.repo_name.clone().into(),
    ];
    txn.execute_raw(Statement::from_sql_and_values(
        txn.get_database_backend(),
        "UPDATE reviews r SET repo_owner = $1, repo_name = $2
          WHERE r.project_id = $3 AND r.host = $4 AND r.host_url = $5
            AND r.repo_owner = $6 AND r.repo_name = $7
            AND NOT EXISTS (
                SELECT 1 FROM reviews n
                 WHERE n.project_id = r.project_id AND n.host = r.host AND n.host_url = r.host_url
                   AND n.repo_owner = $1 AND n.repo_name = $2
                   AND n.pr_number = r.pr_number AND n.round = r.round)",
        values.clone(),
    ))
    .await?;
    txn.execute_raw(Statement::from_sql_and_values(
        txn.get_database_backend(),
        "UPDATE forge_pull_requests p SET repo_owner = $1, repo_name = $2,
                head_repo_owner = CASE WHEN p.head_repo_owner = $6 AND p.head_repo_name = $7
                                       THEN $1 ELSE p.head_repo_owner END,
                head_repo_name = CASE WHEN p.head_repo_owner = $6 AND p.head_repo_name = $7
                                      THEN $2 ELSE p.head_repo_name END
          WHERE p.project_id = $3 AND p.host = $4 AND p.host_url = $5
            AND p.repo_owner = $6 AND p.repo_name = $7
            AND NOT EXISTS (
                SELECT 1 FROM forge_pull_requests n
                 WHERE n.project_id = p.project_id AND n.host = p.host AND n.host_url = p.host_url
                   AND n.repo_owner = $1 AND n.repo_name = $2 AND n.number = p.number)",
        values,
    ))
    .await?;
    txn.commit().await
}

/// プロジェクトの GitLab の連携行。GitHub・Forgejo と連携しているプロジェクトは `None`
pub async fn find_gitlab_for_project<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<GitlabIntegration>, DbErr> {
    forge_integrations::Entity::find()
        .filter(forge_integrations::Column::Host.eq(GITLAB_HOST))
        .filter(forge_integrations::Column::ProjectId.eq(project_id))
        .one(db)
        .await?
        .map(into_gitlab)
        .transpose()
}

/// 連携行の id から GitLab の行を引く。GitLab の行でなければ `None`（受け口の宛先は連携ごと）
pub async fn find_gitlab_by_id<C: ConnectionTrait>(
    db: &C,
    id: Uuid,
) -> Result<Option<GitlabIntegration>, DbErr> {
    forge_integrations::Entity::find()
        .filter(forge_integrations::Column::Host.eq(GITLAB_HOST))
        .filter(forge_integrations::Column::Id.eq(id))
        .one(db)
        .await?
        .map(into_gitlab)
        .transpose()
}

/// GitLab の連携行を新しく作る `ActiveModel`。`id` は Webhook の宛先に先に埋めるので呼び側が決める。
/// `host_url` は許可の一覧と [`common::settings::canonical_instance_url`] を通した値だけを渡す。
/// `repo_owner` / `repo_name` は API が返す `path_with_namespace` の表記で入れる
#[allow(clippy::too_many_arguments)]
pub fn new_gitlab(
    id: Uuid,
    project_id: Uuid,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    repo_id: i64,
    webhook_id: i64,
    webhook_secret_enc: String,
    created_by: Uuid,
    created_at: DateTimeWithTimeZone,
) -> forge_integrations::ActiveModel {
    forge_integrations::ActiveModel {
        id: Set(id),
        project_id: Set(project_id),
        host: Set(GITLAB_HOST.to_owned()),
        host_url: Set(host_url.to_owned()),
        installation_id: Set(None),
        repo_owner: Set(repo_owner.to_owned()),
        repo_name: Set(repo_name.to_owned()),
        access_token_enc: Set(None),
        token_expires_at: Set(None),
        repo_id: Set(Some(repo_id)),
        webhook_id: Set(Some(webhook_id)),
        webhook_secret_enc: Set(Some(webhook_secret_enc)),
        created_by: Set(created_by),
        created_at: Set(created_at),
    }
}

/// 連携行を消す（ホストを問わない）
pub async fn delete<C: ConnectionTrait>(db: &C, id: Uuid) -> Result<(), DbErr> {
    forge_integrations::Entity::delete_by_id(id)
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn gitlab_integration_debug_hides_the_stored_secret() {
        let row = GitlabIntegration {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            host_url: "https://gitlab.example.com".into(),
            repo_owner: "group/sub".into(),
            repo_name: "app".into(),
            repo_id: 7,
            webhook_id: 8,
            webhook_secret_enc: "CIPHERTEXT-SECRET".into(),
            created_by: Uuid::new_v4(),
            created_at: chrono::Utc::now().fixed_offset(),
        };
        // 行の Debug も、行を持つ enum の Debug も、暗号文を出さない（誤りの文・ログに混ざらない）
        let direct = format!("{row:?}");
        let wrapped = format!("{:?}", Integration::Gitlab(row));
        for text in [direct, wrapped] {
            assert!(!text.contains("CIPHERTEXT-SECRET"), "{text}");
            assert!(text.contains("group/sub"), "{text}");
        }
    }

    use super::*;

    fn github_model() -> forge_integrations::Model {
        let now = chrono::Utc::now().into();
        forge_integrations::Model {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            installation_id: Some(7),
            repo_owner: "org".into(),
            repo_name: "app".into(),
            access_token_enc: Some("enc".into()),
            token_expires_at: Some(now),
            created_by: Uuid::new_v4(),
            created_at: now,
            host: GITHUB_HOST.into(),
            host_url: GITHUB_HOST_URL.into(),
            repo_id: None,
            webhook_id: None,
            webhook_secret_enc: None,
        }
    }

    fn forgejo_model() -> forge_integrations::Model {
        forge_integrations::Model {
            installation_id: None,
            access_token_enc: None,
            token_expires_at: None,
            host: FORGEJO_HOST.into(),
            host_url: "https://code.example.org/git".into(),
            repo_id: Some(42),
            webhook_id: Some(9),
            webhook_secret_enc: Some("secret".into()),
            ..github_model()
        }
    }

    fn gitlab_model() -> forge_integrations::Model {
        forge_integrations::Model {
            host: GITLAB_HOST.into(),
            host_url: "https://gitlab.example.org/gl".into(),
            repo_owner: "group/sub".into(),
            ..forgejo_model()
        }
    }

    #[test]
    fn gitlab_row_becomes_gitlab_integration() {
        let model = gitlab_model();
        let integration = Integration::try_from(model.clone()).unwrap();
        assert_eq!(integration.host(), "gitlab");
        assert_eq!(integration.host_url(), "https://gitlab.example.org/gl");
        assert_eq!(integration.repo_owner(), "group/sub");
        assert_eq!(integration.repo_name(), "app");
        assert_eq!(integration.id(), model.id);
        assert_eq!(integration.project_id(), model.project_id);
        let Integration::Gitlab(row) = integration else {
            panic!("GitLab の行になる");
        };
        assert_eq!((row.repo_id, row.webhook_id), (42, 9));
        assert_eq!(row.webhook_secret_enc, "secret");
        assert!(into_github(model).is_err(), "GitHub の行としては読まない");
    }

    #[test]
    fn github_row_becomes_github_integration() {
        let model = github_model();
        let Integration::Github(row) = Integration::try_from(model.clone()).unwrap() else {
            panic!("GitHub の行になる");
        };
        assert_eq!(row.id, model.id);
        assert_eq!(row.installation_id, 7);
        assert_eq!(row.access_token_enc, "enc");
    }

    #[test]
    fn forgejo_row_becomes_forgejo_integration() {
        let model = forgejo_model();
        let integration = Integration::try_from(model.clone()).unwrap();
        assert_eq!(integration.host(), FORGEJO_HOST);
        assert_eq!(integration.host_url(), "https://code.example.org/git");
        let Integration::Forgejo(row) = integration else {
            panic!("Forgejo の行になる");
        };
        assert_eq!((row.repo_id, row.webhook_id), (42, 9));
        assert!(into_github(model).is_err(), "GitHub の行としては読まない");
    }

    #[test]
    fn rows_with_a_wrong_shape_are_errors() {
        let no_installation = forge_integrations::Model {
            installation_id: None,
            ..github_model()
        };
        let other_host_url = forge_integrations::Model {
            host_url: "https://example.org".into(),
            ..github_model()
        };
        let forgejo_without_secret = forge_integrations::Model {
            webhook_secret_enc: None,
            ..forgejo_model()
        };
        let unknown_host = forge_integrations::Model {
            host: "bitbucket".into(),
            ..github_model()
        };
        let gitlab_without_secret = forge_integrations::Model {
            webhook_secret_enc: None,
            ..gitlab_model()
        };
        let gitlab_without_repo_id = forge_integrations::Model {
            repo_id: None,
            ..gitlab_model()
        };
        let gitlab_with_empty_host_url = forge_integrations::Model {
            host_url: String::new(),
            ..gitlab_model()
        };
        for model in [
            no_installation,
            other_host_url,
            forgejo_without_secret,
            unknown_host,
            gitlab_without_secret,
            gitlab_without_repo_id,
            gitlab_with_empty_host_url,
        ] {
            assert!(Integration::try_from(model).is_err());
        }
    }
}
