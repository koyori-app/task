//! レビューラウンドと指摘の業務ロジック。
//!
//! 仕様は `docs/dev/features/review-findings/index.md`。ここに置くのは
//! 「ラウンドの採番」「状態遷移の規則」「繰り延べ先タスクの作成・クローズ」。

// 受け入れ条件（docs/dev/features/review-findings/index.md から移した。テストの無い条件はページの「未実装と既知の制限」に残す）
// - 要約コメントの鮮度: 投稿時点の PR head が最新ラウンドの `head_sha` と違えば「マージ可」と書かれない（対照: 一致すれば可）。head が取れないときも「マージ可」と書かれない
// - 代行の痕跡: 要約コメントの本文に「代行での棄却 n 件」が出る
// - 拒否系: `rejected` の主体はその指摘を出した本人に限る
// - 遷移表と重大度制約、`gate` の判定順

use crate::db_handle::DbConn;
use std::collections::{BTreeMap, HashMap, HashSet};

use sea_orm::sea_query::{Expr, LockType, Query};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, FromQueryResult, QueryFilter, QueryOrder,
    QuerySelect, Select, Statement, TransactionTrait,
    prelude::{DateTimeWithTimeZone, Uuid},
};

use crate::events::task::{TaskEvent, TaskEventContext, dispatch};
use crate::forge::events::ForgeRepo;
use crate::forge::integration::{self, Integration};
use common::error::AppError;
use entity::review_findings::{FindingSeverity, FindingState};
use entity::{
    forge_integrations, forge_pull_requests, forge_repositories, project_statuses, projects,
    review_findings, reviews, tasks, tenant_members, users,
};
use payload::reviews::{ReviewGate, ReviewedPullRequest};

/// 繰り延べで自動起票するタスクのタイトル接頭辞。
const DEFERRED_TASK_PREFIX: &str = "[レビュー指摘]";

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error("invalid transition: {from:?} -> {to:?}")]
    InvalidTransition {
        from: FindingState,
        to: FindingState,
    },
    /// レビュー側だけが行える遷移を、修正側が行おうとした。
    #[error("transition requires the reviewer side")]
    ReviewerOnly,
    /// 指摘を出した本人だけが行える遷移を、別の利用者が行おうとした。
    #[error("transition requires the author of the finding's round")]
    FindingAuthorOnly,
    /// `fixed` を宣言した本人が `verified` に進めようとした。
    #[error("the fixer cannot verify their own fix")]
    SelfVerification,
    /// 指摘の内容の直しを、その指摘を含むラウンドの作成者以外が行おうとした。
    #[error("only the author of the finding's round can edit it")]
    EditorOnly,
    /// 内容を直せるのは `open` の間だけ。
    #[error("a {0:?} finding cannot be edited")]
    NotEditable(FindingState),
    /// マージ前必須の重大度を繰り延べようとした。
    #[error("severity {0:?} cannot be deferred")]
    NotDeferrable(FindingSeverity),
    #[error("project {0} has no default status; cannot create the deferred task")]
    NoDefaultStatus(Uuid),
    /// 引き継ぎ元と引き継ぎ先が同じ PR。
    #[error("carry-over source and destination are the same pull request")]
    CarryOverSamePullRequest,
    /// 引き継ぎ元の PR にラウンドが無い（番号や `from_repo` の取り違え）。
    #[error("pull request #{0} has no review rounds to carry over")]
    CarryOverSourceHasNoRounds(i32),
    /// 引き継げる指摘が無い（解決済みか、引き継ぎ済み）。
    #[error("pull request #{from_pr} has no findings to carry over to #{to_pr}")]
    NothingToCarryOver { from_pr: i32, to_pr: i32 },
    /// `repo` だけの指定で、過去のラウンドに同じ `owner/name` のホストが複数ある。
    #[error("the repository matches review rounds on more than one host")]
    AmbiguousPullRequestHost,
    #[error(transparent)]
    Db(#[from] sea_orm::DbErr),
}

impl From<ReviewError> for common::error::AppError {
    fn from(err: ReviewError) -> Self {
        // 409 は理由を本文に入れる。共通の `conflict` だけでは、CLI から使う
        // レビュワー（AI を含む）が「なぜ通らないのか」を判断できない
        match err {
            // 現在の状態からは行えない遷移。入力の形式は正しいので 409
            ReviewError::InvalidTransition { from, to } => Self::ConflictDetail(format!(
                "{} の指摘を {} にはできません",
                from.as_str(),
                to.as_str()
            )),
            // 遷移そのものは規則にあるが、この指摘の重大度では行えない。
            // 入力の形式は正しいので InvalidTransition と同じ 409
            ReviewError::NotDeferrable(severity) => Self::ConflictDetail(format!(
                "{} の指摘は繰り延べられません（繰り延べは low / nit のみ。マージ前に解消するか、指摘自体を取り下げてください）",
                severity.as_str()
            )),
            ReviewError::ReviewerOnly
            | ReviewError::FindingAuthorOnly
            | ReviewError::SelfVerification
            | ReviewError::EditorOnly => Self::Forbidden,
            // 直す人は合っているが、今の状態では直せない。遷移の誤りと同じ 409 で理由を返す
            ReviewError::NotEditable(state) => Self::ConflictDetail(format!(
                "{} の指摘は直せません（内容を直せるのは open の間だけです）",
                state.as_str()
            )),
            // 既定ステータスが無いプロジェクトでは繰り延べ先タスクを作れない。
            // 利用者が直せる状態の問題なので 409（指摘の状態は変えない）
            ReviewError::NoDefaultStatus(_) => Self::ConflictDetail(
                "プロジェクトに既定ステータスが無いため、繰り延べ先のタスクを作れません".into(),
            ),
            // 引き継ぎ元と引き継ぎ先の取り違えは入力の誤り
            ReviewError::CarryOverSamePullRequest => {
                Self::BadRequestDetail("引き継ぎ元と引き継ぎ先が同じ PR です".into())
            }
            // 元 PR の番号違いも 409 にして理由を届ける（CLI は 404 を固定文言に丸める）
            ReviewError::CarryOverSourceHasNoRounds(pr) => Self::ConflictDetail(format!(
                "PR #{pr} にレビューラウンドがありません（PR 番号と from_repo を確かめてください）"
            )),
            ReviewError::NothingToCarryOver { from_pr, to_pr } => Self::ConflictDetail(format!(
                "PR #{from_pr} に引き継げる指摘がありません（未解決（open / fixing / help_wanted / fixed）で、PR #{to_pr} へまだ引き継いでいないものが対象です）"
            )),
            ReviewError::AmbiguousPullRequestHost => {
                Self::ConflictDetail("ambiguous-pull-request-host".into())
            }
            ReviewError::Db(err) => err.into(),
        }
    }
}

/// ラウンドが見ていたリポジトリ。
///
/// プロジェクトの連携先は解除・再連携で差し替えられるので、PR を指すキーには
/// リポジトリを含める。含めないと旧リポジトリの PR #10 と新リポジトリの PR #10 が
/// 同じ PR として続き、旧リポジトリ向けの指摘を新リポジトリへ投稿してしまう（仕様 §3）。
///
/// 連携が無いプロジェクトでは 4 つとも空文字。そのラウンドは、空のリポジトリの行
/// （`forge_repositories`）に属す PR 行を指す。
///
/// GitHub と Forgejo で同じ `owner/name` を持てるので、ホスト（`host` / `host_url`）も
/// キーに含める。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRef {
    pub host: String,
    pub host_url: String,
    pub owner: String,
    pub name: String,
}

impl RepoRef {
    /// 連携の無いプロジェクトのラウンド。
    pub fn unlinked() -> Self {
        Self {
            host: String::new(),
            host_url: String::new(),
            owner: String::new(),
            name: String::new(),
        }
    }

    /// ホストへ投稿する先を持つか。
    pub fn is_linked(&self) -> bool {
        !self.owner.is_empty() && !self.name.is_empty()
    }

    /// 連携行から作る。`None` なら [`RepoRef::unlinked`]。
    pub fn from_integration(integration: Option<&Integration>) -> Self {
        integration
            .map(|row| Self {
                host: row.host().to_owned(),
                host_url: row.host_url().to_owned(),
                owner: row.repo_owner().to_owned(),
                name: row.repo_name().to_owned(),
            })
            .unwrap_or_else(Self::unlinked)
    }

    /// ホストとリポジトリが同じか。
    pub fn same_repo(&self, other: &Self) -> bool {
        self == other
    }

    fn forge_repo(&self) -> ForgeRepo {
        ForgeRepo {
            host: self.host.clone(),
            host_url: self.host_url.clone(),
            repo_owner: self.owner.clone(),
            repo_name: self.name.clone(),
        }
    }

    /// `reviews` の検索を、プロジェクトの、このリポジトリ（ホストを含む）の PR 行を指すラウンドに絞る条件。
    /// `pr_number` が `Some` ならその PR だけ。PR 行が無ければ何も当たらない
    pub fn condition(&self, project_id: Uuid, pr_number: Option<i32>) -> sea_orm::Condition {
        let mut pull_requests = Query::select()
            .column(forge_pull_requests::Column::Id)
            .from(forge_pull_requests::Entity)
            .and_where(forge_pull_requests::Column::ProjectId.eq(project_id))
            .and_where(forge_pull_requests::Column::RepositoryId.in_subquery(
                crate::forge::repository::ids_by_name(
                    &self.host,
                    &self.host_url,
                    &self.owner,
                    &self.name,
                    false,
                ),
            ))
            .to_owned();
        if let Some(number) = pr_number {
            pull_requests.and_where(forge_pull_requests::Column::Number.eq(number));
        }
        sea_orm::Condition::all()
            .add(reviews::Column::ProjectId.eq(project_id))
            .add(reviews::Column::PullRequestId.in_subquery(pull_requests))
    }
}

/// ラウンドが指す PR 行と、そのリポジトリ。
#[derive(Debug, Clone)]
pub struct RoundTarget {
    pub pull_request: forge_pull_requests::Model,
    pub repo: RepoRef,
}

impl RoundTarget {
    /// 通知に載せるリポジトリ名（`owner/name`）。連携の無いラウンドは空文字
    pub fn label(&self) -> String {
        if self.repo.is_linked() {
            format!("{}/{}", self.repo.owner, self.repo.name)
        } else {
            String::new()
        }
    }
}

/// PR 行の id から、PR 行とリポジトリをまとめて引く。
pub async fn round_targets<C: ConnectionTrait>(
    db: &C,
    pull_request_ids: impl IntoIterator<Item = Uuid>,
) -> Result<HashMap<Uuid, RoundTarget>, sea_orm::DbErr> {
    let ids: HashSet<Uuid> = pull_request_ids.into_iter().collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::Id.is_in(ids))
        .find_also_related(forge_repositories::Entity)
        .all(db)
        .await?
        .into_iter()
        .map(|(pull_request, repository)| {
            let repository = repository.ok_or_else(|| {
                sea_orm::DbErr::Custom(format!(
                    "forge_pull_requests {} のリポジトリの行が無い",
                    pull_request.id
                ))
            })?;
            Ok((
                pull_request.id,
                RoundTarget {
                    pull_request,
                    repo: RepoRef {
                        host: repository.host,
                        host_url: repository.host_url,
                        owner: repository.owner,
                        name: repository.name,
                    },
                },
            ))
        })
        .collect()
}

/// そのラウンドが指す PR 行とリポジトリ。現在の連携先とは限らない。
pub async fn round_target<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
) -> Result<RoundTarget, sea_orm::DbErr> {
    round_targets(db, [review.pull_request_id])
        .await?
        .remove(&review.pull_request_id)
        .ok_or_else(|| {
            sea_orm::DbErr::RecordNotFound(format!(
                "forge_pull_requests {}",
                review.pull_request_id
            ))
        })
}

/// `(リポジトリ, PR 番号)` の PR 行。無ければ `None`（行を作らない）。
pub async fn find_pull_request<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<Option<forge_pull_requests::Model>, sea_orm::DbErr> {
    let Some(repository_id) =
        crate::forge::repository::find(db, project_id, &repo.forge_repo()).await?
    else {
        return Ok(None);
    };
    forge_pull_requests::Entity::find()
        .filter(forge_pull_requests::Column::RepositoryId.eq(repository_id))
        .filter(forge_pull_requests::Column::Number.eq(pr_number))
        .one(db)
        .await
}

/// プロジェクトの現在の連携行。連携が無ければ `None`。
///
/// 投稿先（`repo_owner` / `repo_name`）と `installation_id` も要る呼び出し側は、
/// [`current_repo`] ではなくこちらを使って 1 行から全部を作る。別々に引くと、
/// その間に連携を差し替えられたとき集計の範囲と投稿先がずれる。
pub async fn current_integration<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
) -> Result<Option<Integration>, sea_orm::DbErr> {
    integration::find_for_project(db, project_id).await
}

/// プロジェクトの現在の連携先。連携が無ければ [`RepoRef::unlinked`]。
pub async fn current_repo<C: DbConn>(db: &C, project_id: Uuid) -> Result<RepoRef, sea_orm::DbErr> {
    let db = db.conn();
    Ok(RepoRef::from_integration(
        current_integration(db, project_id).await?.as_ref(),
    ))
}

/// 指定した `owner/name`（とホスト）の PR のラウンドを読む視界を決める。
///
/// `host` / `host_url` は省略できる（`Some("")` も省略として読む）。決め方の順:
/// 1. 現在の連携先が同じ `owner/name` で、指定したホストとも合えばそれ
/// 2. 過去のラウンドの `(host, host_url)` のうち、指定に合うものが 1 件ならそれ。
///    複数なら [`ReviewError::AmbiguousPullRequestHost`]
/// 3. 候補が無ければ、指定のホスト（無ければ GitHub）で絞る（読めるラウンドは無い）
///
/// ホストを移した後も、`repo` だけを渡す既存の CLI・MCP がそのまま現在の連携先を読める。
pub async fn resolve_historical_repo_scope<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    pr_number: i32,
    owner: &str,
    name: &str,
    host: Option<&str>,
    host_url: Option<&str>,
) -> Result<RepoRef, ReviewError> {
    let host = host.filter(|value| !value.is_empty());
    let host_url = host_url.filter(|value| !value.is_empty());
    let wanted = |candidate_host: &str, candidate_url: &str| {
        host.is_none_or(|value| value == candidate_host)
            && host_url.is_none_or(|value| value == candidate_url)
    };

    let current = current_repo(db, project_id).await?;
    if current.owner == owner && current.name == name && wanted(&current.host, &current.host_url) {
        return Ok(current);
    }

    let mut candidates = Vec::new();
    for row in db
        .query_all_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "SELECT DISTINCT fr.host, fr.host_url
               FROM reviews r
               JOIN forge_pull_requests p ON p.id = r.pull_request_id
               JOIN forge_repositories fr ON fr.id = p.repository_id
              WHERE r.project_id = $1 AND fr.owner = $2 AND fr.name = $3 AND p.number = $4",
            [
                project_id.into(),
                owner.into(),
                name.into(),
                pr_number.into(),
            ],
        ))
        .await?
    {
        let candidate: (String, String) = (row.try_get("", "host")?, row.try_get("", "host_url")?);
        if wanted(&candidate.0, &candidate.1) {
            candidates.push(candidate);
        }
    }

    let (host, host_url) = match candidates.as_slice() {
        [(host, host_url)] => (host.clone(), host_url.clone()),
        [] => {
            let host = host.unwrap_or(integration::GITHUB_HOST);
            let host_url = host_url.unwrap_or(if host == integration::GITHUB_HOST {
                integration::GITHUB_HOST_URL
            } else {
                ""
            });
            (host.to_owned(), host_url.to_owned())
        }
        _ => return Err(ReviewError::AmbiguousPullRequestHost),
    };
    Ok(RepoRef {
        host,
        host_url,
        owner: owner.to_owned(),
        name: name.to_owned(),
    })
}

