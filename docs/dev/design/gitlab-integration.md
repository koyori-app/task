---
title: GitLab 連携の設計
description: GitLab.com と self-hosted GitLab に対応する連携の設計判断、比較した代替案、スタック構成、未確認事項を記録する。
updated: 2026-12-09
sidebar:
  order: 10
---

この設計記録は GitLab 連携における判断の理由と比較した代替案を残すための文書であり、現在の API の形と振る舞いの定義元は各機能の仕様書にある。

設計の土台には、Forgejo 連携で整備した共通基盤を据える。
具体的には、連携先を保持する `forge_integrations` テーブル、ホスト情報を持つ `reviews` テーブルと `RepoRef`、イベントを正規化する `service::forge::events`、レビュー結果を判定して投稿する `review_summary` と待ち行列を共有する。
既存の GitLab 用ログイン OAuth（`gitlab` と `gitlab_selfhosted`、スコープ `read_user`）は認証専用であり、リポジトリの読み書きや Webhook を扱う連携機能とは資格情報と設定を分離する。

本書における GitLab の仕様と保守期間の記述は、2026-12-09 時点で取得した GitLab 公式文書（英語版、保守対象は 19.6、19.5、19.4）と endoflife.date のデータに基づく。

## 既存基盤との接続とデータモデル

Forgejo 連携では、テーブルの一般化（T1）、レビューのホスト対応（T2）、連携用 OAuth と設定（T3）、Webhook 受信と Issue 同期（T4）、レビュー投稿（T5）、パーマリンクとスニペット（T6）の 6 層に分けて実装した。
T1 と T2 の基盤は GitLab 連携でもそのまま使う。
一方、認証とクライアントライブラリを収める `auth-core` 側にはログイン用の `auth-core-gitlab` のみがあり、GitLab 用の REST クライアントと Webhook 検証を担うクレートがまだ無い。
そのため、`auth-core` に `forge-gitlab` を新設し、`auth-core-gitlab` に連携用スコープ（`api`）を持つプロバイダを追加する。

共有する基盤と、GitLab 対応のために拡張する箇所は次のとおりである。

- そのまま共有する部品：`forge_integrations` テーブル、`RepoRef` とホスト曖昧性解決の規則、`service::forge::events`（`ForgeEvent` と `PrAction`）、`review_summary` の判定と `review_summary_queue`、Issue 同期の上位層と改名書き戻しのロック。
- 拡張する部品：`forge_integrations_host_shape_check` の CHECK 制約に `gitlab` の形（`host_url` 非空、`installation_id` が NULL、Webhook 秘密を保持）を追加するマイグレーション、`Integration` 列挙型と `Forge` 列挙型への `Gitlab` バリアント追加、GitLab 専用の連携設定 `GitlabIntegrationSettings`、および連携カード UI。

マイグレーションのロールバック（down）は、`gitlab` の行が残っていればエラーで拒否する形を採る。
これは既存ホストのマイグレーションと同じ方針である。

`forge_integrations` と `reviews` の各列に対する GitLab の値のマッピングは次の表のとおりである。

| 列 | GitLab での値 |
|----|--------------|
| `host` | `gitlab`（GitLab.com も self-hosted も同じ値とし、区別は `host_url` で行う） |
| `host_url` | `canonical_instance_url` を通した値（GitLab.com は `https://gitlab.com`、self-hosted はサブパス込みで `https://example.org/gitlab` の形） |
| `pr_number` | マージリクエスト（MR）の `iid`（プロジェクト内の番号、画面と URL の `!123`）。REST API のすべての MR エンドポイントは `:merge_request_iid` を取るため、インスタンス全体の `id` は使わない |
| `repo_owner` と `repo_name` | 名前空間の全体と最後の段（次節の案 A） |
| `repo_id` | GitLab プロジェクトの数値 ID。改名や移動に強い識別子として保持する |

### 入れ子のグループと名前空間の表現

GitLab のプロジェクトは `group/subgroup/.../project` のようにグループを深く入れ子にできる（`path_with_namespace`）。
既存のテーブル定義、`RepoRef`、一意制約は `repo_owner` と `repo_name` の 2 列を前提としており、CLI と MCP のリポジトリ指定も `owner/name` の形式である。
この違いを吸収するため、3 つの案を比較した。

- 案 A：`repo_owner` に名前空間の全体（`group/subgroup`）を入れ、`repo_name` に最後の段を入れる。
  テーブルの列も一意制約も変更せずに済み、`owner/name` の指定は最後の `/` で分割すればよい。
  ただし `repo_owner` に `/` が含まれるため、GitHub と Forgejo 向けの検証（`OWNER_RE` 等）は GitLab に適用しない。
- 案 B：`repo_full_path` 列を新設し、GitLab ではそこを鍵とする。
  既存テーブルの構造が増え、`reviews` の一意制約も変更することになる。
- 案 C：入れ子のグループを拒否し、初版は 2 段のみを許す。
  実装は軽いが、self-hosted 環境では入れ子のグループが多用されるため、多くのリポジトリを連携できない見込みである。

テーブルと一意制約の変更を避けつつ self-hosted の実用性を保つため、案 A を採ると決めた。
案 B は既存スキーマと T2 の一意制約への影響が大きく、案 C は実運用上の制約が強すぎるため採らなかった。

`repo_owner` に `/` が入ることで影響を受ける既存の読み手を洗い出した結果は次のとおりである。

| 読み手 | 現行の作り | `/` 入りで起きる問題 | GitLab での手当て |
|--------|-----------|---------------------|------------------|
| CLI の `--repo` 検証 | `/` で 2 分割できなければ拒否する | `group/sub/proj` を拒否する | 最後の `/` で分割（`rsplit_once('/')`）し、名前空間は 1 段以上を許す |
| HTTP API の `repo` 引数 | 先頭の `/` で分割し、後半に `/` があれば拒否する | 2 段目以降が名前に残り拒否される | `rsplit_once('/')` に改める |
| CLI の origin 照合 | パスを `/` で割り 2 段でなければ照合しない | 入れ子のグループの remote を連携先と照合できない | GitLab 連携は `host_url` のサブパスを除いた残りのパスを `repo_owner/repo_name` と比べる |
| パーマリンクの照合 | GitHub は `OWNER_RE`、Forgejo は `/src/commit/` の前の 2 段を読む | 入れ子を照合できない | GitLab は `/-/blob/` の前をすべて名前空間とプロジェクトとして扱う照合を追加する |
| CLI の URL 組み立て | `{host_url}/{owner}/{name}` や `git@host:{owner}/{name}.git` を組む | 問題なし（そのまま正しいパスになる） | 手当て不要 |
| REST API とスニペット取得 | GitHub と Forgejo 専用の経路 | GitLab は通らない | GitLab クライアントは数値の `repo_id` で `/projects/:id/...` を呼び、名前空間の URL エンコードを避ける |
| パーマリンク表示と連携カード | `${owner}/${repo}` をキーや表示に使う | 問題なし（一意かつ判読可能） | 手当て不要 |
| 一意制約と索引 | 列の値で比較する | 影響なし | 手当て不要 |

