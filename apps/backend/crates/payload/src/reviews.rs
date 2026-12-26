use chrono::{DateTime, Utc};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use validator::Validate;

use crate::or_unknown::OrUnknown;
use crate::users::UserSummary;
use entity::review_findings::{FindingSeverity, FindingState};
use entity::{review_finding_transitions, review_findings, reviews};

/// 1 ラウンドで作れる指摘の上限。1 リクエストの一括作成で無制限に積ませない。
pub const MAX_FINDINGS_PER_ROUND: u64 = 200;

// ── リクエスト ──────────────────────────────────────────────────────────

/// ラウンド 1 回ぶんの一括起票。ラウンドと指摘は同じトランザクションで作る。
#[derive(Validate, Debug, Deserialize, ToSchema, serde::Serialize)]
pub struct CreateReviewRequest {
    /// 対象 PR 番号
    #[validate(range(min = 1))]
    pub pr_number: i32,
    /// レビューした commit。裏取りした head の記録として必須
    ///
    /// 40 桁（SHA-1）か 64 桁（SHA-256）の小文字 16 進のみ。
    /// ゲートは `latest_head_sha` を厳密一致で比べるので、短縮 SHA を受け取るとそのラウンドは永久に通らなくなる（仕様 §5）
    #[validate(regex(path = "common::validation::COMMIT_SHA_REGEX"))]
    // `common::validation::COMMIT_SHA_PATTERN` と同じ字（`schema_pattern_tests` で縛る）
    #[schema(pattern = "^([0-9a-f]{40}|[0-9a-f]{64})$")]
    pub head_sha: String,
    /// 総評（markdown）
    #[serde(default)]
    #[validate(length(max = 20000))]
    pub summary: String,
    /// 指摘。空配列も正当（「指摘なし」の記録）
    #[serde(default)]
    #[validate(length(max = "MAX_FINDINGS_PER_ROUND"), nested)]
    pub findings: Vec<CreateFindingInput>,
}

#[derive(Validate, Debug, Serialize, Deserialize, ToSchema)]
pub struct CreateFindingInput {
    pub severity: FindingSeverity,
    #[validate(length(min = 1, max = 200))]
    pub title: String,
    #[validate(length(min = 1, max = 20000))]
    pub body: String,
    #[schema(nullable)]
    #[validate(length(max = 1000))]
    pub file: Option<String>,
    #[schema(nullable)]
    #[validate(range(min = 1))]
    pub line: Option<i32>,
}

/// 指摘の状態遷移。
#[derive(Validate, Debug, Deserialize, ToSchema, serde::Serialize)]
pub struct UpdateFindingStateRequest {
    pub state: FindingState,
    /// 遷移の理由（履歴に残す）
    #[schema(nullable)]
    #[validate(length(max = 2000))]
    pub note: Option<String>,
}

/// 指摘の内容の直し（TASK-577）。省略した欄は変えない。`file` / `line` は `null` で消す。
///
/// 直せるのは、その指摘を含むラウンドの作成者だけで、状態が `open` の間だけ（仕様 §3）。
/// 欄の上限は起票（[`CreateFindingInput`]）と同じ。重大度は直せない（マージ可否を決める
/// 重さを後から動かせると、出し直しの記録を経ずに基準が変わる）。重さを変えたいときは、
/// 指摘を取り下げて出し直す。
#[derive(Validate, Debug, Default, Deserialize, ToSchema, serde::Serialize)]
#[validate(schema(function = "validate_content_update"))]
pub struct UpdateFindingContentRequest {
    /// 送られたら断るためだけに受ける。黙って捨てると、直したつもりで直っていないことに
    /// 気づけない。仕様には載せない
    #[serde(
        default,
        deserialize_with = "crate::nullable::deserialize_some",
        skip_serializing
    )]
    #[schema(ignore)]
    pub severity: Option<Option<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[validate(length(min = 1, max = 200))]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[validate(length(min = 1, max = 20000))]
    pub body: Option<String>,
    /// 位置のファイル。`null` で消す
    #[serde(
        default,
        deserialize_with = "crate::nullable::deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, nullable)]
    pub file: Option<Option<String>>,
    /// 位置の行（1 以上）。`null` で消す
    #[serde(
        default,
        deserialize_with = "crate::nullable::deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<i32>, nullable)]
    pub line: Option<Option<i32>>,
}