/// ラウンドの検索を (project, リポジトリ, pr) に絞る。
fn scoped_rounds(
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> sea_orm::Select<reviews::Entity> {
    reviews::Entity::find().filter(repo.condition(project_id, Some(pr_number)))
}

/// レビューとして数えるラウンド。引き継ぎで作った写し（`carried_by` が有る行）を除く。
///
/// 写しは指摘の入れ物で、誰かがその head を見た記録ではない。「ラウンドが 1 件以上」
/// 「最新ラウンドの head」「その head にラウンドを出した人」の判定はこちらで引く。
fn review_rounds(
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> sea_orm::Select<reviews::Entity> {
    scoped_rounds(project_id, repo, pr_number).filter(reviews::Column::CarriedBy.is_null())
}

/// PR 内の次のラウンド番号を返す。
///
/// 同じ PR に同時にラウンドを作られると
/// `UNIQUE (pull_request_id, round)` にぶつかるため、
/// プロジェクト行を NO KEY UPDATE で掴んで採番から挿入までを直列化する。
/// 互いには競合するが、通知やタスク挿入の FK 検査（KEY SHARE）は妨げない。
/// レビューの起票は頻度が低く、この粒度で待たせても実害がない。
pub async fn next_round<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<i32, sea_orm::DbErr> {
    projects::Entity::find_by_id(project_id)
        .lock(LockType::NoKeyUpdate)
        .one(db)
        .await?;

    let last: Option<i32> = scoped_rounds(project_id, repo, pr_number)
        .select_only()
        .column(reviews::Column::Round)
        .order_by_desc(reviews::Column::Round)
        .into_tuple()
        .one(db)
        .await?;

    Ok(last.unwrap_or(0) + 1)
}

/// その PR のレビューに直接関わっている利用者（通知の宛先の芯）。
///
/// 同じ PR の全ラウンドから集める: ラウンドの作成者、指摘を修正したと宣言した人、
/// そして解決できた PR の作者。ラウンドをまたぐのは、R1 の指摘を直した人が R2 の
/// 起票を知らないまま放置されるのを避けるため。
///
/// PR に紐づくタスクの担当者は `forge_pull_requests`（TASK-220）が入ってから足す。
pub async fn review_participants<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
) -> Result<std::collections::HashSet<Uuid>, sea_orm::DbErr> {
    let target = round_target(db, review).await?;
    let repo = &target.repo;
    let rounds = scoped_rounds(review.project_id, repo, target.pull_request.number)
        .all(db)
        .await?;

    let mut ids: std::collections::HashSet<Uuid> =
        rounds.iter().map(|round| round.reviewer_id).collect();

    let fixers: Vec<Uuid> = review_findings::Entity::find()
        .filter(review_findings::Column::ReviewId.is_in(rounds.iter().map(|round| round.id)))
        .filter(review_findings::Column::FixedBy.is_not_null())
        .select_only()
        .column(review_findings::Column::FixedBy)
        .into_tuple()
        .all(db)
        .await?;
    ids.extend(fixers);

    // PR の作者はホストの API 由来なので通知の根拠にしてよい（`forge::identity` の doc）。
    // webhook か要約ジョブが PR 行に入れるので、R1 の起票時点ではまだ空のことがある
    // 未連携のラウンドは今までどおり GitHub の login として解決する
    let (host, host_url) = if repo.host.is_empty() {
        (integration::GITHUB_HOST, integration::GITHUB_HOST_URL)
    } else {
        (repo.host.as_str(), repo.host_url.as_str())
    };
    let login = target.pull_request.author_handle.as_str();
    if !login.is_empty()
        && let Some(user_id) =
            crate::forge::identity::user_id_for_login(db, host, host_url, login).await?
    {
        ids.insert(user_id);
    }

    Ok(ids)
}

/// 引き継ぎで作った写しのラウンドと、その指摘。
#[derive(Debug, Clone)]
pub struct CarriedRound {
    pub review: reviews::Model,
    pub findings: Vec<review_findings::Model>,
}

/// 履歴や総評に書く、引き継ぎ元のラウンドの呼び名（`PR #790 R3`）。
///
/// リポジトリが違うときだけ接頭辞を付ける。連携前のラウンド（空のリポジトリ）は
/// `連携前の` と書く。
fn carry_origin_label(
    from_repo: &RepoRef,
    to_repo: &RepoRef,
    pr_number: i32,
    round: i32,
) -> String {
    let base = format!("PR #{pr_number} R{round}");
    if from_repo.same_repo(to_repo) {
        base
    } else if from_repo.is_linked() {
        format!("{}/{} の {base}", from_repo.owner, from_repo.name)
    } else {
        format!("連携前の {base}")
    }
}

/// 別の PR の未解決（open / fixing / help_wanted / fixed）の指摘を、`to_pr` の新しいラウンドへ写す。
///
/// 元の記録には触れない。未解決の指摘を持つ元ラウンド 1 本につき、写しのラウンドを
/// 1 本作る（`carried_by` を持ち、[`review_rounds`] には数えない）。写しの作成者と
/// `head_sha` は元のラウンドのままにする。作成者を引き継いだ人にすると、PR の作者が
/// 自分で引き継いで High を `rejected` にでき、マージ基準を 1 人で迂回できてしまう。
/// 引き継ぎ済みの指摘は飛ばす（再実行しても増えない）。
///
/// 呼び出し側はトランザクションを渡すこと。
pub async fn carry_over<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    from_repo: &RepoRef,
    from_pr: i32,
    to_repo: &RepoRef,
    to_pr: i32,
    actor_id: Uuid,
) -> Result<Vec<CarriedRound>, ReviewError> {
    let same_repo = from_repo.same_repo(to_repo);
    if same_repo && from_pr == to_pr {
        return Err(ReviewError::CarryOverSamePullRequest);
    }

    let source_rounds = scoped_rounds(project_id, from_repo, from_pr)
        .order_by_asc(reviews::Column::Round)
        .all(db)
        .await?;
    if source_rounds.is_empty() {
        return Err(ReviewError::CarryOverSourceHasNoRounds(from_pr));
    }

    // 遷移と同じ指摘→プロジェクトの順にロックし、写す状態を確定する。
    // 採番の NO KEY UPDATE は FK 検査の KEY SHARE と競合しないので、
    // 遷移の通知・繰り延べタスク作成と循環せず、起票同士は直列になる。
    let mut unresolved: Vec<review_findings::Model> = review_findings::Entity::find()
        .filter(review_findings::Column::ReviewId.is_in(source_rounds.iter().map(|r| r.id)))
        .order_by_asc(review_findings::Column::CreatedAt)
        .order_by_asc(review_findings::Column::Id)
        .lock(LockType::Share)
        .all(db)
        .await?
        .into_iter()
        .filter(|finding| finding.state.counts_as_unresolved())
        .collect();

    let mut next = next_round(db, project_id, to_repo, to_pr).await?;

    // 引き継ぎ済みを除く。写しが今どの状態でも、引き継いだ事実は変わらない
    if !unresolved.is_empty() {
        let destination_ids: Vec<Uuid> = scoped_rounds(project_id, to_repo, to_pr)
            .select_only()
            .column(reviews::Column::Id)
            .into_tuple()
            .all(db)
            .await?;
        let already: std::collections::HashSet<Uuid> = review_findings::Entity::find()
            .filter(review_findings::Column::ReviewId.is_in(destination_ids))
            .all(db)
            .await?
            .into_iter()
            .map(|finding| finding.carried_root_finding_id.unwrap_or(finding.id))
            .collect();
        let mut seen = already;
        unresolved
            .retain(|finding| seen.insert(finding.carried_root_finding_id.unwrap_or(finding.id)));
    }
    if unresolved.is_empty() {
        return Err(ReviewError::NothingToCarryOver { from_pr, to_pr });
    }

    let pull_request_id = ensure_pull_request_row(db, project_id, to_repo, to_pr).await?;

    let now = chrono::Utc::now();
    let mut carried = Vec::new();
    for source in &source_rounds {
        let mine: Vec<&review_findings::Model> = unresolved
            .iter()
            .filter(|finding| finding.review_id == source.id)
            .collect();
        if mine.is_empty() {
            continue;
        }
        let origin = carry_origin_label(from_repo, to_repo, from_pr, source.round);
        let review = reviews::ActiveModel {
            id: Set(Uuid::new_v4()),
            project_id: Set(project_id),
            round: Set(next),
            head_sha: Set(source.head_sha.clone()),
            reviewer_id: Set(source.reviewer_id),
            summary: Set(format!(
                "{origin} から未解決の指摘 {} 件を引き継ぎ",
                mine.len()
            )),
            summary_comment_id: Set(None),
            carried_from_review_id: Set(Some(source.id)),
            carried_by: Set(Some(actor_id)),
            created_at: Set(now.into()),
            pull_request_id: Set(pull_request_id),
            author_notified_at: Set(None),
        }
        .insert(db)
        .await?;
        next += 1;

        let mut findings = Vec::with_capacity(mine.len());
        for original in mine {
            let finding = review_findings::ActiveModel {
                id: Set(Uuid::new_v4()),
                review_id: Set(review.id),
                severity: Set(original.severity),
                title: Set(original.title.clone()),
                body: Set(original.body.clone()),
                file: Set(original.file.clone()),
                line: Set(original.line),
                state: Set(original.state),
                // 繰り延べ先タスクは引き継がない（未解決の写しは deferred ではない）
                deferred_task_id: Set(None),
                fixed_by: Set(original.fixed_by),
                carried_from_finding_id: Set(Some(original.id)),
                carried_root_finding_id: Set(Some(
                    original.carried_root_finding_id.unwrap_or(original.id),
                )),
                created_at: Set(now.into()),
                updated_at: Set(now.into()),
                // 写しは写した時点の内容から始まる。元の直しの記録は元の指摘に残る
                edited_at: Set(None),
            }
            .insert(db)
            .await?;
            record_transition(
                db,
                finding.id,
                actor_id,
                None,
                finding.state,
                Some(format!("{origin} の指摘 {} から引き継ぎ", original.id)),
            )
            .await?;
            findings.push(finding);
        }
        carried.push(CarriedRound { review, findings });
    }
    Ok(carried)
}

/// PR の作者への起票の通知の判定がまだ済んでいない（`author_notified_at` が無い）ラウンド。
pub async fn rounds_awaiting_author_notice<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<Vec<reviews::Model>, sea_orm::DbErr> {
    scoped_rounds(project_id, repo, pr_number)
        .filter(reviews::Column::AuthorNotifiedAt.is_null())
        .all(db)
        .await
}

/// PR の作者への起票の通知の判定が済んだ印を付ける。
pub async fn mark_author_notified<C: ConnectionTrait>(
    db: &C,
    review_ids: &[Uuid],
) -> Result<(), sea_orm::DbErr> {
    if review_ids.is_empty() {
        return Ok(());
    }
    reviews::Entity::update_many()
        .col_expr(reviews::Column::AuthorNotifiedAt, Expr::current_timestamp())
        .filter(reviews::Column::Id.is_in(review_ids.iter().copied()))
        .exec(db)
        .await?;
    Ok(())
}

/// ラウンドに属する指摘。
pub async fn round_findings<C: ConnectionTrait>(
    db: &C,
    review_id: Uuid,
) -> Result<Vec<review_findings::Model>, sea_orm::DbErr> {
    review_findings::Entity::find()
        .filter(review_findings::Column::ReviewId.eq(review_id))
        .all(db)
        .await
}

/// 状態遷移そのものが許されるか（誰が行うかは [`requires_reviewer_side`] で見る）。
///
/// `verified` は終端。誤りだったと分かった場合は新しいラウンドで指摘を出し直す。
pub fn can_transition(from: FindingState, to: FindingState) -> bool {
    use FindingState::*;
    match (from, to) {
        // 修正の宣言と、その確認
        (Open, Fixed) | (Fixed, Verified) => true,
        // 修正への着手と、その取り消し（着手を経ずに fixed を宣言してもよい）
        (Open, Fixing) | (Fixing, Open) | (Fixing, Fixed) => true,
        // 助けの要請と、その取り消し・修正の再開・修正の宣言
        (Open | Fixing, HelpWanted) | (HelpWanted, Open | Fixing | Fixed) => true,
        // 繰り延べと取り消し（繰り延べられる重大度は [`FindingSeverity::can_defer`] で見る）
        (Open, Deferred) | (Deferred, Open) => true,
        // 指摘自体の棄却と再オープン
        (Open, Rejected) | (Rejected, Open) => true,
        // 差し戻し（再確認で未修正と判断）
        (Fixed, Open) => true,
        _ => false,
    }
}

/// その遷移がレビュー側（ラウンドの作成者、または同じ PR のより新しい
/// ラウンドの作成者）に限られるか。
///
/// 再レビューの判定（解消／未対応）がまさにこの遷移なので、後から出した
/// ラウンドの作成者にも認める。`fixed`（修正の宣言）と `deferred` からの
/// 復帰は修正側も行える。
pub fn requires_reviewer_side(from: FindingState, to: FindingState) -> bool {
    use FindingState::*;
    matches!((from, to), (Fixed, Verified) | (Fixed, Open))
}

/// その遷移が「その指摘を出したラウンドの作成者」に限られるか。
///
/// 取り下げ（`rejected`）だけは [`requires_reviewer_side`] より狭くする。
/// ラウンドは指摘ゼロでも作れるので、「より新しいラウンドの作成者」まで認めると、
/// 修正する側が空のラウンドを 1 本確定するだけでレビュー側を自称でき、他人が
/// 出した High を棄却してマージ基準を 1 人で迂回できてしまう（仕様 §3）。
pub fn requires_finding_author(from: FindingState, to: FindingState) -> bool {
    use FindingState::*;
    matches!((from, to), (Open, Rejected) | (Rejected, Open))
}