結果として、修正が必要なのは CLI の `--repo`、HTTP の `repo` 引数、CLI の origin 照合、パーマリンク照合の 4 か所にとどまる。
いずれも最後の `/` で分割するか段数を数えない形に改めれば、GitHub と Forgejo の 2 段構成では従来と同一の結果になる。
なお、バックエンドの API ルート引数にもフロントエンドのページルートにも `repo_owner` は含まれていないため、`/` を含む値がルーティングを壊すことはない。

CLI の origin 照合については、既存の `matches` が `github` と `forgejo` のみを対象としているため `gitlab` を追加する。
HTTPS の照合では `host_url` のパスを前方一致で剥ぐ際に `/` の境界を確認しているため、`/gitlab` が `/gitlab2` に誤一致することはない。
SSH の形（SCP 形式の `git@host:path` と `ssh://` 形式）は Web のサブパスを付けずに照合し、SSH のポートは比べない。`ssh://` 形式は GitLab の連携とだけ照合し、GitHub と Forgejo では従来どおり一致しない。
SSH のホスト名が HTTPS のホスト名と異なるインスタンスでは照合できない。CLI の照合対象は HTTPS の remote と、HTTPS と同じホストの SSH の形に限る。

GitLab 連携では `OWNER_RE` を適用しない代わりに、サービス側の保守的な規則として `repo_owner` に次の検証を課す。

- `/` で分割した各段が空でなく、`.` と `..` でもなく、先頭と末尾に `/` が無いこと。
- 各段の文字は英数字、`_`、`-`、`.` のみに限ること（`?`、`#`、`%`、空白、制御文字を拒否する）。
- 段数と全体の長さに上限を設けること（具体値は実装時に決める）。
- 格納する値は、連携作成時にボットが `GET /projects/:id` で取得した `path_with_namespace` を正とし、利用者入力をそのまま保存しないこと。

GitLab 自身のパス文字規則と大文字小文字の区別に関する公式文書は未読である。
公開の self-hosted インスタンス（19 系）で匿名の読み取りを試したところ、`GET /projects/:id` に大文字小文字だけを変えたパスを渡しても同じプロジェクトが返り、`path_with_namespace` は登録時の表記のままだった（2026-12-09）。
そこで、比較には既存の origin 照合やパーマリンク表示と同様に大文字小文字を区別しない方式を採り、格納する値は上のとおり API が返す表記に揃える。

ホスト曖昧性の解決規則（T2）はそのまま機能する。
リポジトリ名だけを指定したときに複数ホストへ同じ `owner/name` が存在すれば、現在の連携先ホストを優先し、特定できなければ `409 ambiguous-pull-request-host` を返す。
ただし GitLab は GitLab.com と self-hosted の両方が `host = gitlab` となるため、`--host gitlab` だけでは一意に定まらない場合がある。
CLI のレビュー関連サブコマンドと MCP のレビューツールはすでに `host_url` と `from_host_url` を受け取れるため、GitLab 向けの案内では `host_url` の指定方法を明示する。

## 語彙の対応とレビューの振る舞い

GitHub や Forgejo の概念と GitLab の概念は、次の表のように対応づける。
サービス内部のレビュー語彙（`APPROVED`、`CHANGES_REQUESTED`、`DISMISSED`）と共通の判定ロジック（`pr_comments`）は変更せず、GitLab からの受信と GitLab への投稿の処理で変換する。

| GitHub または Forgejo | GitLab | 変換の方針 |
|----------------------|--------|-----------|
| Pull Request と番号 | Merge Request と `iid`（`!123`） | `pr_number` に `iid` を入れる。UI 上の呼称は「PR」のまま維持する |
| Issue コメントと PR コメント | note（`noteable_type` は Issue、MergeRequest、Commit、Snippet） | 要約コメントは MR の note として投稿または更新し、既存の `summary_marker` を本文に埋め込む |
| レビューの `APPROVED` | approval（`POST .../approve`） | task からは付けない（要約の note だけを出す） |
| レビューの `CHANGES_REQUESTED` | レビュアー状態の `requested_changes`（Draft Notes の `bulk_publish`） | 要約の note に加え、G4b で Bot の名義の `requested_changes` を付けて外す（本人の名義は TASK-752 で見送り） |
| `DISMISSED` | unapprove（`POST .../unapprove`） | task からは取り消さない（承認を付けないため） |
| Draft PR | `draft`（旧 `work_in_progress`） | MR の `changes.draft` の前後から `PrAction::ConvertedToDraft` と `ReadyForReview` を決める |
| `X-Hub-Signature-256` と `X-Forgejo-Signature` | Standard Webhooks の `webhook-signature`（19.0 以降） | HMAC-SHA256 署名のみを受け入れ、旧来の `X-Gitlab-Token` は使わない |
| イベント名（`pull_request` 等） | `X-Gitlab-Event`（`Merge Request Hook`、`Note Hook`、`Issue Hook`、`Push Hook`） | 受信エンドポイントで `service::forge::events` へ正規化する。`Tag Push Hook` は `forge::events` にタグ事象が無いため受けない |
| 配信 ID | `webhook-id`（19.0 以降、`Idempotency-Key` と同値） | 重複配信の除外キーに使う |

### UI 上の呼称

GitLab ではプルリクエストをマージリクエスト（MR）と呼び、番号の接頭辞も `#` ではなく `!` を使う。
UI や通知の文言の扱いについて、3 つの案を比較した。
調査時点で、フロントエンドの `.vue` と `.ts` に PR 関連の語を含む行は 135 行（35 ファイル）、そのうち画面表示用の文字列は 38 か所（18 ファイル）あり、バックエンドの API 説明、通知本文、MCP と CLI の説明には 47 か所あった。

| 案 | 内容 | 見積もりの手間 |
|----|------|---------------|
| 案 1（採用） | 呼称は「PR」のままとし、番号は `pr_number`（MR の `iid`）を既存と同じ形で表示する。GitLab 画面へのリンクのみ MR の URL（`{host_url}/{owner}/{name}/-/merge_requests/{iid}`）とする | 0 |
| 案 2（別課題へ分離） | 連携先ホストに応じて出し分ける（GitLab は「MR」と `!`）。フロントエンド 38 か所を共通関数に寄せ、バックエンド通知本文を出し分ける。API や CLI の説明は「PR（GitLab では MR）」とする | フロントエンド 1 日、バックエンド半日、試験半日 |
| 案 3（不採用） | すべての文言を中立的な語（「変更の依頼」等）へ置き換える | 案 2 より広い（85 か所）。GitHub 利用者の表示まで変わる |

初版のスコープを抑えるため、本スタックでは案 1 を採ると決めた。
連携先ホストに応じた「MR」への出し分け（案 2）は、本スタックとは別の課題として扱う。

### 変更要求の扱いと二段階の実装

GitLab へ出すのは要約の note で、本経路（G4）は承認も取り消しもしない。変更要求を状態として付ける強い手段（Draft Notes API）は、実機確認後の別段階（G4b）に分け、実機での確認の後に Bot の名義で実装した（次の「G4b の振る舞い」）。