impl UpdateFindingContentRequest {
    /// 直す欄が一つも無いか。
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.body.is_none() && self.file.is_none() && self.line.is_none()
    }
}

/// `file` / `line` は `Option<Option<_>>` なので、欄の属性ではなくここで上限を見る。
fn validate_content_update(
    request: &UpdateFindingContentRequest,
) -> Result<(), validator::ValidationError> {
    if request.severity.is_some() {
        return Err(
            validator::ValidationError::new("severity_not_editable").with_message(
                "severity は直せません（重さを変えたいときは、指摘を取り下げて出し直してください）"
                    .into(),
            ),
        );
    }
    if request.is_empty() {
        return Err(
            validator::ValidationError::new("nothing_to_edit").with_message(
                "直す欄がありません（title / body / file / line のどれかを渡してください）".into(),
            ),
        );
    }
    if let Some(Some(file)) = &request.file
        && file.chars().count() > 1000
    {
        return Err(validator::ValidationError::new("file_too_long")
            .with_message("file は 1000 文字までです".into()));
    }
    if let Some(Some(line)) = request.line
        && line < 1
    {
        return Err(validator::ValidationError::new("line_out_of_range")
            .with_message("line は 1 以上の整数です".into()));
    }
    Ok(())
}

/// 別の PR の未解決の指摘を、この PR の新しいラウンドへ引き継ぐ（TASK-495）。
///
/// 元 PR の記録は変えない。引き継ぎ先は現在の連携先に限る。
#[derive(Validate, Debug, Serialize, Deserialize, ToSchema)]
pub struct CarryOverReviewRequest {
    /// 引き継ぎ元の PR 番号
    #[validate(range(min = 1))]
    pub from_pr_number: i32,
    /// 引き継ぎ元のリポジトリ（`owner/name`。空文字は連携前のラウンド）。既定は現在の連携先
    #[serde(default)]
    #[schema(nullable)]
    pub from_repo: Option<String>,
    /// 引き継ぎ元のホスト（`github` / `forgejo` / `gitlab`）。`from_repo` と一緒に使う。
    /// 省略すると現在の連携先、無ければ過去のラウンドから 1 つに決まるホスト
    // 送らないときは本文に載せない（ホストを知らない旧い API にも同じ本文を送る）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable)]
    pub from_host: Option<String>,
    /// 引き継ぎ元のホストの URL（`https://github.com` など）。`from_repo` と一緒に使う
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable)]
    pub from_host_url: Option<String>,
    /// 引き継ぎ先の PR 番号（現在の連携先の PR）
    #[validate(range(min = 1))]
    pub to_pr_number: i32,
}

// ── レスポンス ──────────────────────────────────────────────────────────

/// 引き継ぎで作ったラウンドと、その指摘。
#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct CarryOverReviewResponse {
    /// 作った写しのラウンド（元のラウンド番号の昇順）
    pub rounds: Vec<ReviewDetailResponse>,
}

/// 引き継ぎの写しが指す、元のラウンド。
#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct CarriedFromRound {
    #[schema(value_type = String, format = "uuid")]
    pub review_id: Uuid,
    pub pr_number: i32,
    pub round: i32,
    /// 元のリポジトリ（`owner/name`）。連携前のラウンドなら `null`
    #[schema(nullable)]
    pub repository: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct ReviewResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub project_id: Uuid,
    pub pr_number: i32,
    /// PR 内の連番（1 始まり）。表示は R1, R2, …
    pub round: i32,
    pub head_sha: String,
    pub reviewer: UserSummary,
    /// このラウンドの作成者がテナントの利用者でなくなったか（除名・退会）。
    ///
    /// 真のときだけ、テナントのオーナーと `Admin` がこのラウンドの指摘の取り下げを代行できる
    /// （仕様 §3）。画面が代行ボタンの表示判定に使う。在籍中の人のラウンドは
    /// 常に偽（本人として取り下げられるので、代行の出番がない）
    pub reviewer_left_tenant: bool,
    pub summary: String,
    /// PR 行の題。webhook か要約ジョブが入れる
    #[schema(nullable)]
    pub pr_title: Option<String>,
    #[schema(nullable)]
    pub pr_author: Option<String>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    /// このラウンドで出した指摘の件数
    pub finding_count: u64,
    /// 引き継ぎの写しのとき、元のラウンド。元のラウンドが無くなっていれば `null`
    #[serde(default)]
    #[schema(nullable)]
    pub carried_from: Option<CarriedFromRound>,
    /// 引き継ぎの写しのとき、引き継いだ利用者（`reviewer` は元のラウンドの作成者のまま）。
    /// 写しのラウンドはレビューに数えない
    #[serde(default)]
    #[schema(nullable)]
    pub carried_by: Option<UserSummary>,
}