/// `actor` が対象 PR のレビュー側か。
///
/// 「その指摘を含むラウンドの作成者」か「同じリポジトリの同じ PR のより新しい
/// ラウンドの作成者」。修正だけを行う利用者を締め出すのが目的で、レビューを
/// 一度でも出した人は以後の確認も行える。
///
/// ラウンド番号はリポジトリごとに 1 から振り直されるので、絞りにリポジトリを
/// 含めないと、旧リポジトリ（あるいは連携前の空リポジトリ）で PR #10 の R3 を
/// 出した人が、新リポジトリの PR #10 でもレビュー側と判定される（仕様 §3）。
pub async fn is_reviewer_side<C: ConnectionTrait>(
    db: &C,
    pull_request_id: Uuid,
    round: i32,
    actor_id: Uuid,
) -> Result<bool, sea_orm::DbErr> {
    let found = reviews::Entity::find()
        .filter(reviews::Column::PullRequestId.eq(pull_request_id))
        .filter(reviews::Column::Round.gte(round))
        .filter(reviews::Column::ReviewerId.eq(actor_id))
        .one(db)
        .await?;
    Ok(found.is_some())
}

/// 与えたユーザーのうち、テナントの利用者でなくなった（除名・退会した）人の集合。
///
/// [`may_reject_on_behalf`] の「作成者の不在」と同じ定義で、画面がラウンドごとの
/// 代行ボタンの表示判定に使う（`ReviewResponse::reviewer_left_tenant`）。
/// オーナーは `Owner` の所属行を持つので「不在」に数えない。
pub async fn users_left_tenant<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    user_ids: &[Uuid],
) -> Result<std::collections::HashSet<Uuid>, sea_orm::DbErr> {
    if user_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let members: std::collections::HashSet<Uuid> = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(tenant_id))
        .filter(tenant_members::Column::UserId.is_in(user_ids.to_vec()))
        .select_only()
        .column(tenant_members::Column::UserId)
        .into_tuple()
        .all(db)
        .await?
        .into_iter()
        .collect();
    Ok(user_ids
        .iter()
        .copied()
        .filter(|id| !members.contains(id))
        .collect())
}

/// 取り下げをテナントのオーナーと `Admin` が代行してよいか。
///
/// 取り下げは本来「その指摘を出したラウンドの作成者だけ」。ただし除名・退会で作成者が
/// テナントの利用者でなくなると、誤った指摘を取り下げる主体が永久に居なくなり、直して
/// いないものを `fixed → verified` と記録するしかなくなる。監査記録に嘘を書かせない
/// ための例外として、この場合に限りオーナーとテナント `Admin` が代行できる（仕様 §3）。
///
/// 作成者が在籍しているうちはオーナーも `Admin` も代行できない（役割規則を素通しにしない）。
pub async fn may_reject_on_behalf<C: ConnectionTrait>(
    db: &C,
    review: &reviews::Model,
    actor_id: Uuid,
) -> Result<bool, sea_orm::DbErr> {
    let Some(project) = projects::Entity::find_by_id(review.project_id)
        .one(db)
        .await?
    else {
        return Ok(false);
    };
    let actor_role = crate::access::tenant_role(db, project.tenant_id, actor_id).await?;
    if !actor_role.is_some_and(|role| role.can_administer()) {
        return Ok(false);
    }
    // 自分が出した指摘なら、そもそも本人として取り下げられる
    if review.reviewer_id == actor_id {
        return Ok(false);
    }
    let still_a_member = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(project.tenant_id))
        .filter(tenant_members::Column::UserId.eq(review.reviewer_id))
        .one(db)
        .await?
        .is_some();
    Ok(!still_a_member)
}

/// 遷移の可否を判定する。DB は読むが書かない。
///
/// - 遷移そのものが規則にない → [`ReviewError::InvalidTransition`]
/// - マージ前必須の重大度を繰り延べようとした → [`ReviewError::NotDeferrable`]
/// - レビュー側限定の遷移を修正側が行った → [`ReviewError::ReviewerOnly`]
/// - 取り下げを、指摘を出した本人以外が行った → [`ReviewError::FindingAuthorOnly`]
/// - `fixed` を宣言した本人が `verified` に進めた → [`ReviewError::SelfVerification`]
pub async fn ensure_transition_allowed<C: ConnectionTrait>(
    db: &C,
    finding: &review_findings::Model,
    review: &reviews::Model,
    to: FindingState,
    actor_id: Uuid,
) -> Result<(), ReviewError> {
    // 判定に要る材料だけを引く（要らない遷移では DB を読まない）
    let from = finding.state;
    let facts = TransitionFacts {
        reviewer_side: requires_reviewer_side(from, to)
            && is_reviewer_side(db, review.pull_request_id, review.round, actor_id).await?,
        may_reject_on_behalf: requires_finding_author(from, to)
            && review.reviewer_id != actor_id
            && may_reject_on_behalf(db, review, actor_id).await?,
    };
    check_transition(finding, review, to, actor_id, facts)
}

/// 遷移の判定に要る、DB から引いた事実。
#[derive(Debug, Clone, Copy, Default)]
pub struct TransitionFacts {
    /// 要求者がそのラウンドのレビュー側か（[`is_reviewer_side`]）
    pub reviewer_side: bool,
    /// 要求者が取り下げを代行してよいか（[`may_reject_on_behalf`]）
    pub may_reject_on_behalf: bool,
}

/// [`ensure_transition_allowed`] の判定本体。材料は呼び出し側が引いて渡す。
pub fn check_transition(
    finding: &review_findings::Model,
    review: &reviews::Model,
    to: FindingState,
    actor_id: Uuid,
    facts: TransitionFacts,
) -> Result<(), ReviewError> {
    let from = finding.state;
    if !can_transition(from, to) {
        return Err(ReviewError::InvalidTransition { from, to });
    }

    // 繰り延べはマージ可否の集計から外れるので、High / Medium には許さない
    // （許すと「High を deferred にしてマージ可」という迂回路ができる）
    if to == FindingState::Deferred && !finding.severity.can_defer() {
        return Err(ReviewError::NotDeferrable(finding.severity));
    }

    if to == FindingState::Verified && finding.fixed_by == Some(actor_id) {
        return Err(ReviewError::SelfVerification);
    }

    // 取り下げは、その指摘を出したラウンドの作成者だけ
    // （作成者がテナントから居なくなった場合に限り、オーナーとテナント `Admin` が代行できる）
    if requires_finding_author(from, to)
        && review.reviewer_id != actor_id
        && !facts.may_reject_on_behalf
    {
        return Err(ReviewError::FindingAuthorOnly);
    }

    if requires_reviewer_side(from, to) && !facts.reviewer_side {
        return Err(ReviewError::ReviewerOnly);
    }

    Ok(())
}

/// 要求者がいま遷移できる先の state を、指摘ごとに返す（`FindingResponse::available_actions`）。
///
/// 判定は候補ごとに [`check_transition`] を呼ぶだけで、規則を別に持たない。
/// 材料（ラウンドの作成者・より新しいラウンドの作成者・作成者の不在・要求者のロール）は
/// 一覧ぶんをまとめて引き、指摘の件数に比例して DB を往復しない。
/// `rounds` は `findings` が属するラウンドを含むこと（同じプロジェクト内）。
pub async fn available_actions<C: ConnectionTrait>(
    db: &C,
    tenant_id: Uuid,
    rounds: &[reviews::Model],
    findings: &[review_findings::Model],
    actor_id: Uuid,
) -> Result<std::collections::HashMap<Uuid, Vec<FindingState>>, sea_orm::DbErr> {
    use sea_orm::Iterable;

    let mut out = std::collections::HashMap::new();
    if findings.is_empty() {
        return Ok(out);
    }
    let round_by_id: std::collections::HashMap<Uuid, &reviews::Model> =
        rounds.iter().map(|r| (r.id, r)).collect();

    // 要求者が作成したラウンドのうち、各 PR 行で最も新しいもの。
    // ラウンド R の指摘について「R 以上のラウンドを出した」= レビュー側（is_reviewer_side）
    let mut own_latest: std::collections::HashMap<Uuid, i32> = std::collections::HashMap::new();
    for own in reviews::Entity::find()
        .filter(reviews::Column::PullRequestId.is_in(rounds.iter().map(|r| r.pull_request_id)))
        .filter(reviews::Column::ReviewerId.eq(actor_id))
        .all(db)
        .await?
    {
        let latest = own_latest.entry(own.pull_request_id).or_insert(own.round);
        *latest = (*latest).max(own.round);
    }

    // 取り下げの代行（may_reject_on_behalf）: 要求者がオーナーかテナント `Admin` で、作成者が
    // テナントの利用者でなくなっている
    let can_administer = crate::access::tenant_role(db, tenant_id, actor_id)
        .await?
        .is_some_and(|role| role.can_administer());
    let left: std::collections::HashSet<Uuid> = if can_administer {
        let reviewer_ids: Vec<Uuid> = rounds.iter().map(|r| r.reviewer_id).collect();
        users_left_tenant(db, tenant_id, &reviewer_ids).await?
    } else {
        std::collections::HashSet::new()
    };

    for finding in findings {
        let Some(review) = round_by_id.get(&finding.review_id) else {
            continue;
        };
        let facts = TransitionFacts {
            reviewer_side: own_latest
                .get(&review.pull_request_id)
                .is_some_and(|latest| *latest >= review.round),
            may_reject_on_behalf: can_administer && left.contains(&review.reviewer_id),
        };
        let actions = FindingState::iter()
            .filter(|to| check_transition(finding, review, *to, actor_id, facts).is_ok())
            .collect();
        out.insert(finding.id, actions);
    }
    Ok(out)
}

/// 繰り延べ先タスクが「有効」か——同じプロジェクトにあり、削除されていないか。
///
/// タスクの削除はソフトデリート（`deleted_at`）で `deferred_task_id` の外部キーは
/// 外れないため、リンクが残っているかでは判定できない。リンクだけを見て再オープン
/// すると、利用者が消したタスクを黙って復活させてしまう（仕様 §3）。
async fn find_live_deferred_task<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
) -> Result<Option<tasks::Model>, sea_orm::DbErr> {
    tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        // 完了・再開は担当者ごとの完了と合わせて判定するので、タスク行を先にロックする
        .lock(LockType::NoKeyUpdate)
        .one(db)
        .await
}

/// 畳んであった繰り延べ先タスクを開き直す。
///
/// 繰り延べを往復するたびに起票すると `seq_id` と通知を消費してタスク一覧が同じ内容で
/// 埋まるので、有効なタスクが残っていれば使い回す（仕様 §3）。
///
/// ステータスが変わったときだけ履歴・通知・書き戻しの要求を出す。戻り値は、確定後に
/// 書き戻しのジョブを登録してよいか。
async fn reopen_deferred_task<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task: tasks::Model,
    default_status: &project_statuses::Model,
    actor_id: Uuid,
) -> Result<bool, AppError> {
    let current = project_statuses::Entity::find_by_id(task.status_id)
        .one(db)
        .await?
        .ok_or(AppError::NotFound)?;
    // 完了から未完了へ戻すときは、担当者ごとの完了も全員やり直しにする（既定が完了なら完了のまま移るので消さない）
    let reopened = current.is_done() && !default_status.is_done();
    let task_id = task.id;
    let completed_at = crate::statuses::completed_at_in(default_status, task.completed_at);
    let mut active: tasks::ActiveModel = task.into();
    active.status_id = Set(default_status.id);
    active.completed_at = Set(completed_at);
    let auto_progress = !current.is_done()
        && default_status.is_done()
        && crate::task_progress::enabled(db, project_id).await?;
    crate::task_progress::apply(
        &mut active,
        Some((current.is_done(), default_status.is_done())),
        auto_progress,
        None,
    );
    active.updated_at = Set(chrono::Utc::now().into());
    active.update(db).await?;
    if reopened {
        crate::task_completion::reset_assignee_completions(db, task_id).await?;
    }
    if current.id == default_status.id {
        return Ok(false);
    }
    dispatch_deferred_status_change(
        db,
        project_id,
        task_id,
        actor_id,
        current.name,
        default_status.name.clone(),
    )
    .await
}

/// 繰り延べ先タスクのステータスの変更を出来事として渡す。戻り値は書き戻しの要求を立てたか
async fn dispatch_deferred_status_change<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    actor_id: Uuid,
    from: String,
    to: String,
) -> Result<bool, AppError> {
    let ctx = TaskEventContext {
        project_id,
        task_id,
        actor_id: Some(actor_id),
        notify: true,
    };
    dispatch(db, &ctx, TaskEvent::StatusChanged { from, to }).await?;
    Ok(dispatch(db, &ctx, TaskEvent::Updated).await?.pending_push)
}

/// 繰り延べ先の通常タスクを起票する。
///
/// 指摘の内容をタスク本文に写し、優先度は Low 固定。ステータスは呼び出し側が
/// タスク行より先に取ったプロジェクトの既定ステータス。
///
/// 説明文は指摘の本文の写しなので、メンションの印があっても名指しの通知もウォッチャーの
/// 登録もしない（利用者がタスクで名指ししたものではない）。
async fn create_deferred_task<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    status: &project_statuses::Model,
    finding: &review_findings::Model,
    review: &reviews::Model,
    actor_id: Uuid,
) -> Result<tasks::Model, AppError> {
    let seq_id = crate::tasks::next_seq_id(db, project_id).await?;
    let now = chrono::Utc::now();

    let location = match (&finding.file, finding.line) {
        (Some(file), Some(line)) => format!("\n\n対象: `{file}:{line}`"),
        (Some(file), None) => format!("\n\n対象: `{file}`"),
        _ => String::new(),
    };
    let description = format!(
        "PR #{} R{} のレビュー指摘（{:?}）を繰り延べたタスク。\n\n{}{}",
        round_target(db, review).await?.pull_request.number,
        review.round,
        finding.severity,
        finding.body,
        location
    );

    crate::user_guard::ensure_active_actor(db, actor_id).await?;
    let mut active = tasks::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        seq_id: Set(seq_id),
        title: Set(format!("{DEFERRED_TASK_PREFIX} {}", finding.title)),
        description: Set(Some(description)),
        status_id: Set(status.id),
        priority: Set(tasks::TaskPriority::Low),
        progress_pct: Set(0),
        progress_before_done: Set(None),
        parent_task_id: Set(None),
        milestone_id: Set(None),
        sprint_id: Set(None),
        soft_deadline: Set(None),
        hard_deadline: Set(None),
        planned_start_on: Set(None),
        require_all_assignees_done: Set(false),
        task_type_id: Set(None),
        members_only: Set(false),
        created_via: Set(Some(tasks::TaskCreatedVia::Review)),
        estimated_minutes: Set(None),
        is_archived: Set(false),
        created_by: Set(actor_id),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
        completed_at: Set(crate::statuses::completed_at_in(status, None)),
        deleted_at: Set(None),
    };
    let auto_progress = status.is_done() && crate::task_progress::enabled(db, project_id).await?;
    crate::task_progress::apply(
        &mut active,
        Some((false, status.is_done())),
        auto_progress,
        None,
    );
    let task = active.insert(db).await?;

    // リンクが無いので書き戻しの要求（Updated）は渡さない
    dispatch(
        db,
        &TaskEventContext {
            project_id,
            task_id: task.id,
            actor_id: Some(actor_id),
            notify: true,
        },
        TaskEvent::Created {
            task: &task,
            status_name: &status.name,
            assignees: &[],
            mentioned: &[],
        },
    )
    .await?;

    Ok(task)
}