G4 の振る舞いは次のとおりである。

1. 目印（`summary_marker`）つきの要約の note を、投稿または更新する。目印は誰でも書けるので、作成者が Bot の利用者 id と一致する note だけを自分の note とする（`system: true` の note は除く）。
2. 指摘の有無に関係なく、`approve` も `unapprove` も呼ばない。
3. `401` と `403` は再送せずログに残し、`429` と `5xx` はジョブを再試行する。

承認を付けない理由は、レビューの指摘の決定（2026-10-10）と同じである。Bot の承認は必須の承認の数に数えられうるので、空のラウンドを 1 本出すだけで GitLab 側の承認の条件まで満たせてしまう。承認はレビュワー本人の名義に限るが、本人の書き込みの scope を持つ token がまだ無い（ログインの OAuth は読み取りだけ）。

GitLab には Draft Notes API の `POST .../merge_requests/:iid/draft_notes/bulk_publish` に `reviewer_state`（`requested_changes` または `reviewed`）を指定できるエンドポイントがある。
これを本経路から外し G4b へ分離した理由は 5 つある。

- `reviewer_state` がどのバージョンで導入されたかが公式文書の History 欄に記されていない（`ids` が 19.7 で入ったとの記載のみ）ため、対応下限の 19.1 で動くか不明である。
- 文書には「変更要求できないときは `reviewed` になる」とあり、19.6 以降は変更要求に MR 承認の権限が要る（MR reviews）と記されているが、ボットに必要なロールや MR のレビュアー割り当てが必要かは Draft Notes API のページに記載がない。
- レビュアーを追加するエンドポイント（`PUT .../merge_requests/:iid` の `reviewer_ids`）は既存レビュアー全体を置き換える仕様であり（MR API）、複数レビュアーの指定は Premium と Ultimate の機能と記されている（MR reviews、Free が 1 名までとは明記されていないが含意される）。
  ボットをレビュアーに割り当てると人間のレビュアーを追い出してしまうため、ボットをレビュアーに追加する手段は採らない。
- 下書きが 0 件の状態で `bulk_publish` を呼んだときの挙動が文書にない。
- 「変更を要求したときにマージを防ぐ（Prevent merge when you request changes）」は Premium と Ultimate の機能である（MR reviews、16.11 で `mr_reviewer_requests_changes` フラグつき導入、17.2 で既定有効、17.3 でフラグ削除）。

最後の点について、公式文書（MR reviews）を精査しても「Free では変更要求が記録されるだけでマージを止めない」とは明記されていない。
節のバッジは Premium と Ultimate だが、マージを止める旨の本文にプラン限定が付いていないため、Free での挙動は実機で確認する必要がある。
同ページによれば、変更要求でマージが止まる場合でも、マージ権限を持つ別の利用者が上書きできる（この上書き機能が Premium と Ultimate に限るかは文書から確定できない）。
したがって、強い手段であっても最終的なマージ阻止にはならない。

仮に Free プランで変更要求がマージを止めないのであれば、G4b の阻止力は G4 の「要約の note だけ」と変わらず、GitLab の画面上でレビュアー状態が変更要求と表示される点のみが違いになる。
G4b は、後述の「実機での確認方針」に沿う実機確認の後に実装した。
実装する理由は 2 つある。
1 つ目は、運用者が後に Premium 以上へ課金すれば、変更要求でマージを止める機能がそのまま効くことである。
2 つ目は、その機能が Free プランに降りた場合にも効くことである。
Free プランの間は、GitLab の画面にレビュアー状態が表示されるだけの価値にとどまる。

#### G4b の振る舞い

実機（GitLab 19.6.2-ee、Free）で確かめた結果に沿って、要約のジョブが Bot の名義で変更要求を付けて外す。承認はしない。

- 付ける条件は GitHub の変更要求と同じである（MR が open、最新ラウンドの head が MR の今の head と同じ、High / Medium の未解決が 1 件以上）。下書き 0 件の `bulk_publish` に `reviewer_state=requested_changes` だけを付けて撃つ。本文は送らないので、要約の note と二重にならず、quick action と `@` の逃がしを通す本文も無い。
- reviewer の一覧を先に読む。Bot の変更要求が既にあれば重ねない。人の reviewer が居て Bot が居なければ撃たない（実機では、人の reviewer が 1 人付いた MR に撃っても、その人は外れず Bot も加わらず、状態は付かず system note だけが残った）。reviewer が居ない MR では、Bot が reviewer に加わり状態が付く。
- 外すのは、マージ可になった MR（open）に限る。先に reviewer の一覧を読み、Bot の状態が `requested_changes` のときだけ `reviewer_state=reviewed` を撃つ。`reviewed`・`unreviewed`・Bot が居ない・一覧を読めない、のときは撃たない（読めない理由はログに残す。`429`・`5xx` はジョブの再試行で一覧を読み直す）。条件で絞る訳は、`reviewed` を撃つたびに MR に system note（`SystemNoteService.reviewed`）が 1 件増え、Bot の状態が同じでも増えるためである。付ける側も同じで、`requested_changes` を撃つたびに system note（`SystemNoteService.requested_changes`）が増えるので、Bot の状態が既に `requested_changes` なら撃たない。撃つと Bot の状態は `reviewed` に上書きされ、画面の変更要求は外れる。Premium 以上では、merge を止める記録（`clear_requested_changes_on_review`）も消え、CE では何もしない。出典は GitLab v19.6.0-ee の `lib/api/draft_notes.rb` と `app/services/merge_requests/update_reviewer_state_service.rb`（状態が同じでも比べずに note を積む）である。実機では撃っていない。Bot は reviewer のまま残す。Free は reviewer が 1 人までで、人の reviewer は reviewer の一覧を置き換えて足すので、Bot が席を塞がない見込みだが、これは文書による
- 名義は Bot である。本人の名義は、書き込める本人の token が要るので見送る（TASK-752）。
- Free では、変更要求の付いた MR を merge できた。画面に reviewer の状態が出るだけで、merge は止めない。
- `reviewer_state` は GitLab v19.1.0-ee の `lib/api/draft_notes.rb` の `bulk_publish` に宣言が無く（`id` と `merge_request_iid` だけ）、19.1 では無視される。v19.6.0-ee の同じ file には `values: requested_changes reviewed` の宣言がある。無視される版では、撃っても記録が残らず、撃った後の読み直しで「付かなかった」と warn に残る。実機の 19.6.2 では効いた。`requested_changes` は MR を承認する権限（`approve_merge_request`）が要り、無ければ `reviewed` に落ちる（`update_reviewer_state_service.rb`、v19.6.0-ee）。その場合は変更要求が付かず、`reviewed` の記録が MR に残る。ジョブは失敗にならず、実機では Developer の Bot で効いた
- Bot に MR を承認する権限が無いと、変更の要求は付かず、一度だけ試して諦める。撃っても Bot の状態が `requested_changes` にならなかった（外す時は `requested_changes` のまま）MR の head は、Redis に覚えて（TTL は 7 日）、同じ MR の同じ head では二度と撃たない。head が進めば、また一度だけ試す。覚えが消えても、次の要約で一度試し直すだけである（MR に記録が 1 件増える）。覚えを読めない時は撃たない。付けるのと外すのは別の覚えである。落ちた事は覚えた時に一度だけ warn に残す
- 同じ GitLab の同じ MR を、task の別のプロジェクトも連携していることがある。Bot はインスタンスで一人で、変更の要求は MR にただ一つしか付かない。そこで外す前に、同じ `host_url`・`repo_id` の連携を持つ他のプロジェクトのうち、最新のラウンドが同じ head に出ていて High / Medium が未解決のものがあるかを、有無だけ見る。あれば外さない（他のプロジェクトの指摘の中身は読まない）。別のリポジトリ・別のホスト・別の MR・別の head の指摘は数えない。付ける側は、Bot の状態が既に `requested_changes` なら重ねないので、他のプロジェクトが付けていても二重にならない。読めない時は外さずジョブを再試行する
- reviewer の一覧は GitLab がページに分けて返す（既定は 20 件）。Bot が見つかるか最後のページに届くまで、1 ページ 100 件で最大 5 ページ読む。上限までに決まらない時は、付ける側も外す側も撃たない。2 ページ目以降を読めない時も、回り続けず、認可と無いものは再送せず、`429`・`5xx` は再試行する