impl ReviewResponse {
    pub fn from_parts(
        model: reviews::Model,
        pull_request: &entity::forge_pull_requests::Model,
        reviewer: entity::users::Model,
        reviewer_left_tenant: bool,
        count: u64,
    ) -> Self {
        Self {
            id: model.id,
            project_id: model.project_id,
            pr_number: pull_request.number,
            round: model.round,
            head_sha: model.head_sha,
            reviewer: reviewer.into(),
            reviewer_left_tenant,
            summary: model.summary,
            pr_title: Some(pull_request.title.clone()).filter(|title| !title.is_empty()),
            pr_author: Some(pull_request.author_handle.clone()).filter(|author| !author.is_empty()),
            created_at: model.created_at.with_timezone(&Utc),
            finding_count: count,
            carried_from: None,
            carried_by: None,
        }
    }

    /// 引き継ぎの写しの出どころを足す。
    #[must_use]
    pub fn with_carry(
        mut self,
        carried_from: Option<CarriedFromRound>,
        carried_by: Option<UserSummary>,
    ) -> Self {
        self.carried_from = carried_from;
        self.carried_by = carried_by;
        self
    }
}

/// ラウンドと、そのラウンドで出した指摘。
#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct ReviewDetailResponse {
    #[serde(flatten)]
    pub review: ReviewResponse,
    pub findings: Vec<FindingResponse>,
}

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct FindingResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub review_id: Uuid,
    pub pr_number: i32,
    pub round: i32,
    #[schema(inline)]
    pub severity: OrUnknown<FindingSeverity>,
    pub title: String,
    pub body: String,
    #[schema(nullable)]
    pub file: Option<String>,
    #[schema(nullable)]
    pub line: Option<i32>,
    #[schema(inline)]
    pub state: OrUnknown<FindingState>,
    /// 繰り延べ時に自動起票した通常タスク
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub deferred_task_id: Option<Uuid>,
    /// `fixed` を宣言した利用者。`verified` に進めてよいかの判定に使う
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub fixed_by: Option<Uuid>,
    /// 引き継ぎの写しのとき、元の指摘
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid", nullable)]
    pub carried_from_finding_id: Option<Uuid>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: DateTime<Utc>,
    /// 内容（題・本文・位置）を最後に直した時刻。直していなければ `null`
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub edited_at: Option<DateTime<Utc>>,
    pub transitions: Vec<FindingTransitionResponse>,
    /// 要求者がいま遷移できる先の状態（`PATCH … {state}` にそのまま渡せる値）。
    /// `write:review` が無い場合は空。
    ///
    /// 遷移規則・役割規則（仕様 §3）は backend だけが持つ。クライアントはこれを見て
    /// 操作を出し、規則を写さない。
    #[schema(inline)]
    pub available_actions: Vec<OrUnknown<FindingState>>,
}