/// 繰り延べを取り消すとき、自動起票したタスクを完了させる。
///
/// 二重管理を作らないための後始末。既に消えている・見つからない場合は何もしない
/// （指摘側のリンクは呼び出し側が NULL に戻す）。
///
/// 既定の完了へ移したときだけ履歴・通知・書き戻しの要求を出す。開いたまま残す・
/// ソフト削除する・既に既定の完了に居るときは何も出さない。戻り値は、確定後に
/// 書き戻しのジョブを登録してよいか。
pub async fn close_deferred_task<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    task_id: Uuid,
    actor_id: Uuid,
) -> Result<bool, AppError> {
    // 移す先（既定の完了）はタスク行より先に取る
    let done = crate::statuses::lock_default_done_status(db, project_id).await?;
    let Some(task) = tasks::Entity::find_by_id(task_id)
        .filter(tasks::Column::ProjectId.eq(project_id))
        .filter(tasks::Column::DeletedAt.is_null())
        .lock(LockType::NoKeyUpdate)
        .one(db)
        .await?
    else {
        return Ok(false);
    };

    // 担当者全員の完了が必要なタスクは、未完了の担当者が残るかぎり完了にしない
    // （PR マージの自動完了と同じ判定）。タスクは開いたまま残り、手で完了にする
    if done.is_some() && crate::task_completion::has_pending_assignees(db, &task).await? {
        tracing::info!(
            task_id = %task.id,
            "deferred task still has assignees who have not completed their part; leaving it open"
        );
        return Ok(false);
    }

    let now = chrono::Utc::now();
    let from_status_id = task.status_id;
    let completed_at = task.completed_at;
    let mut active: tasks::ActiveModel = task.into();
    // 完了ステータスがあれば完了に、無ければソフト削除で残さない。既定の完了が完了でない
    // ステータスを指す壊れた参照（API からは作れない）でも `done` は None になり、ソフト削除になる
    let moved_to = match done {
        Some(status) => {
            active.status_id = Set(status.id);
            active.completed_at = Set(crate::statuses::completed_at_in(&status, completed_at));
            let was_done = project_statuses::Entity::find_by_id(from_status_id)
                .one(db)
                .await?
                .is_some_and(|from| from.is_done());
            let auto_progress = !was_done && crate::task_progress::enabled(db, project_id).await?;
            crate::task_progress::apply(&mut active, Some((was_done, true)), auto_progress, None);
            (status.id != from_status_id).then_some(status.name)
        }
        None => {
            active.deleted_at = Set(Some(now.into()));
            None
        }
    };
    active.updated_at = Set(now.into());
    active.update(db).await?;

    let Some(to) = moved_to else {
        return Ok(false);
    };
    let from = crate::task_activities::status_name(db, from_status_id).await?;
    dispatch_deferred_status_change(db, project_id, task_id, actor_id, from, to).await
}

/// 指摘 1 件を新しい状態へ進める（履歴の記録込み）。
///
/// 呼び出し側はトランザクションを渡すこと。繰り延べ先タスクの作成・クローズが
/// 失敗したら指摘の状態も変えない（仕様 §10 の「不整合を作らない」）。
///
/// 戻り値の 2 つ目は、確定後に書き戻しのジョブを登録するタスク（要求を立てたときだけ）。
pub async fn apply_transition<C: ConnectionTrait>(
    db: &C,
    finding: review_findings::Model,
    review: &reviews::Model,
    to: FindingState,
    actor_id: Uuid,
    note: Option<String>,
) -> Result<(review_findings::Model, Option<Uuid>), AppError> {
    ensure_transition_allowed(db, &finding, review, to, actor_id).await?;

    let from = finding.state;
    let now = chrono::Utc::now();

    // 繰り延べの出入りで、リンク先タスクを作る／畳む。
    // 不変条件は「常に同じ物理タスク」ではなく「同時に存在する有効なタスクは 1 件」
    let mut deferred_task_id = finding.deferred_task_id;
    let mut pending_push = None;
    if to == FindingState::Deferred {
        // 移す先（既定のステータス）は、指摘の行の後・タスク行（作成では採番の行）より先に取る
        let default_status = crate::statuses::lock_default_status(db, review.project_id)
            .await?
            .ok_or(ReviewError::NoDefaultStatus(review.project_id))?;
        // 前回のタスクが残っていれば開き直し、消えていれば代替を 1 件起票する
        let live = match finding.deferred_task_id {
            Some(task_id) => find_live_deferred_task(db, review.project_id, task_id).await?,
            None => None,
        };
        match live {
            Some(task) => {
                let task_id = task.id;
                if reopen_deferred_task(db, review.project_id, task, &default_status, actor_id)
                    .await?
                {
                    pending_push = Some(task_id);
                }
                deferred_task_id = Some(task_id);
            }
            None => {
                let task = create_deferred_task(
                    db,
                    review.project_id,
                    &default_status,
                    &finding,
                    review,
                    actor_id,
                )
                .await?;
                deferred_task_id = Some(task.id);
            }
        }
    } else if from == FindingState::Deferred
        && let Some(task_id) = finding.deferred_task_id
        // リンクは残す。次の繰り延べで開き直せるようにするため
        // （消えていれば代替を起票してリンクを差し替える）
        && close_deferred_task(db, review.project_id, task_id, actor_id).await?
    {
        pending_push = Some(task_id);
    }

    let finding_id = finding.id;
    let mut active: review_findings::ActiveModel = finding.into();
    active.state = Set(to);
    active.deferred_task_id = Set(deferred_task_id);
    // 誰が直したかは verified の判定に使うので、fixed を出るときに消さない
    // （差し戻し後に同じ人が verified へ進めるのを防ぐ）
    if to == FindingState::Fixed {
        active.fixed_by = Set(Some(actor_id));
    }
    active.updated_at = Set(now.into());
    let updated = active.update(db).await?;

    record_transition(db, finding_id, actor_id, Some(from), to, note).await?;

    Ok((updated, pending_push))
}

/// 指摘の内容の直し（TASK-577）。`None` の欄は変えない。`file` / `line` は `Some(None)` で消す。
///
/// 重大度は持たない（直せない）。マージ可否の集計は重大度で数えるので、直しで集計は変わらない。
#[derive(Debug, Clone, Default)]
pub struct FindingEdit {
    pub title: Option<String>,
    pub body: Option<String>,
    pub file: Option<Option<String>>,
    pub line: Option<Option<i32>>,
}

impl From<payload::reviews::UpdateFindingContentRequest> for FindingEdit {
    fn from(request: payload::reviews::UpdateFindingContentRequest) -> Self {
        Self {
            title: request.title,
            body: request.body,
            file: request.file,
            line: request.line,
        }
    }
}

/// 内容の直しの可否。直せるのはその指摘を含むラウンドの作成者だけで、`open` の間だけ。
///
/// 作成者かどうかを先に見る。作成者でない人には、状態を手がかりにした 409 ではなく 403 を返す。
/// 状態を `open` に限るのは、修正側が着手や修正の宣言をした後に指摘の中身が変わると、
/// 何を直したのかの記録が食い違うため。
pub fn check_edit(
    finding: &review_findings::Model,
    review: &reviews::Model,
    actor_id: Uuid,
) -> Result<(), ReviewError> {
    if review.reviewer_id != actor_id {
        return Err(ReviewError::EditorOnly);
    }
    if finding.state != FindingState::Open {
        return Err(ReviewError::NotEditable(finding.state));
    }
    Ok(())
}

/// 直しで変わる欄を `(欄の名, 前, 後)` で並べる。今と同じ値の欄は含めない。
///
/// 値は履歴の表と同じく文字列で持つ（`line` は 10 進の字、`None` は「無い」）。
pub fn edit_changes(
    finding: &review_findings::Model,
    edit: &FindingEdit,
) -> Vec<(&'static str, Option<String>, Option<String>)> {
    let mut changes = Vec::new();
    if let Some(title) = &edit.title
        && *title != finding.title
    {
        changes.push(("title", Some(finding.title.clone()), Some(title.clone())));
    }
    if let Some(body) = &edit.body
        && *body != finding.body
    {
        changes.push(("body", Some(finding.body.clone()), Some(body.clone())));
    }
    if let Some(file) = &edit.file
        && *file != finding.file
    {
        changes.push(("file", finding.file.clone(), file.clone()));
    }
    if let Some(line) = edit.line
        && line != finding.line
    {
        changes.push((
            "line",
            finding.line.map(|value| value.to_string()),
            line.map(|value| value.to_string()),
        ));
    }
    changes
}

/// 指摘の内容を直し、変わった欄を `review_finding_edits` に残す（TASK-577）。
///
/// 変わる欄が無ければ何も書かず、元の行と `false` を返す。`true` は書いたことを表し、
/// 呼び出し側は要約の更新ジョブを積むかの判断に使う。
pub async fn apply_edit<C: ConnectionTrait>(
    db: &C,
    finding: review_findings::Model,
    review: &reviews::Model,
    edit: FindingEdit,
    actor_id: Uuid,
) -> Result<(review_findings::Model, bool), ReviewError> {
    check_edit(&finding, review, actor_id)?;
    let changes = edit_changes(&finding, &edit);
    if changes.is_empty() {
        return Ok((finding, false));
    }

    let now = chrono::Utc::now();
    let finding_id = finding.id;
    let mut active: review_findings::ActiveModel = finding.into();
    if let Some(title) = edit.title {
        active.title = Set(title);
    }
    if let Some(body) = edit.body {
        active.body = Set(body);
    }
    if let Some(file) = edit.file {
        active.file = Set(file);
    }
    if let Some(line) = edit.line {
        active.line = Set(line);
    }
    active.edited_at = Set(Some(now.into()));
    active.updated_at = Set(now.into());
    let updated = active.update(db).await?;

    // 同じ直しで変わった欄は edit_id で束ね、時刻も揃える
    let edit_id = Uuid::new_v4();
    entity::review_finding_edits::Entity::insert_many(changes.into_iter().map(
        |(field, before, after)| entity::review_finding_edits::ActiveModel {
            id: Set(Uuid::new_v4()),
            finding_id: Set(finding_id),
            edit_id: Set(edit_id),
            actor_id: Set(actor_id),
            field: Set(field.to_owned()),
            before_value: Set(before),
            after_value: Set(after),
            created_at: Set(now.into()),
        },
    ))
    .exec(db)
    .await?;

    Ok((updated, true))
}

/// 遷移履歴を 1 行残す。`from` が `None` の行は起票（登録）を表す。
pub async fn record_transition<C: ConnectionTrait>(
    db: &C,
    finding_id: Uuid,
    actor_id: Uuid,
    from: Option<FindingState>,
    to: FindingState,
    note: Option<String>,
) -> Result<(), sea_orm::DbErr> {
    entity::review_finding_transitions::ActiveModel {
        id: Set(Uuid::new_v4()),
        finding_id: Set(finding_id),
        actor_id: Set(actor_id),
        from_state: Set(from),
        to_state: Set(to),
        note: Set(note),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await?;
    Ok(())
}

/// 代行で棄却された指摘の件数。
///
/// 代行の条件（作成者がテナントから居なくなっていること）はオーナーと `Admin` が除名で
/// 作れるので、防ぐ代わりに痕跡を残す（仕様 §2 / §5）。数え方は「`rejected` へ
/// 遷移させたのがその指摘を出したラウンドの作成者以外」——代行できるのは
/// オーナーとテナント `Admin` だけなので、これで代行だけが数えられる。
///
/// 数えるのは**指摘の件数**であって遷移の回数ではない。`rejected → open` は
/// 通るので、同じ指摘を open と rejected の間で往復させると遷移は何度でも増える。
/// 回数で出すと、指摘 1 件の痕跡が「代行での棄却 5 件」に見える。
pub async fn owner_override_rejection_count<C: DbConn>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<u64, sea_orm::DbErr> {
    let db = db.conn();
    let rounds = scoped_rounds(project_id, repo, pr_number).all(db).await?;
    if rounds.is_empty() {
        return Ok(0);
    }
    let reviewer_by_review: std::collections::HashMap<Uuid, Uuid> =
        rounds.iter().map(|r| (r.id, r.reviewer_id)).collect();

    let rows: Vec<(Uuid, Uuid, Uuid)> = entity::review_finding_transitions::Entity::find()
        .inner_join(review_findings::Entity)
        .filter(review_findings::Column::ReviewId.is_in(reviewer_by_review.keys().copied()))
        .filter(entity::review_finding_transitions::Column::ToState.eq(FindingState::Rejected))
        .select_only()
        .column(review_findings::Column::ReviewId)
        .column(entity::review_finding_transitions::Column::ActorId)
        .column(entity::review_finding_transitions::Column::FindingId)
        .into_tuple()
        .all(db)
        .await?;

    let findings: std::collections::HashSet<Uuid> = rows
        .into_iter()
        .filter(|(review_id, actor_id, _)| {
            reviewer_by_review
                .get(review_id)
                .is_some_and(|reviewer_id| reviewer_id != actor_id)
        })
        .map(|(_, _, finding_id)| finding_id)
        .collect();

    Ok(findings.len() as u64)
}

/// PR 単位の集計（重大度 × 状態の件数）。
pub async fn severity_state_counts<C: DbConn>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<Vec<(FindingSeverity, FindingState, u64)>, sea_orm::DbErr> {
    let db = db.conn();
    let rows: Vec<(FindingSeverity, FindingState, i64)> = review_findings::Entity::find()
        .inner_join(reviews::Entity)
        .filter(repo.condition(project_id, Some(pr_number)))
        .select_only()
        .column(review_findings::Column::Severity)
        .column(review_findings::Column::State)
        .column_as(review_findings::Column::Id.count(), "count")
        .group_by(review_findings::Column::Severity)
        .group_by(review_findings::Column::State)
        .into_tuple()
        .all(db)
        .await?;

    Ok(rows
        .into_iter()
        .map(|(severity, state, count)| (severity, state, count.max(0) as u64))
        .collect())
}

/// Bot の review の状態（変更の要求・承認・その解除）を変える PR／MR。区間のロックの鍵と、同じ PR／MR を
/// 連携している他のプロジェクトを探す鍵を兼ねる。forge に依らない。
#[derive(Debug, Clone, Copy)]
pub struct ForgePullRequestKey<'a> {
    /// forge の種別（`github` / `forgejo` / `gitlab`）
    pub host: &'a str,
    pub host_url: &'a str,
    /// ホストの数値の repo id。GitLab と Forgejo は持つ。GitHub は持たないので `None` で、名前で比べる
    pub repo_id: Option<i64>,
    pub owner: &'a str,
    pub name: &'a str,
    /// PR 番号／MR の iid
    pub number: i32,
}

/// [`lock_review_state`] の advisory lock のクラス（2 引数の 1 つ目）。他の用途と空間を分ける
pub const REVIEW_STATE_LOCK_CLASS: i32 = 7472;