なお、GraphQL については公式リファレンスの入口ページしか取得できず、変更要求に相当する mutation の有無は未確認である。
必要な操作は REST API で足りるため、GraphQL は使わない。

### マージリクエストの承認イベントの受信

`Merge Request Hook` の `object_attributes.action` には、承認の `approval` と `approved`、取り消しの `unapproval` と `unapproved` がある（Webhook events の Payload structure）。
1 回の承認で届くのは `approval` か `approved` の片方だけで、1 回の取り消しで届くのも `unapproval` か `unapproved` の片方だけである。
GitLab v19.1.0-ee の `execute_approval_hooks_service.rb` は、CE では常に `approved` を送り、EE では必須の承認が残っていれば `approval`、揃えば `approved` を送る。
`remove_approval_service.rb` は、CE では常に `unapproved` を送り、EE では承認済みから外れたときだけ `unapproved`、ほかは `unapproval` を送る。
よって必須の承認の数が 0 の Free と CE では、人の承認と取り消しは `approved` と `unapproved` で届く。

今は承認のイベントを取り込まず、受け口が 200 を返して捨てる（内部に読み手が無い。GitHub と Forgejo の受け口もレビューのイベントを取り込まない）。
後で取り込むときは、4 つとも `user` の人ごとの承認と取り消しとして扱う。
システムが起こした承認解除（`object_attributes.system = true` と `system_action`）は、`user` が push した人などで、外れた承認の持ち主とは限らないため、誰の取り消しかを言い切れない。
MR の note も同じ理由（読み手が無い）で取り込まない。

人間のレビュアーが付けた変更要求が Webhook で配信されるかは公式文書で確認できていない。
実機で確認できるまでは、人間の変更要求を内部の `CHANGES_REQUESTED` へ変換しない。

## Issue の同期

同期の作りは Forgejo に揃える。同期するのは題・本文・開閉の 3 つだけで、担当者・ラベル・コメントは写さない（Forgejo の同期も扱わない）。

- 識別子：プロジェクト内番号の `iid`（画面の `#12`）を `github_issue_links` の番号列に入れる。
- 向き：取り込み（`import_project`）、Webhook の後の取り直し（`refresh_issue`）、タスクから Issue への書き戻し（`edit_issue`）の 3 つ。配信は番号だけを運び、ジョブが Bot で取り直す。
- 循環の防止：同期した 3 つのハッシュと Issue の `updated_at` で止める（Forgejo と同じ）。
  GitLab は題の前後の空白を落とし、説明の `\r` と末尾の空白を落として持つので、書き戻しはその形に整えてから送り、ハッシュもその字で控える。
- 機密 Issue：同期しない。Webhook の登録で `confidential_issues_events` を `false` にし、配信・一括の取り込み・取り直し・書き戻しの直前の 4 つで、今の `confidential` を確かめる。
  取り込んだ Issue が後から機密になったときは、結びを残したまま何も読み書きしない（機密を外せば同期が再開する）。それまでに写した題と本文はタスクに残る。
- 種別：扱うのは Issue（配信の `object_attributes.type = "Issue"`、API の `issue_type = "issue"`）だけで、Task・Incident などの work item は捨てる。
- 状態：`opened` と `closed`。Webhook の `action` は `open`、`close`、`reopen`、`update` を扱う。
- 再試行：`429` と `5xx` はジョブが再試行する。`403` と `404` は警告して終え、書き戻しの要求を下ろして失敗をリンクに保存する。書き戻しの直前に機密か work item に変わっていたときも同じで、状態コードは `NULL` にする。

### quick action を実行させない

GitLab は API で説明を更新するときや note を投稿するときも quick action を実行する（v19.1.0-ee の `app/services/issuable_base_service.rb`）。
タスクの字をそのまま送ると、タスクを編集できる人が `/move` や `/make_confidential` を Bot の権限で実行できる。
利用者の字を GitLab へ送る所は、どれも `service::gitlab::quick_actions` を通す。G4 のレビューの note も同じ関数を通す。

- 改行を LF に揃え、残る `\r` と tab 以外の制御文字を落とす。GitLab の抽出は `\r` を消してから行を見るので、`/mo\rve` は `/move` になる。
- 行頭（空白を含む）の `/名前`（`/` と空白以外の並びで、直後が空白か行末。今の GitLab の名前は英字と `_` だけだが、後の版に備えて広く取る）に `\` を 1 つ足す。読み込むときは 1 つ外すので、往復で字は変わらない。`/usr/bin` のような path は当たらない。
- code block や引用の中かは見分けない。GitLab が実行するのは最上位の段落の行だけだが、Markdown の解し方が食い違うと穴になる。そのため code block の中の該当する行は、GitLab の画面に `\` が見える。
- 題は 1 行にする（改行と制御文字は空白にする）。
- note では `@` の通知も無くす。mention になりうる `@`（と `@` を指す実体参照）の直後に U+200B を挟む。名前の字が続く `@` には全て挟み、email にも挟まる。触らないのは、直後が無い・空白・ASCII でない字の `@` だけ。GitLab は Markdown と HTML を解いた後の字で mention を照らすので、直前の字からは mention にならないと言い切れない。写した字には見えない 1 文字が混じる。GitLab の mention は `@` の直後に ASCII の名前の字が続くときだけ当たる（v19.1.0-ee の `app/models/user.rb` の `reference_pattern`）。Markdown の `\@` は raw HTML の block の中では解かれないので使わない。Issue の書き戻しの本文は変えない。

### 書き戻しと mention の通知

タスクから書き戻した本文に GitLab の mention があれば、GitLab の通知になりうる（`@all` と `@group` は全員への通知になる）。
GitLab で書かれた `@名前` を、タスクで編集して戻すときに字を変えると Issue の本文を傷めるので、書き戻しの本文の `@` は変えない。
通知が飛ぶのは更新で新しく増えた相手だけで（v19.1.0-ee の `app/services/issues/update_service.rb` の `handle_added_mentions`）、書き戻す本文を書けるのは、そのタスクのプロジェクトを編集できる人に限る。

## パーマリンクとスニペットの取得

GitLab のファイルパーマリンクは `{host_url}/{namespace}/{project}/-/blob/{sha}/{path}#L{start}[-{end}]` の形を照合対象とする。
行範囲の終端には `L` が付かない（`#L1-5`）。
`?ref_type=heads` などのクエリが付いた URL や、`/-/` を含まない旧形式の `/blob/` は照合せず、通常のリンクとして残す。

