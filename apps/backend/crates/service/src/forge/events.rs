//! 受信口が作る正規化イベント（docs/dev/features/tasks/github-tasks/webhook.md）。
//! タスク側の処理はこの型だけを見て、どのホストから来たかで分岐しない。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// リポジトリの識別（§2 の共通列）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeRepo {
    pub host: String,
    pub host_url: String,
    pub repo_owner: String,
    pub repo_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeCommit {
    /// 小文字 16 進
    pub sha: String,
    pub message: String,
    /// ホスト上のアカウント名。解決できなければ空文字列
    pub author_handle: String,
    /// git の author 名
    pub author_name: String,
    pub committed_at: DateTime<Utc>,
    pub html_url: String,
}

/// ジョブのペイロードとして永続化されるので、機微情報を持たせない。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ForgeEvent {
    Push {
        repo: ForgeRepo,
        ref_name: String,
        forced: bool,
        /// push 前の ref の先頭コミット（小文字 16 進）。
        /// ブランチの新規作成では `None`（比較の起点が無い）
        before: Option<String>,
        /// push 後の ref の先頭コミット（小文字 16 進）。
        /// 切り詰められた `commits` を API で埋めるときの終点にする
        after: String,
        /// ホストが `commits` を上限で切り詰めている。
        /// 足りない分は取り直さないと、そのコミットは二度と処理されない
        commits_truncated: bool,
        /// ペイロードに載っていたコミット。並びはホストで違うので、並びに頼らない。
        /// `commits_truncated` のとき欠ける側もホストで違う。GitLab は新しい方の 20 件を載せ、
        /// 古い側が欠ける（webhook events の頁）。Forgejo も新しい順に並べて先頭から上限までを残すので
        /// 古い側が欠ける（Forgejo の `services/webhook/notifier.go`）。GitHub は 2048 件が上限で、
        /// どちら側が欠けるかは文書に無い。取り直しは欠ける向きを仮定せず、集合として重ねる
        commits: Vec<ForgeCommit>,
    },
    /// PR の作成・更新。本文は公開情報なので運んでよい（タスク参照の抽出に使う）
    PullRequest {
        repo: ForgeRepo,
        action: PrAction,
        number: i32,
        title: String,
        body: String,
        author_handle: String,
        /// `open` / `closed`（マージ済みかは `merged_at` で表す）
        state: String,
        #[serde(default)]
        draft: Option<bool>,
        merged_at: Option<DateTime<Utc>>,
        /// 小文字 16 進
        head_sha: String,
        head_branch: String,
        /// 欄を足す前に積まれたジョブには無いので、無ければ `None` で読む
        #[serde(default)]
        head_repo: Option<crate::forge::pull_requests::HeadRepo>,
        html_url: String,
        /// ホスト側で PR が最後に更新された時刻。配送順の逆転を見分ける世代に使う（§5）
        updated_at: DateTime<Utc>,
    },
    /// ブランチの作成。タグは受信口で捨てる
    BranchCreated {
        repo: ForgeRepo,
        branch: String,
        /// ホスト上のブランチの URL。ホストごとに組み立て規則が違うので受信口で作る
        html_url: String,
    },
    BranchDeleted {
        repo: ForgeRepo,
        branch: String,
    },
    /// Issue の作成・編集・開閉。PR は含まない。今は Forgejo の受信口だけが作る
    /// （GitHub の `issues` は正規化前のペイロードのまま運ぶ）。配信の本文は途中の状態に
    /// なりうるので番号だけを運び、ジョブが Issue を取り直す
    Issue {
        repo: ForgeRepo,
        number: i32,
    },
}

/// 処理対象の PR action。それ以外の action は受信口で捨てる。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrAction {
    Opened,
    ReadyForReview,
    ConvertedToDraft,
    Edited,
    Synchronize,
    Reopened,
    Closed { merged: bool },
}