/// [`lock_review_state`] が待つ既定の上限。越えたら Err（ジョブの再試行に任せる）
pub const REVIEW_STATE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 区間（forge の読み → 撃つ → 確かめ）の既定の上限。越えたら呼び手が transaction を rollback で
/// 閉じてロックを外し、Err にする
pub const REVIEW_STATE_SECTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// 区間の内で文と文の間が空いてよい上限。区間の上限（[`REVIEW_STATE_SECTION_TIMEOUT`]）より必ず長い。
/// 区間の上限が先に切れるのが常で、これは process が固まった時の最後の守り（Postgres が接続を切る）
pub const REVIEW_STATE_IDLE_TIMEOUT: &str = "5min";
const _: () = assert!(REVIEW_STATE_SECTION_TIMEOUT.as_secs() < 5 * 60);

/// 区間の上限の組。既定は [`REVIEW_STATE_LOCK_TIMEOUT`] と [`REVIEW_STATE_SECTION_TIMEOUT`]（試験で縮める）
#[derive(Debug, Clone, Copy)]
pub struct ReviewStateLimits {
    pub lock_timeout: std::time::Duration,
    pub section_timeout: std::time::Duration,
}

impl Default for ReviewStateLimits {
    fn default() -> Self {
        Self {
            lock_timeout: REVIEW_STATE_LOCK_TIMEOUT,
            section_timeout: REVIEW_STATE_SECTION_TIMEOUT,
        }
    }
}

/// [`lock_review_state`] の鍵。`host` が forge の種別。repo は数値の id があればそれ、無ければ
/// `owner/name` を小文字にした物。種類（変更の要求・承認・解除）は含めない（PR／MR の Bot の review の
/// 状態は一つで、全てを直列にする）。`hashtext` は 32 bit なので別の鍵と重なりうるが、重なっても
/// 無駄に直列になるだけで、誤りにはならないので許す
pub fn review_state_lock_key(key: &ForgePullRequestKey<'_>) -> String {
    let repo = match key.repo_id {
        Some(id) => id.to_string(),
        None => format!("{}/{}", key.owner, key.name).to_lowercase(),
    };
    format!(
        "forge_review_state:{}:{}:{repo}:{}",
        key.host, key.host_url, key.number
    )
}

/// transaction を始め、その PR／MR の Bot の review の状態を変える区間のロックを取って返す。
/// commit・rollback・接続の切断のどれでも外れる。
///
/// 要約のジョブはプロジェクトごとに走るので、同じ PR／MR を連携する別のプロジェクトのジョブが並びうる。
/// 一方が「他のプロジェクトに未解決は無い」と読んでから解除するまでの間に、他方が変更の要求を付けると、
/// 未解決があるのに外れたままになる。付与・解除・承認を、ホストの PR／MR ごとにこのロックで直列にする。
///
/// 区間の内には forge の読み → 撃つ → 確かめの読み直しの全てを置き、解除・承認の側は
/// [`other_project_blocks_at_head`]、付与の側は [`project_blocks_at_head`] で読み直してから決める。
/// 区間の内の DB の読みは全て返した transaction で行う（待ち手が pool を使い切っても、握り手が詰まらない）。
/// 区間全体は呼び手が [`REVIEW_STATE_SECTION_TIMEOUT`] などで包み、越えたら rollback で閉じる。
///
/// Postgres の transaction 単位の advisory lock で、forge の API を待つ間も持つ（その間、DB の接続を
/// 1 本握る）。取る順は、要約の更新のロック（Redis、project_id を含む）と要約・通知の DB の transaction を
/// 閉じた後。引数を pool（`DatabaseConnection`）に限るので、開いた transaction の中からは取れない。
/// 区間の内では行のロックも要約の更新のロックも取らないので、輪にならない。
/// 取れなければ `lock_timeout` まで待ち、越えたら Err。
pub async fn lock_review_state(
    db: &sea_orm::DatabaseConnection,
    key: &ForgePullRequestKey<'_>,
    lock_timeout: std::time::Duration,
) -> Result<sea_orm::DatabaseTransaction, DbErr> {
    let txn = db.begin().await?;
    let backend = txn.get_database_backend();
    // SET は値を bind で受けないので、数と定数をそのまま書く（文は一つずつ撃つ）
    for setting in [
        format!("SET LOCAL lock_timeout = '{}ms'", lock_timeout.as_millis()),
        format!("SET LOCAL idle_in_transaction_session_timeout = '{REVIEW_STATE_IDLE_TIMEOUT}'"),
    ] {
        txn.execute_raw(Statement::from_string(backend, setting))
            .await?;
    }
    txn.execute_raw(Statement::from_sql_and_values(
        backend,
        "SELECT pg_advisory_xact_lock($1, hashtext($2))",
        [
            REVIEW_STATE_LOCK_CLASS.into(),
            review_state_lock_key(key).into(),
        ],
    ))
    .await?;
    Ok(txn)
}

/// 連携の行から、その PR／MR の [`ForgePullRequestKey`]（ロックの鍵と、同じ PR／MR を連携する他の
/// プロジェクトを探す鍵を兼ねる）。GitHub は repo の数値 id を持たないので名前で比べる。
pub fn pull_request_key(integration: &Integration, number: i32) -> ForgePullRequestKey<'_> {
    match integration {
        Integration::Github(row) => ForgePullRequestKey {
            host: integration.host(),
            host_url: integration.host_url(),
            repo_id: None,
            owner: &row.repo_owner,
            name: &row.repo_name,
            number,
        },
        Integration::Forgejo(row) => ForgePullRequestKey {
            host: integration.host(),
            host_url: &row.host_url,
            repo_id: Some(row.repo_id),
            owner: &row.repo_owner,
            name: &row.repo_name,
            number,
        },
        Integration::Gitlab(row) => ForgePullRequestKey {
            host: integration.host(),
            host_url: &row.host_url,
            repo_id: Some(row.repo_id),
            owner: &row.repo_owner,
            name: &row.repo_name,
            number,
        },
    }
}

/// 同じホストの同じリポジトリを連携している、`project_id` **以外**のプロジェクトの連携の行。
/// 中身（指摘）は読まない。他のプロジェクトの要約のジョブを積む時と、
/// [`other_project_blocks_at_head`] が同じ集合を引く。
///
/// `repo_id` があれば連携行の `repo_id` で、無ければリポジトリの行の名前（大小を区別しない）で探す。
pub async fn other_project_integrations<C: DbConn>(
    db: &C,
    project_id: Uuid,
    key: &ForgePullRequestKey<'_>,
) -> Result<Vec<Integration>, DbErr> {
    let db = db.conn();
    let others = forge_integrations::Entity::find()
        .filter(forge_integrations::Column::Host.eq(key.host))
        .filter(forge_integrations::Column::HostUrl.eq(key.host_url))
        .filter(forge_integrations::Column::ProjectId.ne(project_id));
    let others = match key.repo_id {
        Some(repo_id) => others.filter(forge_integrations::Column::RepoId.eq(repo_id)),
        None => others.filter(forge_integrations::Column::RepositoryId.in_subquery(
            crate::forge::repository::ids_by_name(
                key.host,
                key.host_url,
                key.owner,
                key.name,
                true,
            ),
        )),
    };
    let models = others.all(db).await?;
    // 連携行は名前を持たず、リポジトリの行（`forge_repositories`）を指す。名前はそこから引く
    integration::resolve(db, models).await
}

/// 同じホストの同じリポジトリの同じ PR／MR を連携している**他の**プロジェクトが、`head_sha` に未解決の
/// High / Medium を持つか。返すのは有無だけで、他のプロジェクトの指摘は読み出さない。
///
/// Bot は forge のインスタンスで一人なので、Bot の review の状態は PR／MR に一つ。一方、要約はプロジェクト
/// ごとに判じる。プロジェクト A が付けた変更の要求を、指摘の無いプロジェクト B の要約が外さない（承認しない）
/// よう、[`lock_review_state`] の区間の内でこれを読み直してから決める。
///
/// 他のプロジェクトの連携行は、`repo_id` があれば連携行の `repo_id` で、無ければリポジトリの行の名前
/// （大小を区別しない）で探す。数えるのは、最新のラウンドがこの `head_sha` に出ているものだけ（そのプロジェ
/// クトの要約が付けるのも、この head のときだけ）。
pub async fn other_project_blocks_at_head<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    key: &ForgePullRequestKey<'_>,
    head_sha: &str,
) -> Result<bool, DbErr> {
    for other in other_project_integrations(db, project_id, key).await? {
        let repo = RepoRef::from_integration(Some(&other));
        if project_blocks_at_head(db, other.project_id(), &repo, key.number, head_sha).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// そのプロジェクトの最新のラウンドが `head_sha` に出ていて、High / Medium の未解決が残るか。
/// 返すのは有無だけ。付与の側は [`lock_review_state`] の区間の内で自分の分をこれで読み直し、
/// 無くなっておれば付けない。件数の定義は [`blocking_count`] に任せる。
pub async fn project_blocks_at_head<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
    head_sha: &str,
) -> Result<bool, DbErr> {
    if latest_head_sha(db, project_id, repo, pr_number)
        .await?
        .as_deref()
        != Some(head_sha)
    {
        return Ok(false);
    }
    let counts = severity_state_counts(db, project_id, repo, pr_number).await?;
    Ok(blocking_count(&counts) > 0)
}

/// マージを塞いでいる指摘の件数（High / Medium かつ open / fixing / help_wanted / fixed）。
pub fn blocking_count(counts: &[(FindingSeverity, FindingState, u64)]) -> u64 {
    counts
        .iter()
        .filter(|(severity, state, _)| severity.blocks_merge() && state.counts_as_unresolved())
        .map(|(_, _, count)| *count)
        .sum()
}

/// マージ判定の表示区分。上から順に最初に当たったものを返す（仕様 §5）。
pub fn review_gate(
    linked: bool,
    rounds: i32,
    blocking: u64,
    cached_pr_head_sha: Option<&str>,
    latest_head_sha: Option<&str>,
) -> ReviewGate {
    if !linked {
        ReviewGate::Unlinked
    } else if rounds == 0 {
        ReviewGate::Unreviewed
    } else if blocking > 0 {
        ReviewGate::Blocked
    } else if cached_pr_head_sha.is_none() {
        ReviewGate::StaleUnknown
    } else if cached_pr_head_sha != latest_head_sha {
        ReviewGate::Outdated
    } else {
        ReviewGate::Ready
    }
}

/// 最新ラウンドがレビューした commit。ラウンドが無ければ `None`。
///
/// 現在の HEAD と突き合わせるのは呼び出し側（CLI）。読み取り API から GitHub を
/// 呼ばないのは、マージ前ゲートの応答時間と可用性を GitHub に握らせないため（仕様 §5）。
pub async fn latest_head_sha<C: DbConn>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<Option<String>, sea_orm::DbErr> {
    let db = db.conn();
    let latest: Option<String> = review_rounds(project_id, repo, pr_number)
        .select_only()
        .column(reviews::Column::HeadSha)
        .order_by_desc(reviews::Column::Round)
        .into_tuple()
        .one(db)
        .await?;
    Ok(latest)
}

/// `head_sha` に対するラウンドを出したレビュワー（重複なし）。
/// マージ可でなくなったとき、承認の取り消しや変更要求の対象を決めるのに使う。
pub async fn reviewer_ids_at_head<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
    head_sha: &str,
) -> Result<Vec<Uuid>, sea_orm::DbErr> {
    review_rounds(project_id, repo, pr_number)
        .filter(reviews::Column::HeadSha.eq(head_sha))
        .select_only()
        .column(reviews::Column::ReviewerId)
        .distinct()
        .into_tuple()
        .all(db)
        .await
}

/// 本人名義で自動で出すレビューの操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoReviewAction {
    /// 承認（取り消された承認の再承認も含む）
    Approve,
    /// 新規の変更要求と承認の取り消し
    RequestChanges,
}

/// `ids` のうち、`action` を自動で行う設定が有効な人の ID。
///
/// 見つからない人（消された利用者など）と凍結された人は含めない。消された利用者の行は
/// 墓標として残り、設定の列もそのまま残るので、`is_suspended` で外す（ジョブがトークンを
/// 引いてからロックを待つ間に削除された場合も、ここで外れる）。DB エラーはそのまま返す
/// （呼び出し側は設定を確かめられない人に投稿しない）。
pub async fn enabled_reviewers<C: ConnectionTrait>(
    db: &C,
    ids: &[Uuid],
    action: AutoReviewAction,
) -> Result<HashSet<Uuid>, sea_orm::DbErr> {
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let column = match action {
        AutoReviewAction::Approve => users::Column::ReviewAutoApprove,
        AutoReviewAction::RequestChanges => users::Column::ReviewAutoRequestChanges,
    };
    let enabled: Vec<Uuid> = users::Entity::find()
        .filter(users::Column::Id.is_in(ids.iter().copied()))
        .filter(users::Column::IsSuspended.eq(false))
        .filter(column.eq(true))
        .select_only()
        .column(users::Column::Id)
        .into_tuple()
        .all(db)
        .await?;
    Ok(enabled.into_iter().collect())
}

/// High / Medium の未解決指摘を含むラウンドを出したレビュワー（重複なし、head は問わない）。
/// 変更要求は指摘を出した本人の名義で出すので、その人を決めるのに使う。
///
/// 重大度と状態の判定は [`FindingSeverity::blocks_merge`] / [`FindingState::counts_as_unresolved`]
/// に任せ、SQL には書き写さない（定義を 1 か所に保つ）。
pub async fn reviewer_ids_with_blocking_findings<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<Vec<Uuid>, sea_orm::DbErr> {
    let rows: Vec<(Uuid, FindingSeverity, FindingState)> = review_findings::Entity::find()
        .inner_join(reviews::Entity)
        .filter(repo.condition(project_id, Some(pr_number)))
        .select_only()
        .column(reviews::Column::ReviewerId)
        .column(review_findings::Column::Severity)
        .column(review_findings::Column::State)
        .distinct()
        .into_tuple()
        .all(db)
        .await?;

    let mut ids: Vec<Uuid> = Vec::new();
    for (reviewer_id, severity, state) in rows {
        if severity.blocks_merge() && state.counts_as_unresolved() && !ids.contains(&reviewer_id) {
            ids.push(reviewer_id);
        }
    }
    Ok(ids)
}

/// PR 行の head と、PR 行を最後に更新した時刻。webhook（push）と要約ジョブが更新する。
///
/// 画面はこれと最新ラウンドの `head_sha` を比べて「レビューが古い」を出す。
/// 時刻を添えて「いつ時点の head か」を示す（仕様 §5 / §8）。PR 行が無ければどちらも `None`
pub async fn cached_pr_head<C: DbConn>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<(Option<String>, Option<chrono::DateTime<chrono::Utc>>), sea_orm::DbErr> {
    let db = db.conn();
    Ok(
        match find_pull_request(db, project_id, repo, pr_number).await? {
            Some(row) => {
                let at = row
                    .head_sha
                    .is_some()
                    .then(|| row.updated_at.with_timezone(&chrono::Utc));
                (row.head_sha, at)
            }
            None => (None, None),
        },
    )
}