照合時は、`host_url` のサブパスを `/` の境界で剥いだ後、`/-/blob/` より前をすべて名前空間とプロジェクト名として解釈する。
これにより、入れ子のグループを含むパーマリンクを扱える。
境界を確認して剥ぐことで、`https://example.org/gitlab` が `https://example.org/gitlab2/...` に誤一致する問題も防ぐ。
サブパスを剥ぐには許可一覧が要るため、画面は `/-/blob/` より前を分けずに送り、バックエンドが許可一覧のインスタンスで分ける。

スニペット取得の認可は、インスタンス許可一覧だけでなく連携行の存在を必須とする。
まず `host_url` が許可一覧に無ければ外部へ一切通信せず 404 を返す。
許可一覧にある場合でも、閲覧者が参照できる連携行に `(host = gitlab, host_url, 名前空間, プロジェクト)` が一致するものが無ければ取得しない。
取得時は URL 由来のパスではなく連携行に保存された `repo_id` を使い、公開リポジトリであっても未連携であれば取得せず、常にボットトークンを付与する。
この制限を置かないと、インスタンス共通のボットが読める未連携の非公開リポジトリの内容を、パーマリンクを貼るだけで他者に読ませる穴が生じるためである。

ファイル本文の取得には `GET /projects/:id/repository/files/:file_path/raw?ref={sha}` を使う。
`:id` に数値の `repo_id` を使うことで名前空間の URL エンコードを避け、リポジトリの改名にも強くなる。
`:file_path` はパス全体を単一のパス要素としてパーセントエンコードする（Repository files、たとえば `lib/class.rb` は `lib%2Fclass%2Erb`）。
応答サイズの上限は Forgejo と同じ 2 MiB とし、クライアント側で制限する。
GitLab の前段にあるリバースプロキシが `%2F` を解釈して崩すと 404 になりうる点が懸念される（公式文書では未確認）。
前段にプロキシを置いた公開の self-hosted インスタンスでは、入れ子のグループのパスを `%2F` で包んだプロジェクトの指定も、そのパスでの raw の取得も 200 で通った（2026-12-09）。
ただし前段の設定はインスタンスごとに違うため、運用ドキュメントに前段プロキシ設定の注意事項を添える。

### SHA-256 コミットハッシュへの備え

GitLab のパーマリンク照合とスニペット取得は、最初から 40 桁と 64 桁の両方のコミットハッシュを受け取れる形で実装し、共通のハッシュ検証があればそこへ寄せる。

ただし、GitLab の SHA-256 リポジトリに関する公式文書（`sha256_repositories/` と `object_format/`）は取得時に 404 であり、GitLab がどのバージョンから SHA-256 リポジトリを一般提供しているか、また API が 64 桁の SHA を返すかは一次資料で確認できていない。
確認が取れるまでは、試験で「64 桁のハッシュを受けても壊れないこと」のみを保証し、GitLab の SHA-256 リポジトリへの正式対応とは謳わない。

## 認証と権限の設計

連携機能の設定 `GitlabIntegrationSettings`（インスタンスごとの `url`、`client_id`、`client_secret`、`bot_token`）は、ログイン用の `OAUTH_GITLAB_SELFHOSTED_*` と分離して持つ。
スコープと資格情報の所有者が異なるためである。
URL 正規化の `canonical_instance_url` は共通の関数を使う。

サービス側で連携を作成および解除できる権限は、Forgejo と同じく `require_integration_manager` とする。

トークンの使い分けも Forgejo の設計を踏襲する。
接続時のリポジトリ一覧の取得、利用者が管理者権限を持つことの確認、および Webhook の登録には、利用者の OAuth2 トークンを使う。
この利用者トークンは接続操作の間だけ Redis（`select_token`）に保持し、連携行には保存しない。
同期や MR 情報の取得といった継続的な処理は、インスタンス共通のボットトークンで行う。

利用者トークンを永続化しない設計には、OAuth リフレッシュトークンの問題が起きない利点もある。
GitLab の OAuth 2.0 では、リフレッシュ時に現在のアクセストークンとリフレッシュトークンの組が無効化されて新しい組が返される（OAuth 2.0）。
もし利用者トークンを保存して並列に更新すれば競合で失効する恐れがあるが、本設計では永続化しないため回転の排他制御が不要になる。
接続操作の途中でアクセストークンが切れた場合（既定 2 時間）は、利用者に再認可を求める。

ボットトークンの種類については、project access token を候補から外した。
project access token は単一プロジェクトの資源にしか使えず、GitLab.com では Premium 以上でなければ作成できないためである（Project access tokens）。
group access token の公式文書は未読だが、同様に単一グループへ縛られると見込まれる。
したがってボットには、service account（Service accounts、Free プランでも 18.11 から一般提供）または専用の一般アカウントの個人アクセストークン（PAT）を使う。
運用者が連携対象の各プロジェクトへボットをメンバー追加する運用とし、連携作成時にボットのアクセス権を確認して不足していれば 409 で拒否する。

操作ごとのトークンと GitLab 側で必要なロールは次の表のとおりである。

| 操作 | 使用トークン | GitLab で必要なロール |
|------|-------------|----------------------|
| 連携候補リポジトリの一覧取得 | 利用者 OAuth（接続時のみ） | 利用者が Maintainer 以上のプロジェクトを一覧に表示 |
| プロジェクト管理権限の確認 | 利用者 OAuth | Maintainer 以上 |
| ボットの参加と権限の確認 | ボット | 下のボット操作に必要なロール（不足時は 409 で作成を拒否） |
| Webhook の登録 | 利用者 OAuth | Maintainer 以上（Project webhooks API） |
| Webhook の削除（連携解除） | ボット | Maintainer 以上。権限不足または 404 のときは解除を完了とし、GitLab 画面での手動削除を案内する |
| MR、Issue、note の読み取りと書き込み | ボット | Developer 以上の見込み（ロール権限表は未読、要確認） |
| `approve` と `unapprove` | 使わない | Bot では承認も取り消しもしない |
| スニペット取得 | ボット | Reporter 以上の見込み（要確認） |
| バージョン確認（`GET /metadata`） | ボット | 認証が必要（匿名では 401。公開の self-hosted インスタンスで確認） |