impl FindingResponse {
    pub fn from_parts(
        model: review_findings::Model,
        pr_number: i32,
        round: i32,
        transitions: Vec<FindingTransitionResponse>,
        available_actions: Vec<FindingState>,
    ) -> Self {
        Self {
            id: model.id,
            review_id: model.review_id,
            pr_number,
            round,
            severity: model.severity.into(),
            title: model.title,
            body: model.body,
            file: model.file,
            line: model.line,
            state: model.state.into(),
            deferred_task_id: model.deferred_task_id,
            fixed_by: model.fixed_by,
            carried_from_finding_id: model.carried_from_finding_id,
            created_at: model.created_at.with_timezone(&Utc),
            updated_at: model.updated_at.with_timezone(&Utc),
            edited_at: model.edited_at.map(|at| at.with_timezone(&Utc)),
            transitions,
            available_actions: available_actions.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct FindingTransitionResponse {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub actor: UserSummary,
    /// 起票（登録）は `null`
    #[schema(inline)]
    pub from_state: Option<OrUnknown<FindingState>>,
    #[schema(inline)]
    pub to_state: OrUnknown<FindingState>,
    #[schema(nullable)]
    pub note: Option<String>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
}

impl FindingTransitionResponse {
    pub fn from_parts(
        model: review_finding_transitions::Model,
        actor: entity::users::Model,
    ) -> Self {
        Self {
            id: model.id,
            actor: actor.into(),
            from_state: model.from_state.map(Into::into),
            to_state: model.to_state.into(),
            note: model.note,
            created_at: model.created_at.with_timezone(&Utc),
        }
    }
}

/// PR 単位の集計。マージ可否をこの 1 レスポンスで判断できる。
#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct ReviewSummaryResponse {
    pub pr_number: i32,
    /// これまでに走ったラウンド数（R1, R2, … の最大値）
    pub rounds: i32,
    /// 重大度 × 状態の件数
    pub counts: Vec<SeverityStateCount>,
    /// マージ判定を塞いでいる指摘の件数（High / Medium かつ open / fixing / help_wanted / fixed）
    pub blocking: u64,
    /// 最新ラウンドがレビューした commit。呼び出し側が現在の HEAD と突き合わせる
    #[schema(nullable)]
    pub latest_head_sha: Option<String>,
    /// PR 行の head。webhook（push）と要約ジョブが更新する（まだ届いていなければ `null`）
    ///
    /// 画面はこれと `latest_head_sha` を比べて「レビューが古い」を出す。
    /// `pr_head_checked_at` と併せて読む（仕様 §5 / §8）。
    #[schema(nullable)]
    pub cached_pr_head_sha: Option<String>,
    /// PR 行を最後に更新した時刻（head が無ければ `null`）
    #[schema(value_type = Option<String>, format = "date-time", nullable)]
    pub pr_head_checked_at: Option<DateTime<Utc>>,
    /// 代行で棄却された指摘の件数
    ///
    /// 代行の条件（作成者の不在）はオーナーと `Admin` が作れるので、マージ可否を読む
    /// その場所に痕跡を出す（仕様 §2 / §5）。
    pub owner_override_rejections: u64,
    /// 集計対象のリポジトリ（`owner/name`）。GitHub 連携が無ければ `null`
    ///
    /// 連携を外すと集計の視界が空になるので、ゲートとして使う側は
    /// これが `null` の集計を通してはいけない（仕様 §5 / §6）。
    #[schema(nullable)]
    pub repository: Option<String>,
    /// ラウンドが 1 件以上あり、かつ `blocking == 0` か
    ///
    /// レビューが 1 件も無い PR を「可」にしない（未レビューと「指摘なし」は違う）。
    pub mergeable: bool,
    /// 表示用の判定（上から順に最初に当たったもの）。クライアントは再計算しない
    ///
    /// 権威のゲートは引き続き CLI の `--head` 照合と branch protection。
    #[schema(schema_with = gate_schema)]
    pub gate: OrUnknown<ReviewGate>,
}

/// PR のマージ判定の表示区分（仕様 §5）。
///
/// 判定は `service::reviews::review_gate`。`mergeable` と違い、鮮度（レビュー後に
/// コミットが積まれたか）まで見る片道降格の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewGate {
    /// 集計対象のリポジトリが確定しない（GitHub 連携なし）
    Unlinked,
    /// ラウンドが 0 件
    Unreviewed,
    /// open / fixing / help_wanted / fixed の High・Medium がある
    Blocked,
    /// 現在の HEAD を確認できていない（`cached_pr_head_sha` が無い）
    StaleUnknown,
    /// レビュー後にコミットが積まれている（`cached_pr_head_sha` ≠ `latest_head_sha`）
    Outdated,
    /// 上のいずれでもない。`pr_head_checked_at` 時点の判定
    Ready,
}

/// レビューのある PR の一覧行。画面の PR 一覧が使う。
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReviewedPullRequest {
    pub pr_number: i32,
    /// これまでのラウンド数
    pub rounds: i32,
    #[schema(nullable)]
    pub pr_title: Option<String>,
    #[schema(nullable)]
    pub pr_author: Option<String>,
    /// 未解決（open / fixing / help_wanted / fixed）の指摘数。重大度は問わない
    pub unresolved: u64,
    /// マージを塞いでいる件数（High / Medium かつ open / fixing / help_wanted / fixed）
    ///
    /// **可否の断定はここからは出せない。** 可否には鮮度と連携の有無も要り
    /// （`ReviewSummary` + `mergeGateView` の片道降格）、この一覧はその材料を
    /// 持たない。一覧に `mergeable` を置いていた頃、詳細パネルが「リポジトリ
    /// 未確定」と言う横で一覧だけ「マージ可」と出る矛盾が実際に起きた
    pub blocking: u64,
    /// `blocking` のうち fixed の件数（`blocking` の内数）。修正済みでレビュー側の
    /// 確認（verified）を待っている分で、`blocking - blocking_fixed` が open / fixing / help_wanted の残り
    pub blocking_fixed: u64,
    /// 未解決のうち fixed の件数（`unresolved` の内数。重大度は問わない）
    pub unresolved_fixed: u64,
    /// 集計対象のリポジトリ（`owner/name`）。GitHub 連携が無ければ `null`
    #[schema(nullable)]
    pub repository: Option<String>,
    /// PR 行のホスト（`github` など）。PR 行が無ければ `null`
    #[schema(nullable)]
    pub host: Option<String>,
    /// 連携先のホストの URL（`https://github.com` など）。連携が無ければ `null`。
    /// webhook がまだ届かず `html_url` が無くても、PR へのリンクを組むのに使う
    #[schema(nullable)]
    pub host_url: Option<String>,
    /// ホスト上の PR の URL。PR 行が無い、または webhook をまだ受けていなければ `null`
    #[schema(nullable)]
    pub html_url: Option<String>,
    /// 最新のレビューの作成時刻。写しだけの PR は null
    #[schema(value_type = Option<String>, format = "date-time")]
    pub last_reviewed_at: Option<DateTime<Utc>>,
    /// ホスト上の PR の状態（`open` / `closed` / `merged` / `unknown`）。
    /// PR 行（`forge_pull_requests`）が無い、または webhook をまだ受けていなければ `unknown`
    #[schema(schema_with = reviewed_pr_state_schema)]
    pub state: OrUnknown<entity::forge_pull_requests::PullRequestState>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub merged_at: Option<DateTime<Utc>>,
    /// マージ時の副作用を処理した時刻。`state = merged` で null なら未適用
    #[schema(value_type = Option<String>, format = "date-time")]
    pub merge_effects_processed_at: Option<DateTime<Utc>>,
    /// 自然キー（プロジェクト・リポジトリ・番号）で結んだ PR 行。無ければ null
    #[schema(value_type = Option<String>, format = "uuid")]
    pub pull_request_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewedPrState {
    Open,
    Closed,
    Merged,
    Unknown,
}

impl ReviewedPrState {
    pub const ALL: [Self; 4] = [Self::Open, Self::Closed, Self::Merged, Self::Unknown];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
            Self::Unknown => "unknown",
        }
    }
}