/// PR 内のレビューのラウンド数（= 引き継ぎの写しを除く最大の round）。
pub async fn round_count<C: DbConn>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<i32, sea_orm::DbErr> {
    let db = db.conn();
    let last: Option<i32> = review_rounds(project_id, repo, pr_number)
        .select_only()
        .column(reviews::Column::Round)
        .order_by_desc(reviews::Column::Round)
        .into_tuple()
        .one(db)
        .await?;
    Ok(last.unwrap_or(0))
}

/// PR 一覧の集計が使う列だけ（総評 `summary` を読まない）。
#[derive(Debug, Clone, FromQueryResult)]
struct RoundRow {
    id: Uuid,
    project_id: Uuid,
    pull_request_id: Uuid,
    round: i32,
    carried_by: Option<Uuid>,
    created_at: DateTimeWithTimeZone,
    head_sha: String,
}

/// [`RoundRow`] の列だけを引くクエリ。
fn round_rows() -> Select<reviews::Entity> {
    reviews::Entity::find()
        .select_only()
        .column(reviews::Column::Id)
        .column(reviews::Column::ProjectId)
        .column(reviews::Column::PullRequestId)
        .column(reviews::Column::Round)
        .column(reviews::Column::CarriedBy)
        .column(reviews::Column::CreatedAt)
        .column(reviews::Column::HeadSha)
}

/// レビューのある PR を、集計つきで新しい順に返す。
///
/// 画面の PR 一覧が使う。ラウンドと指摘をそれぞれ 1 回ずつ引いてメモリで畳む
/// （PR ごとにクエリを出すと件数に比例して往復が増える）。
pub async fn reviewed_pull_requests<C: DbConn>(
    db: &C,
    repo: &RepoRef,
    project_id: Uuid,
) -> Result<Vec<ReviewedPullRequest>, sea_orm::DbErr> {
    let db = db.conn();
    // 現在の連携先のラウンドだけを見る。連携を差し替えた後に旧リポジトリの
    // PR が一覧へ混ざらないようにする（仕様 §3）
    let rounds = round_rows()
        .filter(repo.condition(project_id, None))
        .order_by_asc(reviews::Column::Round)
        .into_model::<RoundRow>()
        .all(db)
        .await?;
    let targets = round_targets(db, rounds.iter().map(|round| round.pull_request_id)).await?;
    let mut out: Vec<_> = aggregate_reviewed_pull_requests(db, &targets, rounds)
        .await?
        .into_iter()
        .map(|row| row.pull_request)
        .collect();
    // 新しくレビューされた PR を上に
    out.sort_by_key(|pr| std::cmp::Reverse(pr.last_reviewed_at));
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ProjectReviewedPullRequest {
    pub project_id: Uuid,
    pub latest_head_sha: Option<String>,
    pub pull_request: ReviewedPullRequest,
}

/// 指定プロジェクトの現在の連携先だけを、プロジェクト数に依らない往復で集計する。
/// 連携の無いプロジェクトは、空のリポジトリの PR 行を指すラウンドを集計する。
pub async fn reviewed_pull_requests_for_projects<C: DbConn>(
    db: &C,
    project_ids: &[Uuid],
) -> Result<Vec<ProjectReviewedPullRequest>, sea_orm::DbErr> {
    let db = db.conn();
    if project_ids.is_empty() {
        return Ok(Vec::new());
    }
    let integrations: HashMap<_, _> = integration::find_for_projects(db, project_ids)
        .await?
        .into_iter()
        .map(|row| (row.project_id(), row))
        .collect();
    let repos: HashMap<_, _> = project_ids
        .iter()
        .map(|id| (*id, RepoRef::from_integration(integrations.get(id))))
        .collect();
    let mut rounds = round_rows()
        .filter(Expr::cust_with_values(
            "project_id = ANY($1)",
            [project_ids.to_vec()],
        ))
        .order_by_asc(reviews::Column::ProjectId)
        .order_by_asc(reviews::Column::Round)
        .into_model::<RoundRow>()
        .all(db)
        .await?;
    let targets = round_targets(db, rounds.iter().map(|round| round.pull_request_id)).await?;
    rounds.retain(|round| {
        targets
            .get(&round.pull_request_id)
            .is_some_and(|target| target.repo.same_repo(&repos[&round.project_id]))
    });
    aggregate_reviewed_pull_requests(db, &targets, rounds).await
}

async fn aggregate_reviewed_pull_requests<C: ConnectionTrait>(
    db: &C,
    targets: &HashMap<Uuid, RoundTarget>,
    rounds: Vec<RoundRow>,
) -> Result<Vec<ProjectReviewedPullRequest>, sea_orm::DbErr> {
    if rounds.is_empty() {
        return Ok(Vec::new());
    }

    let review_ids: Vec<Uuid> = rounds.iter().map(|r| r.id).collect();
    let findings: Vec<(Uuid, FindingSeverity, FindingState)> = review_findings::Entity::find()
        .filter(Expr::cust_with_values("review_id = ANY($1)", [review_ids]))
        .select_only()
        .column(review_findings::Column::ReviewId)
        .column(review_findings::Column::Severity)
        .column(review_findings::Column::State)
        .into_tuple()
        .all(db)
        .await?;

    let target_of = |round: &RoundRow| {
        targets.get(&round.pull_request_id).ok_or_else(|| {
            sea_orm::DbErr::RecordNotFound(format!("forge_pull_requests {}", round.pull_request_id))
        })
    };
    let mut pr_of_review = HashMap::new();
    let mut by_pr = BTreeMap::new();
    for round in rounds {
        let target = target_of(&round)?;
        let key = (round.project_id, target.pull_request.number);
        pr_of_review.insert(round.id, key);
        let row = by_pr.entry(key).or_insert_with(|| {
            let (pr, repo) = (&target.pull_request, &target.repo);
            // 連携の無いプロジェクトの PR 行は、ラウンドを結ぶためだけの行なので PR 行として出さない
            let linked = repo.is_linked();
            ProjectReviewedPullRequest {
                project_id: round.project_id,
                latest_head_sha: None,
                pull_request: ReviewedPullRequest {
                    pr_number: pr.number,
                    rounds: 0,
                    pr_title: Some(pr.title.clone()).filter(|title| !title.is_empty()),
                    pr_author: Some(pr.author_handle.clone()).filter(|author| !author.is_empty()),
                    unresolved: 0,
                    blocking: 0,
                    blocking_fixed: 0,
                    unresolved_fixed: 0,
                    repository: linked.then(|| format!("{}/{}", repo.owner, repo.name)),
                    host: linked.then(|| repo.host.clone()),
                    host_url: linked.then(|| repo.host_url.clone()),
                    // レビューの起票で作った行は、webhook が届くまで URL が空
                    html_url: Some(pr.html_url.clone()).filter(|url| linked && !url.is_empty()),
                    last_reviewed_at: None,
                    state: if linked {
                        pr.state.into()
                    } else {
                        entity::forge_pull_requests::PullRequestState::Unknown.into()
                    },
                    merged_at: pr
                        .merged_at
                        .filter(|_| linked)
                        .map(|at| at.with_timezone(&chrono::Utc)),
                    merge_effects_processed_at: pr
                        .merge_effects_processed_at
                        .filter(|_| linked)
                        .map(|at| at.with_timezone(&chrono::Utc)),
                    pull_request_id: linked.then_some(pr.id),
                },
            }
        });
        let entry = &mut row.pull_request;
        // ラウンドは round 昇順なので、最後に見たものが最新
        if round.carried_by.is_none() {
            entry.rounds = round.round;
            entry.last_reviewed_at = Some(round.created_at.with_timezone(&chrono::Utc));
            row.latest_head_sha = Some(round.head_sha);
        }
    }

    for (review_id, severity, state) in findings {
        let Some(row) = pr_of_review
            .get(&review_id)
            .and_then(|key| by_pr.get_mut(key))
        else {
            continue;
        };
        let entry = &mut row.pull_request;
        if state.counts_as_unresolved() {
            entry.unresolved += 1;
            if state == FindingState::Fixed {
                entry.unresolved_fixed += 1;
            }
            if severity.blocks_merge() {
                entry.blocking += 1;
                if state == FindingState::Fixed {
                    entry.blocking_fixed += 1;
                }
            }
        }
    }

    Ok(by_pr.into_values().collect())
}

/// ラウンドを作る PR の行を `state = unknown` で用意する（docs/dev/features/tasks/github-tasks/index.md の「CLI との合流」）。
///
/// 既に行があれば触らない。後から届いた webhook が同じ行へ合流する。
/// 連携の無いプロジェクトのラウンドには、4 つの値が空文字のリポジトリの行に属す PR 行を作る。
/// 戻りは PR 行の `id`（`reviews.pull_request_id` に入れる）。
///
/// 同じ PR の最初の webhook と同時に走ると、`ON CONFLICT DO NOTHING` は先のトランザクションの
/// 確定を待ち、何も入れずに戻る。そのときは読み直して同じ行を使う
pub async fn ensure_pull_request_row<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<Uuid, sea_orm::DbErr> {
    let repository_id =
        crate::forge::repository::ensure(db, project_id, &repo.forge_repo()).await?;
    let find = || {
        forge_pull_requests::Entity::find()
            .select_only()
            .column(forge_pull_requests::Column::Id)
            .filter(forge_pull_requests::Column::RepositoryId.eq(repository_id))
            .filter(forge_pull_requests::Column::Number.eq(pr_number))
            .into_tuple::<Uuid>()
            .one(db)
    };
    // 在る行には INSERT を試さない。`ON CONFLICT DO NOTHING` は、その行を更新中のトランザクション
    // （要約ジョブ。PR 行 → プロジェクト行の順にロックする）の確定を待つので、プロジェクト行を
    // 掴んだ起票・引き継ぎと循環する
    if let Some(id) = find().await? {
        return Ok(id);
    }
    let inserted = db
        .query_one_raw(Statement::from_sql_and_values(
            db.get_database_backend(),
            "INSERT INTO forge_pull_requests (id, project_id, repository_id, number,
                                              title, author_handle, state, html_url, commits_complete,
                                              created_at, updated_at)
             VALUES ($1, $2, $3, $4, '', '', 'unknown', '', false, now(), now())
             ON CONFLICT (repository_id, number) DO NOTHING
             RETURNING id",
            [
                Uuid::new_v4().into(),
                project_id.into(),
                repository_id.into(),
                pr_number.into(),
            ],
        ))
        .await?;
    if let Some(row) = inserted {
        return row.try_get("", "id");
    }
    find().await?.ok_or_else(|| {
        sea_orm::DbErr::Custom(format!(
            "forge_pull_requests の行を作れなかった（project_id = {project_id}、#{pr_number}）"
        ))
    })
}

/// タスクに結ばれた PR 行ごとの、マージを塞いでいる指摘の件数（[`blocking_count`] と同じ集計）。
///
/// レビューの無い PR 行は含めない（呼び出し側で null）。`can_read_review` が偽なら空——
/// task 系のスコープしか無い PAT にレビューの中身を漏らさない。PR 行の `project_id` が
/// タスクのプロジェクトと違うものも含めない（呼び出し元がそのプロジェクトのレビューを読めるとは限らない）。
pub async fn blocking_by_task_pull_request<C: ConnectionTrait>(
    db: &C,
    task_id: Uuid,
    project_id: Uuid,
    can_read_review: bool,
) -> Result<std::collections::HashMap<Uuid, i64>, sea_orm::DbErr> {
    #[derive(sea_orm::FromQueryResult)]
    struct Row {
        pull_request_id: Uuid,
        severity: Option<FindingSeverity>,
        state: Option<FindingState>,
    }

    let mut out = std::collections::HashMap::new();
    if !can_read_review {
        return Ok(out);
    }
    // 指摘ゼロのラウンドだけの PR も 0 件として返すため、指摘は外部結合
    let rows = Row::find_by_statement(Statement::from_sql_and_values(
        db.get_database_backend(),
        "SELECT DISTINCT p.id AS pull_request_id, f.id AS finding_id, f.severity, f.state
         FROM forge_pull_request_links l
         JOIN forge_pull_requests p ON p.id = l.pull_request_id
         JOIN reviews r ON r.pull_request_id = p.id
         LEFT JOIN review_findings f ON f.review_id = r.id
         WHERE l.task_id = $1 AND p.project_id = $2",
        [task_id.into(), project_id.into()],
    ))
    .all(db)
    .await?;
    for row in rows {
        let count = out.entry(row.pull_request_id).or_insert(0);
        if let (Some(severity), Some(state)) = (row.severity, row.state)
            && severity.blocks_merge()
            && state.counts_as_unresolved()
        {
            *count += 1;
        }
    }
    Ok(out)
}

// ── GitHub 要約コメント ──────────────────────────────────────────────────

/// 要約コメントに使う 1 PR ぶんの状態。
pub struct SummarySnapshot {
    pub pr_number: i32,
    /// レビューのラウンド数（引き継ぎの写しを除く）
    pub rounds: i32,
    /// 引き継ぎの写しを含めて、ラウンドが 1 本でもあるか。要約コメントを書くかの判定に使う
    pub has_rounds: bool,
    pub counts: Vec<(FindingSeverity, FindingState, u64)>,
    pub blocking: u64,
    /// 最新ラウンドがレビューした commit
    pub latest_head_sha: Option<String>,
    /// 最新ラウンドの作成者。マージ可のとき、この人の名義で PR を Approve する
    pub latest_reviewer_id: Option<Uuid>,
    /// 投稿時に GitHub から読んだ現在の head（取れなければ `None`）
    pub current_head_sha: Option<String>,
    /// 代行で棄却された件数
    pub owner_override_rejections: u64,
    /// 最新ラウンドの総評
    pub latest_summary: String,
    /// task 側の指摘一覧への URL（設定が無ければ省く）
    pub findings_url: Option<String>,
    /// task が承認を取り消した（または変更を求めた）まま、今の head にラウンドを出していない人の GitHub login。
    /// その人の変更要求が GitHub でマージを止めるので、空でなければマージ可にしない。
    /// GitHub を読む要約ジョブが埋める（DB からは作れない）
    pub awaiting_rereview: Vec<String>,
}

impl SummarySnapshot {
    /// レビューした commit と現在の head が一致しているか。
    ///
    /// `None` は「確かめられなかった」——PR メタが取れなかったか、ラウンドが無い。
    /// 一致を確かめられないときにマージ可を出さないための三値（仕様 §7）。
    #[must_use]
    pub fn head_is_fresh(&self) -> Option<bool> {
        match (&self.latest_head_sha, &self.current_head_sha) {
            (Some(reviewed), Some(current)) => Some(reviewed == current),
            _ => None,
        }
    }