## self-hosted インスタンスとセキュリティの扱い

連携対象は、運用者が許可一覧（`GITLAB_INSTANCE_URLS` と対応する資格情報およびボットトークン）に登録したインスタンスに限る。
許可一覧に無い URL は連携作成時に拒否する。
GitLab.com も許可一覧の 1 要素として扱い、特別な分岐は作らない。

サブパス配下の運用（`https://example.org/gitlab` 等）は、`canonical_instance_url` でサブパスを保持することで対応する。
API の基底 URL は `{host_url}/api/v4`、OAuth エンドポイントは `{host_url}/oauth/authorize` と `{host_url}/oauth/token` とする。
パス結合で先頭に `/` を付けた文字列を `Url::join` に渡すとサブパスが消えるため、文字列として結合してから URL としてパースする。

連携設定では `https` スキームのみを許可し、`http` の URL は設定読み込み時に拒否する。
ボットトークン、OAuth 資格情報、Webhook 秘密鍵が平文で流れるのを防ぐためである。
ログイン用の `canonical_instance_url` は `http` も通すため、連携設定の読み込み側で明示的に弾く。
ローカル開発で HTTP が必要な場面は、試験用の偽サーバーで賄う。

HTTP クライアントの振る舞いと外部通信の制約は次のとおり定める。

- リダイレクトとタイムアウト：リダイレクトは追わず、接続タイムアウト 10 秒、全体タイムアウト 30 秒とする（Forgejo クライアントと同一）。
- ページネーション：GitLab の REST 文書（Pagination Link header）は自前で URL を組み立てず応答の `Link` ヘッダを使うよう勧めている。
  一方で外部応答の URL を無条件に辿ると SSRF やトークン漏洩の危険がある。
  両立させるため、`Link` の `rel=next` が `{host_url}/api/v4/` で始まり、スキーム、ホスト、ポートが `host_url` と一致するときだけ辿り、一致しなければ停止する。
  オフセット方式の一覧は `x-next-page` と `Link` の両方を返し、キーセット方式の一覧は `Link` だけを返す（公開の self-hosted インスタンスで確認）。
  クライアントは `x-next-page` を先に見て、無ければ `Link` の `rel=next` の有無を見る。
- レート制限（429）：`Retry-After` ヘッダがあればその秒数だけ待機し、無ければ Forgejo のスニペット取得と同じ既定秒数で待機する。
  なお、GitLab が 429 応答に `Retry-After` を付与するかは公式文書で未確認である。
- ローカルネットワーク宛の Webhook：GitLab は既定で Webhook からプライベートアドレス（`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`、`127.0.0.1` 等）への送信を拒否する（Outbound requests）。
  本サービスと GitLab を同一の内部ネットワークに置く場合は、運用者が GitLab 管理設定でローカルネットワークへの送信を許可する必要がある。
  この旨は[運用の手順](/self-hosting/gitlab-integration)に記載し、Webhook 登録が GitLab 側から拒否された場合はその理由を連携画面へ表示する。
- 秘密情報の秘匿：ボットトークン、OAuth トークン、Webhook 署名トークンはログにもエラー文にも出さず、`Debug` 出力でも伏せる。

### TLS 証明書の検証

self-hosted GitLab への HTTPS 接続における証明書検証について、3 つの案を比較した。

| 案 | 内容 | 手間 | リスク |
|----|------|------|--------|
| 案 1（採用） | OS の信頼ストアのみで検証し、追加設定や無効化フラグを設けない | 0 | なし |
| 案 2（不採用） | インスタンスごとに CA 証明書の PEM を設定で渡し、信頼ストアに追加する | 半日から 1 日 | 小 |
| 案 3（不採用） | 証明書検証を無効化するフラグを設ける | 2 時間から 3 時間 | 大（中間者攻撃でトークンと Webhook 秘密鍵を奪われうる） |

本サービスの HTTP クライアント（`reqwest` の `rustls` 構成）は `rustls-platform-verifier` を介して OS の信頼ストアを参照している。
運用の単純さと安全性を重視し、案 1 を採ると決めた。
自己署名証明書や私設 CA を使うインスタンスには接続せず、[運用の手順](/self-hosting/gitlab-integration)に次の前提を明記する。

- インスタンスは公的 CA の証明書（Let's Encrypt 等）で公開するか、Cloudflare 等の前段プロキシを通して公的 CA の証明書を提供する。
- `GITLAB_INSTANCE_URLS` に指定するホスト名は証明書の対象名と一致させ、証明書の更新を自動化する。
- GitLab から本サービスへ送られる Webhook 方向の TLS 検証は本サービス側の証明書に依存するため、別途正しい証明書を配置する。

### 対応バージョンの下限と Free プランの前提

対応する GitLab のバージョン下限は 19.1 とする。
Standard Webhooks 形式の署名トークンは 19.0 でフィーチャーフラグつき（既定有効）として入り、19.1 でフラグが外れて一般提供された。
19.1 はフラグ設定に左右されず HMAC 署名を利用できる最古のバージョンである。

一方で、2026-12-09 時点の endoflife.date によれば、保守中のバージョンは 19.6（EOL 2027-02-18）、19.5（EOL 2027-01-21）、19.4（EOL 2026-12-17）であり、19.1（2026-06-18 公開、EOL 2026-09-17）はすでに保守期限を過ぎている。
下限を「保守中の最古版」に合わせると毎月変更が必要になるため、機能要件としての下限は 19.1 に固定し、設計書と運用ドキュメントでは「動作下限は 19.1 だが、保守中のバージョン（2026-12-09 時点では 19.4 以上）の利用を推奨する」と分けて示す。

連携作成時には `GET /api/v4/metadata`（Metadata API）をボットトークン付きで呼び、`version` が 19.1 未満であれば作成を拒否する。
`enterprise` と `plan` は記録のみに留め、`plan` は 19.6 で追加された欄であるため `Option` で受け取る。
Metadata API の公式ページには認証の要否が明記されておらず、`GET /metadata` と `GET /version` が併記されている。
公開の self-hosted インスタンスでは、どちらも匿名では 401 を返した（2026-12-09）。
意味が明確な `/metadata` を選び、ボットトークンを付与して呼ぶ。

機能面では、運用するインスタンスが Free プラン（CE と同等の機能）の範囲である前提で設計し、EE 上で運用する場合でも Premium 以上の機能には既定で依存しない。
具体的には次の 5 点を前提から外す。

- push による承認の自動解除：Premium 以上の設定（Approval settings）であるため頼らない。
  承認は task から付けない。システム解除のイベント（`system: true`）は、誰の承認が外れたかを言い切れないので人の取り消しに写さない。
- 複数レビュアー：Premium 以上（MR reviews）であるため頼らず、ボットをレビュアーに追加しない。
- `reset_approvals` API：Free でも使えるが、project または group access token のボットに限られる（MR approvals API）ため、本設計のボット構成では使わない。
- 変更要求によるマージ阻止：Premium 以上（MR reviews）であるため頼らない。
- approval rules：Premium 以上（MR approvals API）であるため使わない。