impl std::str::FromStr for ReviewedPrState {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|state| state.as_str() == value)
            .ok_or(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReviewTenantSummary {
    pub id: Uuid,
    pub display_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReviewProjectSummary {
    pub id: Uuid,
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CrossTenantReviewedPullRequest {
    pub tenant: ReviewTenantSummary,
    pub project: ReviewProjectSummary,
    pub latest_head_sha: Option<String>,
    #[serde(flatten)]
    pub pull_request: ReviewedPullRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CrossTenantReviewedPullRequestsResponse {
    pub pull_requests: Vec<CrossTenantReviewedPullRequest>,
    pub total: u64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListCrossTenantReviewedPullRequestsQuery {
    pub tenant_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    /// PR の状態（カンマ区切り。open、closed、merged、unknown）
    pub state: Option<String>,
    /// 未解決の指摘の有無
    pub unresolved: Option<bool>,
    /// PR の作成者（大文字小文字を区別しない）
    pub author: Option<String>,
    /// 取得件数（既定 50、1〜200 に丸める）
    #[serde(default = "default_cross_tenant_pr_limit")]
    pub limit: u64,
    /// 読み飛ばす件数（既定 0）
    #[serde(default)]
    pub offset: u64,
}

fn default_cross_tenant_pr_limit() -> u64 {
    50
}

#[derive(Debug, Clone, Serialize, ToSchema, serde::Deserialize)]
pub struct SeverityStateCount {
    #[schema(inline)]
    pub severity: OrUnknown<FindingSeverity>,
    #[schema(inline)]
    pub state: OrUnknown<FindingState>,
    pub count: u64,
}

impl OrUnknown<FindingState> {
    /// 表示用の綴り。知らない値はサーバーが返したままの文字列。
    pub fn as_str(&self) -> &str {
        match self {
            Self::Known(state) => state.as_str(),
            Self::Unknown(raw) => raw,
        }
    }
}

impl OrUnknown<FindingSeverity> {
    /// 表示用の綴り。知らない値はサーバーが返したままの文字列。
    pub fn as_str(&self) -> &str {
        match self {
            Self::Known(severity) => severity.as_str(),
            Self::Unknown(raw) => raw,
        }
    }
}

/// `ReviewedPullRequest.state` の欄のスキーマ（説明は欄の doc と同じ文）。[`crate::or_unknown::described_schema`] を見よ。
fn reviewed_pr_state_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    crate::or_unknown::described_schema::<entity::forge_pull_requests::PullRequestState>(
        "ホスト上の PR の状態（`open` / `closed` / `merged` / `unknown`）。\nPR 行（`forge_pull_requests`）が無い、または webhook をまだ受けていなければ `unknown`",
    )
}

/// `gate` の欄のスキーマ（説明は欄の doc と同じ文）。[`crate::or_unknown::described_schema`] を見よ。
fn gate_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    crate::or_unknown::described_schema::<ReviewGate>(
        "表示用の判定（上から順に最初に当たったもの）。クライアントは再計算しない\n\n権威のゲートは引き続き CLI の `--head` 照合と branch protection。",
    )
}

#[cfg(test)]
mod schema_pattern_tests {
    use super::*;
    use utoipa::PartialSchema;

    /// schema の `pattern` は literal でしか書けないので、検めの規則と同じ字であることを縛る
    #[test]
    fn the_head_sha_pattern_is_the_commit_sha_rule() {
        let schema = serde_json::to_value(CreateReviewRequest::schema()).expect("schema");
        assert_eq!(
            schema["properties"]["head_sha"]["pattern"],
            common::validation::COMMIT_SHA_PATTERN,
            "{schema}"
        );
    }
}

#[cfg(test)]
mod content_update_tests {
    use super::*;

    fn parse(json: &str) -> UpdateFindingContentRequest {
        serde_json::from_str(json).expect("parse")
    }

    /// 省略は変えない、`null` は消す（`file` / `line`）。
    #[test]
    fn omitted_fields_stay_and_null_clears_the_location() {
        let request = parse(r#"{"title":"t"}"#);
        assert_eq!(request.title.as_deref(), Some("t"));
        assert_eq!(request.file, None);
        assert_eq!(request.line, None);

        let request = parse(r#"{"file":null,"line":null}"#);
        assert_eq!(request.file, Some(None));
        assert_eq!(request.line, Some(None));
    }

    /// 起票と同じ上限で見る。欄が一つも無い直しは通さない。
    #[test]
    fn edits_follow_the_same_limits_as_submitting() {
        assert!(parse(r#"{"line":7}"#).validate().is_ok());
        assert!(parse(r#"{"file":null}"#).validate().is_ok());
        for json in ["{}", r#"{"line":0}"#, r#"{"title":""}"#, r#"{"body":""}"#] {
            assert!(parse(json).validate().is_err(), "{json}");
        }
        let long_file = format!(r#"{{"file":"{}"}}"#, "a".repeat(1001));
        assert!(parse(&long_file).validate().is_err());
        let longest_file = format!(r#"{{"file":"{}"}}"#, "a".repeat(1000));
        assert!(parse(&longest_file).validate().is_ok());
    }

    /// 重大度は直せない。送れば値にかかわらず断る（`null` も含む）。
    #[test]
    fn the_severity_cannot_be_edited() {
        for json in [
            r#"{"severity":"low"}"#,
            r#"{"severity":null}"#,
            r#"{"title":"t","severity":"high"}"#,
        ] {
            let errors = parse(json).validate().expect_err(json);
            assert!(
                errors.to_string().contains("severity は直せません"),
                "{json}: {errors}"
            );
        }
    }

    /// CLI が送る形。省いた欄は送らず、消す欄は `null` で送る。
    #[test]
    fn serializing_skips_omitted_fields_and_sends_null_to_clear() {
        let request = UpdateFindingContentRequest {
            title: Some("t".into()),
            line: Some(None),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({ "title": "t", "line": null })
        );
    }
}