    /// 要約コメントに「マージ可」と書き、GitHub で PR を Approve する条件（仕様 §7）。
    ///
    /// 集計 API と同じ規則（レビューが 1 件も無い PR を可にしない）に加えて、
    /// レビュー後にコミットが積まれていないことを確かめる。確かめられないときも可にしない。
    /// task が変更を求めた人の再レビュー待ちが残っていても可にしない。
    #[must_use]
    pub fn merge_ready(&self) -> bool {
        self.clean_and_fresh() && self.awaiting_rereview.is_empty()
    }

    /// High / Medium の未解決が無く、レビューした commit が今の head（再レビュー待ちは見ない）。
    #[must_use]
    pub fn clean_and_fresh(&self) -> bool {
        self.blocking == 0 && self.rounds > 0 && self.head_is_fresh() == Some(true)
    }
}

/// PR 単位の状態を 1 レスポンスぶん読み出す。
pub async fn summary_snapshot<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
    current_head_sha: Option<String>,
    findings_url: Option<String>,
) -> Result<SummarySnapshot, sea_orm::DbErr> {
    let counts = severity_state_counts(db, project_id, repo, pr_number).await?;
    let blocking = blocking_count(&counts);
    let rounds = round_count(db, project_id, repo, pr_number).await?;
    let owner_override_rejections =
        owner_override_rejection_count(db, project_id, repo, pr_number).await?;

    let has_rounds = scoped_rounds(project_id, repo, pr_number)
        .one(db)
        .await?
        .is_some();
    let latest = review_rounds(project_id, repo, pr_number)
        .order_by_desc(reviews::Column::Round)
        .one(db)
        .await?;
    let (latest_summary, latest_head_sha, latest_reviewer_id) = latest
        .map(|r| (r.summary, Some(r.head_sha), Some(r.reviewer_id)))
        .unwrap_or_default();

    Ok(SummarySnapshot {
        pr_number,
        rounds,
        has_rounds,
        counts,
        blocking,
        latest_head_sha,
        latest_reviewer_id,
        current_head_sha,
        owner_override_rejections,
        latest_summary,
        findings_url,
        awaiting_rereview: Vec::new(),
    })
}

/// 要約コメントの本文（markdown）を組み立てる。
///
/// 先頭のマーカーで自分のコメントを特定するため、行頭に必ず置く。
/// 件数が 0 の組み合わせは表に出さない（読む側の負荷を上げない）。
fn short_sha(sha: Option<&str>) -> String {
    sha.map_or_else(|| "(不明)".to_string(), |s| s.chars().take(7).collect())
}

pub fn render_summary_comment(
    snapshot: &SummarySnapshot,
    marker: &str,
    updated_at: &str,
) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(out, "{marker}");
    let _ = writeln!(out, "## レビュー指摘");
    let _ = writeln!(out);

    if snapshot.merge_ready() {
        let _ = writeln!(out, "**マージ可** — High / Medium の未解決はありません。");
    } else if snapshot.clean_and_fresh() {
        let names: Vec<String> = snapshot
            .awaiting_rereview
            .iter()
            .map(|login| format!("`{login}`"))
            .collect();
        let _ = writeln!(
            out,
            "**再レビュー待ち** — High / Medium の未解決はありませんが、task が変更を求めた \
             {} の変更要求が残っています。今の HEAD（{}）をレビューしてください。",
            names.join("、"),
            short_sha(snapshot.latest_head_sha.as_deref())
        );
    } else if snapshot.blocking == 0 && snapshot.rounds > 0 {
        let _ = match snapshot.head_is_fresh() {
            Some(false) => writeln!(
                out,
                "**レビュー後に更新あり** — High / Medium の未解決はありませんが、\
                 レビューした commit（{}）より後にコミットが積まれています。",
                short_sha(snapshot.latest_head_sha.as_deref())
            ),
            _ => writeln!(
                out,
                "**鮮度不明** — High / Medium の未解決はありませんが、現在の HEAD を\
                 確認できませんでした。"
            ),
        };
    } else if snapshot.blocking == 0 && snapshot.rounds == 0 {
        // 引き継いだ指摘だけがあり、この PR のレビューはまだ無い
        let _ = writeln!(
            out,
            "**未レビュー** — 引き継いだ指摘だけがあり、この PR のレビューはまだありません。"
        );
    } else {
        let _ = writeln!(
            out,
            "**マージ不可** — High / Medium が {} 件未解決です。",
            snapshot.blocking
        );
    }
    let _ = writeln!(out);

    let total: u64 = snapshot.counts.iter().map(|(_, _, count)| count).sum();
    if total == 0 {
        let _ = writeln!(out, "指摘はありません。");
    } else {
        let _ = writeln!(out, "| 重大度 | 状態 | 件数 |");
        let _ = writeln!(out, "|---|---|---|");
        // 重大度 → 状態の順で安定させる（同じ状態なら毎回同じ本文になる）
        for severity in [
            FindingSeverity::High,
            FindingSeverity::Medium,
            FindingSeverity::Low,
            FindingSeverity::Nit,
        ] {
            for state in [
                FindingState::Open,
                FindingState::Fixing,
                FindingState::HelpWanted,
                FindingState::Fixed,
                FindingState::Verified,
                FindingState::Deferred,
                FindingState::Rejected,
            ] {
                let count: u64 = snapshot
                    .counts
                    .iter()
                    .filter(|(s, st, _)| *s == severity && *st == state)
                    .map(|(_, _, count)| *count)
                    .sum();
                if count > 0 {
                    let _ = writeln!(out, "| {severity:?} | {state:?} | {count} |");
                }
            }
        }
    }
    let _ = writeln!(out);

    if snapshot.owner_override_rejections > 0 {
        // 代行の条件はオーナーと `Admin` が作れるので、マージ可否を読むその場所に痕跡を出す
        let _ = writeln!(
            out,
            "代行での棄却: {} 件",
            snapshot.owner_override_rejections
        );
        let _ = writeln!(out);
    }

    if snapshot.rounds > 0 {
        let _ = writeln!(
            out,
            "ラウンド: R{}（最新。{} を見た判断）",
            snapshot.rounds,
            short_sha(snapshot.latest_head_sha.as_deref())
        );
        if !snapshot.latest_summary.trim().is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "> {}", snapshot.latest_summary.replace('\n', "\n> "));
        }
        let _ = writeln!(out);
    }

    if let Some(url) = &snapshot.findings_url {
        let _ = writeln!(out, "指摘の一覧と状態は [task]({url}) 側が権威です。");
    } else {
        let _ = writeln!(out, "指摘の一覧と状態は task 側が権威です。");
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "<sub>最終更新: {updated_at}</sub>");

    out
}

/// ホストの PR 取得 API で読んだ題・作者・head を PR 行に書く。
///
/// 書くのは `title`・`author_handle`・`head_sha`・`updated_at` だけ（`state`・`html_url`・
/// `host_updated_at`・リンクは webhook のもの）。作者と head は、取れなかったら今の値を残す。
///
/// `seen_updated_at` はホストから読む前の PR 行の `updated_at`。その後に行が変わっていたら
/// （読んでいる間に webhook が新しい題・head を書いた）何も書かない。
pub async fn record_pull_request_meta<C: ConnectionTrait>(
    db: &C,
    pull_request_id: Uuid,
    seen_updated_at: chrono::DateTime<chrono::FixedOffset>,
    title: &str,
    author: Option<&str>,
    head_sha: Option<&str>,
) -> Result<(), sea_orm::DbErr> {
    db.execute_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        // updated_at は head を確かめた時刻として読まれる（`cached_pr_head`）ので、head が取れたときだけ進める
        "UPDATE forge_pull_requests
            SET title = $2,
                author_handle = COALESCE(NULLIF($3, ''), author_handle),
                head_sha = COALESCE($4, head_sha),
                updated_at = CASE WHEN $4 IS NULL THEN updated_at ELSE now() END
          WHERE id = $1 AND updated_at = $5",
        [
            pull_request_id.into(),
            title.into(),
            author.map(str::to_owned).into(),
            head_sha.map(str::to_owned).into(),
            seen_updated_at.into(),
        ],
    ))
    .await?;
    Ok(())
}

/// 投稿済み要約コメントの控え（最新ラウンドの行に持つ）。
pub async fn summary_comment_id<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
) -> Result<Option<i64>, sea_orm::DbErr> {
    let row: Option<Option<i64>> = scoped_rounds(project_id, repo, pr_number)
        .select_only()
        .column(reviews::Column::SummaryCommentId)
        .order_by_desc(reviews::Column::Round)
        .into_tuple()
        .one(db)
        .await?;
    Ok(row.flatten())
}