なお、公式文書は Free、Premium、Ultimate のプラン単位で書かれており、自前ビルドの CE と EE の Free プランとの間に API 上の差異があるかは文書から断定できない。

### Webhook の登録と署名検証

Webhook 登録時、本サービスは 32 バイトの乱数鍵を生成し、`whsec_<base64>` 形式で `POST /projects/:id/hooks` の `signing_token` に渡す（Project webhooks API）。
生成した鍵は暗号化して `webhook_secret_enc` に保存する。
GitLab は `signing_token` の値を応答に含めないため、応答の `signing_token_present`（19.0 から）が `true` であることを確認し、`true` でなければ登録した Webhook を削除してエラーとする。
登録リクエストでは `enable_ssl_verification: true` を明示し、`push_events`、`merge_requests_events`、`note_events`、`issues_events` のみを `true`、`confidential_issues_events`、`confidential_note_events`、`tag_push_events` その他を `false` に設定する。
旧来の `token` 欄は渡さない。

受信エンドポイントは連携行ごとの URL `POST /v1/gitlab/webhook/{integration_id}` とする。
Forgejo は単一 URL で受ける都合上、署名検証の前に本文の JSON をパースして連携行を引いているが、GitLab では URL の `integration_id` から連携行と署名鍵を直接引けるため、署名検証を通るまで JSON をパースしない。
受信処理は次の 5 段階で進める。

1. 本文を raw バイト列として読み込む（上限は 2 MiB を明示する）。
2. `integration_id` で連携行を引く（無ければ 404）。
3. `webhook-timestamp`（Webhooks、秒単位の Unix 時刻）を検証し、過去または未来に 5 分を超えるズレがあれば拒否する。
   なお、GitLab 公式文書は「新しいか確かめよ」とのみ書き閾値を定めていないため、5 分という値は Standard Webhooks の推奨値に基づく。
4. `webhook-signature` を空白で分割し、`whsec_` を除いて base64 デコードした鍵で `{webhook-id}.{webhook-timestamp}.{body}` の HMAC-SHA256 を計算し、`v1,{base64}` がいずれか 1 つと定数時間比較で一致すれば通過させる（Webhooks の Verify the signature）。
5. 署名検証を通過してから JSON をパースする。

旧来の `X-Gitlab-Token` は受け入れない。
`webhook-signature` が欠けている配信は、`X-Gitlab-Token` が付いていても 401 で拒否する。

重複配信の除外には `webhook-id`（Webhooks、17.4 以降の `Idempotency-Key` と同値）を使い、Forgejo と同じ Postgres 待ち行列（`github_webhook::enqueue_delivery`）へ `{integration_id}:{webhook-id}` をキーとして積む。
保存期限と処理失敗時の再送方針は、実装時に Forgejo の待ち行列に揃える。
`X-Gitlab-Instance` ヘッダは文書上「Hostname」とされ例示が `https://gitlab.com` のみでサブパスを含むか不明なため、使用しない。