/// 投稿できた要約コメントの ID を控える。
///
/// 次回から探索を飛ばして直接更新するため。捨てるのは編集が 404 を返したときだけで、
/// 一時障害では捨てない（捨てるとコメントが増える。仕様 §7）。
pub async fn cache_summary_comment_id<C: ConnectionTrait>(
    db: &C,
    project_id: Uuid,
    repo: &RepoRef,
    pr_number: i32,
    comment_id: i64,
) -> Result<(), sea_orm::DbErr> {
    reviews::Entity::update_many()
        .col_expr(
            reviews::Column::SummaryCommentId,
            Expr::value(Some(comment_id)),
        )
        .filter(repo.condition(project_id, Some(pr_number)))
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use FindingState::*;
    use sea_orm::{DbBackend, QueryTrait};

    /// PR 一覧の集計は、使わない総評（最大 20,000 字）を DB から読まない。
    #[test]
    fn round_rows_do_not_read_summary() {
        let sql = round_rows().build(DbBackend::Postgres).to_string();
        assert!(!sql.contains(r#""summary""#), "{sql}");
        for column in [
            "id",
            "project_id",
            "pull_request_id",
            "round",
            "carried_by",
            "created_at",
            "head_sha",
        ] {
            assert!(
                sql.contains(&format!(r#""{column}""#)),
                "{column} が無い: {sql}"
            );
        }
    }

    /// gate は上から順に最初に当たったもの（仕様 §5）。隣り合う条件が重なる境界を固定する。
    #[test]
    fn review_gate_takes_the_first_matching_condition() {
        let a = Some("a");
        let b = Some("b");
        // 連携なしは何より先（ラウンド 0・未解決ありでも unlinked）
        assert_eq!(review_gate(false, 0, 1, None, None), ReviewGate::Unlinked);
        assert_eq!(review_gate(false, 2, 1, a, b), ReviewGate::Unlinked);
        assert_eq!(review_gate(true, 0, 0, None, None), ReviewGate::Unreviewed);
        // 未解決ありは鮮度より先（blocked かつ outdated は blocked）
        assert_eq!(review_gate(true, 1, 1, a, b), ReviewGate::Blocked);
        assert_eq!(review_gate(true, 1, 1, None, a), ReviewGate::Blocked);
        assert_eq!(review_gate(true, 1, 0, None, a), ReviewGate::StaleUnknown);
        assert_eq!(review_gate(true, 1, 0, b, a), ReviewGate::Outdated);
        assert_eq!(review_gate(true, 1, 0, a, a), ReviewGate::Ready);
    }

    /// 遷移表そのものの固定。仕様 §3 の図と 1:1 で対応させる。
    #[test]
    fn transition_table_matches_the_spec() {
        let allowed = [
            (Open, Fixed),
            (Fixed, Verified),
            (Open, Fixing),
            (Fixing, Open),
            (Fixing, Fixed),
            (Open, HelpWanted),
            (Fixing, HelpWanted),
            (HelpWanted, Open),
            (HelpWanted, Fixing),
            (HelpWanted, Fixed),
            (Fixed, Open),
            (Open, Deferred),
            (Deferred, Open),
            (Open, Rejected),
            (Rejected, Open),
        ];
        for (from, to) in allowed {
            assert!(can_transition(from, to), "{from:?} -> {to:?} は許される");
        }

        // verified は終端。誤りは新しいラウンドで出し直す
        for to in [Open, Fixing, HelpWanted, Fixed, Deferred, Rejected] {
            assert!(
                !can_transition(Verified, to),
                "verified -> {to:?} は許されない"
            );
        }
        // 確認を飛ばして verified にはできない
        assert!(!can_transition(Open, Verified));
        // 繰り延べたものを直接 fixed にはできない（一度 open へ戻す）
        assert!(!can_transition(Deferred, Fixed));
        // 着手中のものは確認・繰り延べ・棄却へ直接進めない（fixed か open を経る）
        for to in [Verified, Deferred, Rejected] {
            assert!(!can_transition(Fixing, to), "fixing -> {to:?} は許されない");
            assert!(
                !can_transition(HelpWanted, to),
                "help_wanted -> {to:?} は許されない"
            );
        }
        // 助けを求められるのは open と fixing からだけ
        for from in [Fixed, Verified, Deferred, Rejected] {
            assert!(
                !can_transition(from, HelpWanted),
                "{from:?} -> help_wanted は許されない"
            );
        }
        // 同じ状態への遷移は不可（履歴だけが増えるのを防ぐ）
        for state in [
            Open, Fixing, HelpWanted, Fixed, Verified, Deferred, Rejected,
        ] {
            assert!(!can_transition(state, state), "{state:?} -> 自分自身");
        }
    }

    /// 409 は理由を本文に入れる（共通の `conflict` だけでは、CLI から使う
    /// レビュワーが「なぜ通らないのか」を判断できない）。
    #[test]
    fn conflicts_carry_the_reason_in_the_body() {
        use common::error::AppError;

        let message = |err: ReviewError| match AppError::from(err) {
            AppError::ConflictDetail(message) => message,
            other => panic!("409 の詳細になっていない: {other:?}"),
        };

        let deferring_high = message(ReviewError::NotDeferrable(FindingSeverity::High));
        assert!(
            deferring_high.contains("high") && deferring_high.contains("繰り延べ"),
            "何が繰り延べられないのか分かる: {deferring_high}"
        );

        let skipping_fixed = message(ReviewError::InvalidTransition {
            from: Open,
            to: Verified,
        });
        assert!(
            skipping_fixed.contains("open") && skipping_fixed.contains("verified"),
            "どの遷移が通らないのか分かる: {skipping_fixed}"
        );

        // 権限の問題は 403 のまま（本文で理由を出し分けない）
        assert!(matches!(
            AppError::from(ReviewError::SelfVerification),
            AppError::Forbidden
        ));

        // 引き継ぎ: 元 PR の番号違いと、引き継ぐ指摘が無いときも理由を返す
        let no_rounds = message(ReviewError::CarryOverSourceHasNoRounds(790));
        assert!(
            no_rounds.contains("#790") && no_rounds.contains("レビューラウンドがありません"),
            "どの PR に無いのか分かる: {no_rounds}"
        );
        let nothing = message(ReviewError::NothingToCarryOver {
            from_pr: 790,
            to_pr: 1119,
        });
        assert!(
            nothing.contains("#790")
                && nothing.contains("#1119")
                && nothing.contains("引き継げる指摘がありません"),
            "元と先が分かる: {nothing}"
        );
        // 同じ PR は入力の誤りなので 400
        assert!(matches!(
            AppError::from(ReviewError::CarryOverSamePullRequest),
            AppError::BadRequestDetail(_)
        ));
    }

    #[test]
    fn carry_origin_names_the_repository_only_when_it_differs() {
        let repo = |owner: &str, name: &str| RepoRef {
            host: "github".into(),
            host_url: "https://github.com".into(),
            owner: owner.into(),
            name: name.into(),
        };
        let current = repo("acme", "app");
        assert_eq!(carry_origin_label(&current, &current, 790, 3), "PR #790 R3");
        assert_eq!(
            carry_origin_label(&repo("acme", "old"), &current, 790, 3),
            "acme/old の PR #790 R3"
        );
        assert_eq!(
            carry_origin_label(&RepoRef::unlinked(), &current, 790, 3),
            "連携前の PR #790 R3"
        );
    }

    /// 繰り延べはマージ可否の集計から外れるため、マージ前必須の重大度には許さない。
    #[test]
    fn only_low_and_nit_can_be_deferred() {
        for severity in [FindingSeverity::High, FindingSeverity::Medium] {
            assert!(
                !severity.can_defer(),
                "{severity:?} は繰り延べられない（マージ基準を迂回できてしまう）"
            );
        }
        for severity in [FindingSeverity::Low, FindingSeverity::Nit] {
            assert!(severity.can_defer(), "{severity:?} は繰り延べられる");
        }
        // 繰り延べを許す重大度は、マージを塞がない重大度と一致する
        for severity in [
            FindingSeverity::High,
            FindingSeverity::Medium,
            FindingSeverity::Low,
            FindingSeverity::Nit,
        ] {
            assert_eq!(severity.can_defer(), !severity.blocks_merge());
        }
    }

    #[test]
    fn reviewer_only_transitions_are_the_verification_side() {
        assert!(requires_reviewer_side(Fixed, Verified));
        assert!(requires_reviewer_side(Fixed, Open));
        // 修正の宣言と繰り延べの出入りは修正側も行える
        assert!(!requires_reviewer_side(Open, Fixed));
        assert!(!requires_reviewer_side(Open, Deferred));
        assert!(!requires_reviewer_side(Deferred, Open));
    }

    /// 取り下げだけは「レビュー側」より狭く、指摘を出した本人に限る。
    ///
    /// ラウンドは指摘ゼロでも作れるので、より新しいラウンドの作成者まで認めると、
    /// 空のラウンドを 1 本作るだけで他人の High を棄却でき、マージ基準を
    /// 1 人で迂回できてしまう。
    #[test]
    fn rejecting_is_limited_to_the_author_of_the_finding() {
        assert!(requires_finding_author(Open, Rejected));
        assert!(requires_finding_author(Rejected, Open));
        // 取り下げは「レビュー側」の緩い方には載せない（二重判定にしない）
        assert!(!requires_reviewer_side(Open, Rejected));
        assert!(!requires_reviewer_side(Rejected, Open));
        // 確認と差し戻しは後続ラウンドの作成者にも許す（再レビューの判定そのもの）
        assert!(!requires_finding_author(Fixed, Verified));
        assert!(!requires_finding_author(Fixed, Open));
        // 修正側が行える遷移は、どちらの制約にも載らない
        for (from, to) in [
            (Open, Fixed),
            (Open, Fixing),
            (Fixing, Open),
            (Fixing, Fixed),
            (Open, HelpWanted),
            (Fixing, HelpWanted),
            (HelpWanted, Open),
            (HelpWanted, Fixing),
            (HelpWanted, Fixed),
            (Open, Deferred),
            (Deferred, Open),
        ] {
            assert!(!requires_finding_author(from, to));
            assert!(!requires_reviewer_side(from, to));
        }
    }

    const MARKER: &str = "<!-- koyori-review-summary:test -->";
    const REVIEWED: &str = "60cdd7795f94fa4e4148ce996c2efb4c363e3f5e";

    fn snapshot(counts: Vec<(FindingSeverity, FindingState, u64)>) -> SummarySnapshot {
        let blocking = blocking_count(&counts);
        SummarySnapshot {
            pr_number: 618,
            rounds: 2,
            has_rounds: true,
            counts,
            blocking,
            // 既定は「レビューした commit = 現在の head」（鮮度は満たしている）
            latest_head_sha: Some(REVIEWED.into()),
            latest_reviewer_id: Some(Uuid::nil()),
            current_head_sha: Some(REVIEWED.into()),
            owner_override_rejections: 0,
            latest_summary: "総評".into(),
            findings_url: Some("https://task.example/findings".into()),
            awaiting_rereview: Vec::new(),
        }
    }

    /// 要約コメントは「マーカーが行頭にある」「マージ可否が読める」
    /// 「同じ状態なら同じ本文になる」の 3 つを満たす必要がある。
    /// マーカーが欠けると更新先を見失い、PR にコメントが積み上がる。
    #[test]
    fn summary_comment_starts_with_the_marker_and_states_the_verdict() {
        let blocked = render_summary_comment(
            &snapshot(vec![
                (FindingSeverity::High, Open, 1),
                (FindingSeverity::Low, Deferred, 2),
            ]),
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(
            blocked.starts_with(MARKER),
            "マーカーは行頭に置く: {blocked}"
        );
        assert!(blocked.contains("マージ不可"));
        assert!(blocked.contains("| High | Open | 1 |"));
        // 件数 0 の組み合わせは出さない
        assert!(!blocked.contains("| Medium |"));

        let clean = render_summary_comment(
            &snapshot(vec![(FindingSeverity::High, Verified, 1)]),
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(clean.contains("マージ可"));
        assert!(!clean.contains("マージ不可"));

        // レビューが 1 件も無ければ「可」と書かない（集計 API と同じ規則）
        let unreviewed = render_summary_comment(
            &SummarySnapshot {
                rounds: 0,
                latest_head_sha: None,
                ..snapshot(vec![])
            },
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(
            !unreviewed.contains("マージ可"),
            "未レビューを可と書かない: {unreviewed}"
        );

        // 同じ入力なら同じ本文（毎回の更新で差分が出ると通知が無駄に飛ぶ）
        let again = render_summary_comment(
            &snapshot(vec![(FindingSeverity::High, Verified, 1)]),
            MARKER,
            "2026-08-26 10:00",
        );
        assert_eq!(clean, again);
    }

    /// レビュー後にコミットが積まれていたら「マージ可」と書かない。
    /// 現在の head を確かめられなかったときも書かない（仕様 §7）。
    #[test]
    fn summary_comment_does_not_say_mergeable_when_the_review_is_stale() {
        let stale = render_summary_comment(
            &SummarySnapshot {
                current_head_sha: Some("0000000000000000000000000000000000000000".into()),
                ..snapshot(vec![(FindingSeverity::High, Verified, 1)])
            },
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(
            !stale.contains("マージ可"),
            "古い判定を可と書かない: {stale}"
        );
        assert!(stale.contains("レビュー後に更新あり"));

        let unknown = render_summary_comment(
            &SummarySnapshot {
                current_head_sha: None,
                ..snapshot(vec![(FindingSeverity::High, Verified, 1)])
            },
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(
            !unknown.contains("マージ可"),
            "確かめられないときも可と書かない: {unknown}"
        );
        assert!(unknown.contains("鮮度不明"));
    }

    /// task が変更を求めた人の再レビュー待ちが残っていれば「マージ可」と書かない。
    #[test]
    fn summary_comment_waits_for_the_revoked_reviewer() {
        let waiting = SummarySnapshot {
            awaiting_rereview: vec!["alice".into()],
            ..snapshot(vec![(FindingSeverity::High, Verified, 1)])
        };
        assert!(!waiting.merge_ready());
        let body = render_summary_comment(&waiting, MARKER, "2026-08-26 10:00");
        assert!(!body.contains("マージ可"), "{body}");
        assert!(body.contains("再レビュー待ち"), "{body}");
        assert!(body.contains("変更を求めた"), "{body}");
        assert!(body.contains("`alice`"), "{body}");

        // 指摘が残っていれば、再レビュー待ちより先にマージ不可を出す
        let blocked = render_summary_comment(
            &SummarySnapshot {
                awaiting_rereview: vec!["alice".into()],
                ..snapshot(vec![(FindingSeverity::High, Open, 1)])
            },
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(blocked.contains("マージ不可"), "{blocked}");
    }

    /// 代行での棄却は件数を出す（0 なら出さない）。
    #[test]
    fn summary_comment_shows_owner_override_rejections() {
        let plain = render_summary_comment(&snapshot(vec![]), MARKER, "2026-08-26 10:00");
        assert!(!plain.contains("代行"));

        let overridden = render_summary_comment(
            &SummarySnapshot {
                owner_override_rejections: 2,
                ..snapshot(vec![])
            },
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(overridden.contains("代行での棄却: 2 件"));
    }

    /// 引き継いだ指摘だけがある PR は「未レビュー」と書く（「マージ可」でも「マージ不可」でもない）。
    /// 塞ぐ指摘があるときは、既存の「マージ不可」のまま。
    #[test]
    fn summary_comment_says_unreviewed_for_carried_findings_only() {
        let carried_only = |counts| SummarySnapshot {
            rounds: 0,
            latest_head_sha: None,
            latest_reviewer_id: None,
            ..snapshot(counts)
        };
        let low = render_summary_comment(
            &carried_only(vec![(FindingSeverity::Low, Open, 1)]),
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(low.contains("**未レビュー**"), "{low}");
        assert!(
            !low.contains("マージ可") && !low.contains("マージ不可"),
            "{low}"
        );

        let high = render_summary_comment(
            &carried_only(vec![(FindingSeverity::High, Open, 1)]),
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(high.contains("マージ不可"), "{high}");
        assert!(!high.contains("未レビュー"), "{high}");

        // 対照: レビューのラウンドがあれば未レビューとは書かない
        let reviewed = render_summary_comment(
            &snapshot(vec![(FindingSeverity::Low, Open, 1)]),
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(!reviewed.contains("未レビュー"), "{reviewed}");
    }

    /// 助けを求めている指摘も表に出し、未解決としてマージを塞ぐ。
    #[test]
    fn summary_comment_lists_help_wanted_as_blocking() {
        let body = render_summary_comment(
            &snapshot(vec![(FindingSeverity::High, HelpWanted, 1)]),
            MARKER,
            "2026-08-26 10:00",
        );
        assert!(body.contains("| High | HelpWanted | 1 |"), "{body}");
        assert!(body.contains("マージ不可"), "{body}");
    }

    #[test]
    fn summary_comment_without_findings_says_so() {
        let body = render_summary_comment(&snapshot(vec![]), MARKER, "2026-08-26 10:00");
        assert!(body.contains("指摘はありません。"));
        assert!(body.contains("マージ可"));
    }

    #[test]
    fn blocking_counts_only_unresolved_high_and_medium() {
        let counts = vec![
            (FindingSeverity::High, Open, 1),
            (FindingSeverity::Medium, Fixed, 2),
            // 着手しただけでは解消していない
            (FindingSeverity::High, Fixing, 17),
            // 助けを求めているだけでも解消していない
            (FindingSeverity::High, HelpWanted, 1),
            // 確認済み・繰り延べ・棄却はマージを塞がない
            (FindingSeverity::High, Verified, 5),
            (FindingSeverity::Medium, Rejected, 7),
            // Low / Nit は状態にかかわらず塞がない
            (FindingSeverity::Low, Open, 11),
            (FindingSeverity::Nit, Fixed, 13),
        ];
        assert_eq!(blocking_count(&counts), 21);
    }
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    fn review(reviewer_id: Uuid) -> reviews::Model {
        reviews::Model {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            round: 1,
            head_sha: "a".repeat(40),
            reviewer_id,
            summary: String::new(),
            summary_comment_id: None,
            carried_from_review_id: None,
            carried_by: None,
            created_at: chrono::Utc::now().into(),
            pull_request_id: Uuid::new_v4(),
            author_notified_at: None,
        }
    }

    fn finding(state: FindingState) -> review_findings::Model {
        review_findings::Model {
            id: Uuid::new_v4(),
            review_id: Uuid::new_v4(),
            severity: FindingSeverity::Medium,
            title: "題".into(),
            body: "本文".into(),
            file: Some("src/App.vue".into()),
            line: Some(42),
            state,
            deferred_task_id: None,
            fixed_by: None,
            carried_from_finding_id: None,
            carried_root_finding_id: None,
            created_at: chrono::Utc::now().into(),
            updated_at: chrono::Utc::now().into(),
            edited_at: None,
        }
    }

    /// 直せるのはラウンドの作成者だけで、open の間だけ（TASK-577）。
    #[test]
    fn only_the_round_author_can_edit_and_only_while_open() {
        let author = Uuid::new_v4();
        let other = Uuid::new_v4();
        let round = review(author);

        assert!(check_edit(&finding(FindingState::Open), &round, author).is_ok());
        assert!(matches!(
            check_edit(&finding(FindingState::Open), &round, other),
            Err(ReviewError::EditorOnly)
        ));
        for state in [
            FindingState::Fixing,
            FindingState::HelpWanted,
            FindingState::Fixed,
            FindingState::Verified,
            FindingState::Deferred,
            FindingState::Rejected,
        ] {
            assert!(
                matches!(
                    check_edit(&finding(state), &round, author),
                    Err(ReviewError::NotEditable(s)) if s == state
                ),
                "{state:?} は直せない"
            );
            // 作成者でなければ、状態にかかわらず 403 の側で断る
            assert!(matches!(
                check_edit(&finding(state), &round, other),
                Err(ReviewError::EditorOnly)
            ));
        }
    }

    /// 409 は理由を本文に入れ、作成者でないことは 403 にする。
    #[test]
    fn edit_errors_map_to_forbidden_and_a_conflict_with_the_reason() {
        use common::error::AppError;

        assert!(matches!(
            AppError::from(ReviewError::EditorOnly),
            AppError::Forbidden
        ));
        match AppError::from(ReviewError::NotEditable(FindingState::Fixed)) {
            AppError::ConflictDetail(message) => assert!(
                message.contains("fixed") && message.contains("open の間だけ"),
                "{message}"
            ),
            other => panic!("409 の詳細になっていない: {other:?}"),
        }
    }

    /// 変わる欄だけを前後の値つきで並べ、今と同じ値は数えない。
    #[test]
    fn edit_changes_list_only_the_fields_that_change() {
        let current = finding(FindingState::Open);
        let same = FindingEdit {
            title: Some("題".into()),
            body: Some("本文".into()),
            file: Some(Some("src/App.vue".into())),
            line: Some(Some(42)),
        };
        assert!(edit_changes(&current, &same).is_empty());
        assert!(edit_changes(&current, &FindingEdit::default()).is_empty());

        let changed = FindingEdit {
            title: None,
            body: Some("直した本文".into()),
            file: Some(None),
            line: Some(Some(7)),
        };
        assert_eq!(
            edit_changes(&current, &changed),
            vec![
                ("body", Some("本文".into()), Some("直した本文".into())),
                ("file", Some("src/App.vue".into()), None),
                ("line", Some("42".into()), Some("7".into())),
            ]
        );
    }
}