リポジトリの改名と移動については、GitLab のプロジェクト Webhook に該当イベントが無い。
`project_rename` と `project_transfer` は管理者権限が要る system hooks にのみ存在する（System hooks）ため使わない。
代わりに Forgejo と同じく、受信イベント内の `project.path_with_namespace` が連携行の `repo_owner/repo_name` と食い違った際に本文をそのまま信用せず、ボットで `GET /projects/:repo_id` を引き直して確定した場合に連携行を更新する。
連携行を書き換えるのと同じ transaction で、そのプロジェクトの旧い名前のラウンド（`reviews`）と PR の行（`forge_pull_requests`）も新しい名前へ移す（Forgejo と同じ。[レビュー指摘の決定の記録](/dev/features/review-findings#決定の記録)）。
なお、イベントが発生しない間の改名は次のイベント受信まで検知できない。

## スタックの分割と実装順序

T1 と T2 の基盤は完了しているため、GitLab 連携は次のスタックに分割して進める。

| 段階 | 対象リポジトリ | 内容 |
|------|---------------|------|
| G0 | `auth-core` | `forge-gitlab` クレートを最小構成で新設する（Metadata、project、hooks 登録削除、MR、note、approve、Issue、repository files の REST クライアントと型、Standard Webhooks 署名検証）。`X-Gitlab-Token` の検証は作らず、`bulk_publish` も含めない。`auth-core-gitlab` に連携用スコープのプロバイダを追加し、偽サーバーで試験する |
| G1a | `task` | 入れ子のグループを通す共通経路の修正（前述の 4 か所と `remote.rs` のホスト許可）。GitHub と Forgejo に回帰が無いことをこの PR 単体で確認する |
| G1b | `task` | `forge_integrations_host_shape_check` への `gitlab` 追加マイグレーション、`Integration::Gitlab`、連携設定（許可一覧、資格情報、ボットトークン、HTTPS 限定） |
| G2 | `task` | Webhook 受信エンドポイントの骨格（`/v1/gitlab/webhook/{integration_id}`、raw 本文、署名とタイムスタンプ検証、重複除外、200 応答）、連携専用 OAuth、連携の作成と解除、Webhook 登録、連携カード、運用ドキュメント |
| G3a | `task` | 受信イベントの `service::forge::events` への正規化（push、MR、note）、承認イベントの変換、改名と移動の検知 |
| G3b | `task` | Issue 同期（機密 Issue の除外、双方向同期とループ防止は Forgejo に揃える） |
| G4 | `task` | レビュー結果の投稿（要約の note だけ。承認と取り消しはしない） |
| G4b | `task` と `auth-core` | `bulk_publish` の `reviewer_state` による Bot の名義の変更要求（実機確認の後に実施済み。Premium 以上への課金時と、機能が Free に降りた時に効く。Free の間は画面に状態が出るだけ） |
| G5 | `task` | パーマリンク照合（`/-/blob/`、入れ子、`#L1-5`）、スニペット取得（連携行による認可、2 MiB 上限）、40 桁と 64 桁の SHA 受け入れ |

まず G0 をマージし、`task` 側の各 PR は G0 のリビジョンを参照する。
G1a から G5 は前の PR を土台とするスタックとして積む。
G4b は残し、G4 以降、実機での確認が済んでから切る。

Webhook 受信エンドポイントの骨格は G3a ではなく G2（Webhook 登録と同じ PR）に含める。
GitLab は Webhook 配信が 4 回連続で失敗（4xx、5xx、タイムアウト）すると一時停止し、40 回連続で失敗すると恒久停止する（Webhooks）。
登録機能だけを先に出すと登録先 URL が 404 を返して Webhook が自動停止するため、登録と同時に署名検証済みの 200 応答を返せる骨格を入れておく必要がある。

## 試験と実機確認の方針

自動試験は実の GitLab インスタンスを使わない前提で組み、偽サーバー（`wiremock` または小規模な `axum` サーバー、Forgejo 試験の構成に揃える）で REST API と Webhook 配信を検証する。
バージョン差（19.1 と保守中バージョンでの `plan` 欄の有無など）は偽サーバーの応答で出し分ける。
`X-Gitlab-Token` のみの配信については、受け入れる経路を作らず「401 で拒否すること」だけを試験で縛る。

自動試験で検証する観点は以下のとおりである。

- 署名の正常系と異常系（定数時間比較、空白区切りの複数署名のうち 1 つが一致すれば通ること）。
- `webhook-timestamp` の過去方向および未来方向の許容範囲外拒否。
- 署名検証を通る前に本文 JSON をパースしないこと。
- 存在しない `integration_id` に対する 404 応答と、`webhook-id` による重複除外。
- MR や Issue における `iid` と `id` の取り違え防止。
- 入れ子のグループのパーマリンク照合、`repo_owner` の保守的検証、`host_url` のサブパス境界（`/gitlab` と `/gitlab2` の区別）。
- ページネーションの `Link` ヘッダが別ホストを指すときに追跡を止めること。
- 未連携リポジトリのスニペット取得拒否と、機密 Issue の同期除外。
- GitLab.com と self-hosted に同一 `owner/name` がある場合の 409 曖昧性応答。
- 64 桁のコミットハッシュを受けたときに処理が破綻しないこと。

### 実機での確認方針

自動試験とは別に、一次資料から確認できない仕様を確かめるため、実装段階で実の GitLab インスタンスへ一度だけ疎通させる。
確認環境の確保方法として 2 つの案を比較した。

- 案 (a)（不採用）：専用の検証環境へ GitLab CE を別途構築する。
  複数バージョンを並べて検証できる利点はあるが、必要な計算資源と運用負荷の見積もりが整っていないため採らなかった。
  バージョン差の検証は偽サーバーで代替する。
- 案 (b)（採用）：既存の self-hosted インスタンス上に検証用のグループとプロジェクトを一時的に作成して確認する。

実機への接続は、実装段階で運用者の許可と一時トークンの発行を受けた後に限り行う。
確認する項目は、HMAC 署名検証、`bulk_publish` の `reviewer_state`（対応版、レビュアー割り当て要否、Free プランでのマージ阻止有無）、入れ子のグループでの書き込み、MR の `iid`、ボットに必要なロール、人間の変更要求に対する Webhook 発火、429 時の `Retry-After`、および前段リバースプロキシ経由での `%2F` エンコードの挙動である。

実機確認におけるトークン管理と後片付けは、次の手順で厳格に運用する。

1. トークンの制限と秘匿：運用者が検証用プロジェクト限定の project access token（スコープ `api`、期限は確認日の翌日まで）を発行する。
   作業者はトークンをファイル、ログ、コミット、試験 fixture のいずれにも残さず、確認実行中のプロセス環境にのみ置き、終了後に環境から消去して運用者へ失効を依頼する。
   広範なスコープを持つ利用者 PAT は使わない。
   なお、入れ子のグループの読み取りにグループ権限が必要と判明した場合のみ、group access token への切替を運用者と協議する。
2. 検証資源の作成：運用者が識別しやすい名称で検証用のグループ、サブグループ（入れ子検証用）、およびサブグループ配下の検証用プロジェクトを作成する。
   作成後に作業者が少数のコミット、MR、Issue、および検証用プロジェクト限定の Webhook を登録する。
3. Webhook 受信の一時公開：開発環境でバックエンドを起動し、確認の間だけ一時的なトンネル等を通じて外部到達可能な URL を用意する。
   署名検証を有効にしたまま疎通を確認し、終了次第トンネルを閉じる。
   GitLab 側の outbound requests 設定で配信が弾かれる場合は運用者へ確認する。
4. 後片付け：作業者が Webhook を削除してトンネルを閉じた後、運用者が検証用プロジェクト、サブグループ、グループの順に削除する（削除には Owner 権限が必要と見込まれるため要確認）。
   GitLab には削除を遅延させる設定（delayed deletion、バージョンと設定に依存し要確認）がありうるため、削除後にグループが一覧に残っていないことを確認する。

## 未確認の事項と残る危うさ

設計時点で一次資料から確定できず、実機確認または実装時の調査に委ねる事項は次のとおりである。

### 公式文書から確認できなかった仕様

- Draft Notes の `bulk_publish` と変更要求：`reviewer_state` の導入バージョン（19.6.2 では効き、19.1.0 の源には宣言が無い）、変更要求の上書き権限が Premium 以上に限るか、および GraphQL に同等の mutation があるか。レビュアー未割当のボットが変更要求を付けられること、下書き 0 件時は `204` で状態だけが変わること、Free で変更要求がマージを止めないことは、実機で確かめた。
- GitLab の SHA-256 リポジトリ：該当文書が 404 であったため、作成可否、一般提供バージョン、API の 64 桁 SHA 返却の有無。
- CE と EE Free プランの差：公式文書はプラン単位の記述であり、自前ビルドの CE と EE の Free プランで approvals API 等に差があるか。
- group access token の範囲：公式文書未読のため、単一グループに限定されるかは見込みにとどまる。
- `webhook-timestamp` の許容幅：GitLab 公式文書に具体的秒数がなく、5 分は Standard Webhooks の推奨値である。
- ボットに必要な最小ロール：MR、Issue、note の読み書き（Developer 以上見込み）、スニペット取得（Reporter 以上見込み）の正確な要件。
- 人間の変更要求の Webhook 配信：人間が付けた `requested_changes` が Webhook で通知されるか。
- レート制限時の `Retry-After`：429 応答に `Retry-After` が付くか。
- 前段プロキシによる `%2F` の扱い：確かめた 1 つのインスタンスでは崩れなかったが、前段の設定によって崩れうるか。
- GitLab のパス規則と大文字小文字：公式のパス文字規則（大文字小文字を区別せずに引けることは 1 つのインスタンスで確認した）。
- 機密 Issue の Webhook ヘッダ名：機密 Issue に固有の `X-Gitlab-Event` 名が存在するか。

### 実装時に既存コードまたは実機で確定する点

- `github_issue_links` に全体 `id` を格納する列があるか、Forgejo 同期が Issue コメントを扱うか、scoped label の `::` がラベル名検証を通るか。
- Forgejo の `rename_forgejo` が `reviews` の過去行を更新するか、Webhook 待ち行列の保存期限と再送条件、要約 note の探索処理の詳細。
- 検証用グループの削除に必要なロールと delayed deletion の挙動。

## 出典

本書の外部仕様の記述は、いずれも 2026-12-09 時点で取得した以下の一次資料に基づく（GitLab 公式文書は英語版 `docs.gitlab.com` を定義元とした）。

- GitLab 公式文書：Maintenance policy、Draft Notes API、Metadata API、GraphQL API reference（入口ページ）、Project access tokens、Service accounts、Webhooks、Webhook events、Project webhooks API、Merge request approvals API、Merge request approval settings、Merge request reviews、Merge requests API、Repository files API、OAuth 2.0 identity provider API、System hooks、REST API（Pagination Link header）、Outbound requests。
- endoflife.date：GitLab の保守期間データ（`https://endoflife.date/api/gitlab.json`）。
