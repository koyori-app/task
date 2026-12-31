# Changelog

このファイルは git-cliff（cliff.toml）が生成する。手で編集しない。

## [0.1.79](https://github.com/koyori-app/task/compare/v0.1.78...v0.1.79) - 2027-01-01

CLI と MCP でタスク・コメントのメンバー限定公開を設定できるようにし、共同編集、CLI の通信、ジョブの再試行と停止、管理者による認証リセットの不具合を修正する

### 機能追加

- CLI と MCP でメンバーのみのタスク・コメントを作り、切り替えられるようにする ([TASK-929](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-929)) ([#1656](https://github.com/koyori-app/task/pull/1656))

### 修正

- **backend**: ラベルの画像 URL を検証し、カスタムフィールドの選択肢に件数と長さの上限を設ける ([TASK-872](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-872)) ([#1570](https://github.com/koyori-app/task/pull/1570))
- **backend**: 管理者のリセットメールのリンクを正しいページにし、2FA の強制リセットを 1 つのトランザクションで行う ([TASK-853](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-853))（[TASK-887](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-887) を解決） ([#1576](https://github.com/koyori-app/task/pull/1576))
- **e2e**: 手元の E2E が開発用 DB の表を消さないよう、行き先を E2E 専用の設定だけから決める ([TASK-943](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-943)) ([#1654](https://github.com/koyori-app/task/pull/1654))
- ジョブの panic で上限を超えて走り直さず、管理画面を開いたままでも停止できるようにする ([TASK-945](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-945))（[TASK-946](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-946) を解決） ([#1659](https://github.com/koyori-app/task/pull/1659))
- CLI の通信に時間の上限を入れ、review submit で知らないキーを断る ([TASK-941](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-941))（[TASK-942](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-942) を解決） ([#1658](https://github.com/koyori-app/task/pull/1658))
- 共同編集で、要素を写す分割と選択範囲の端でも同時の変更を失わないようにする ([TASK-934](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-934))（[TASK-935](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-935) を解決） ([#1660](https://github.com/koyori-app/task/pull/1660))
- **frontend**: My Tasks の story の偽の応答を口ごとに分け、一覧でない応答で解決の composable が落ちないようにする ([TASK-894](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-894)) ([#1661](https://github.com/koyori-app/task/pull/1661))

### ドキュメント

- **design**: Koyori Hub の設計の記録を追加 ([#1597](https://github.com/koyori-app/task/pull/1597))
## [0.1.78](https://github.com/koyori-app/task/compare/v0.1.77...v0.1.78) - 2026-12-30

プロジェクトの公開読み取りとタスクの作成経路による絞り込みを追加し、セルフホストのログイン先をボタンで選べるようにするとともに、レビュー・進捗の自動化と共同編集・外部 Issue 同期を改善する

### 機能追加

- プロジェクトの公開読み取りとゲストの表示制限・匿名アクセス制限・CLI 匿名モードを追加する ([TASK-339](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-339))（[TASK-345](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-345)、[TASK-346](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-346)、[TASK-347](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-347) を解決） ([#1549](https://github.com/koyori-app/task/pull/1549))
- **review**: 自動の承認と変更要求を本人の設定で ON/OFF できるようにする ([TASK-685](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-685)) ([#1543](https://github.com/koyori-app/task/pull/1543))
- **webhook**: 指摘の通知を再レビュー待ちになったときだけに絞れるようにする ([TASK-821](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-821)) ([#1544](https://github.com/koyori-app/task/pull/1544))
- **tasks**: 完了時に進捗を100%にし再開時に元に戻すプロジェクト設定 ([TASK-686](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-686)) ([#1545](https://github.com/koyori-app/task/pull/1545))
- **破壊的変更** **backend**: 期限切れのテナント招待を掃除し、管理者の一覧をページ送りにする ([TASK-864](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-864)) ([#1557](https://github.com/koyori-app/task/pull/1557))
- **frontend**: ドキュメントの / と @ の候補を Tab で切り替えられるようにする ([TASK-670](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-670)) ([#1594](https://github.com/koyori-app/task/pull/1594))
- **破壊的変更** **auth**: セルフホストの GitLab と Forgejo を表示名のボタンで選べるようにし、URL の入力をなくす ([TASK-926](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-926)) ([#1595](https://github.com/koyori-app/task/pull/1595))
- メンバーのみの切り替えを操作履歴と監査ログに残す ([TASK-936](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-936)) ([#1655](https://github.com/koyori-app/task/pull/1655))
- タスクの作成の経路を記録し、is:automated で絞り込めるようにする ([TASK-930](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-930)) ([#1657](https://github.com/koyori-app/task/pull/1657))

### 修正

- **backend**: タスク一覧と My Tasks の offset が i64 を超えると panic せず 400 を返す ([TASK-861](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-861)) ([#1563](https://github.com/koyori-app/task/pull/1563))
- **backend**: 使用中の選択肢を外すカスタムフィールドの更新を 409 で断ち、画面では表示名だけを変えられるようにする ([TASK-871](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-871)) ([#1560](https://github.com/koyori-app/task/pull/1560))
- **backend**: 状態の変わらない BOT の停止・再開と PAT の取り消しで監査ログを書かない ([TASK-866](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-866)) ([#1567](https://github.com/koyori-app/task/pull/1567))
- **backend**: スプリントの期間を 92 日までにし、バーンダウンの点を 93 点までにする ([TASK-859](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-859)) ([#1569](https://github.com/koyori-app/task/pull/1569))
- **backend**: タスクが 65,535 件を超えるプロジェクトでもメンバーを外せるようにする ([TASK-865](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-865)) ([#1568](https://github.com/koyori-app/task/pull/1568))
- **frontend**: 別のタスクへ移ったら前のタスクのエラーと確認と処理中の表示を残さず、マイルストーンの完了率を集計で出す ([TASK-883](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-883))（[TASK-857](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-857) を解決） ([#1575](https://github.com/koyori-app/task/pull/1575))
- **frontend**: 別のタスクへ移っている間に届いた削除とコメントの失敗を、戻ったときに出す ([TASK-889](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-889)) ([#1579](https://github.com/koyori-app/task/pull/1579))
- **frontend**: タスク詳細の処理中と失敗を宛先ごとに持ち、移った先に出さず、戻ったときに出す ([TASK-891](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-891))（[TASK-890](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-890) を解決） ([#1587](https://github.com/koyori-app/task/pull/1587))
- **test**: メンバーの削除の試験が入れる優先度を、CHECK の許す小文字にする ([TASK-921](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-921)) ([#1593](https://github.com/koyori-app/task/pull/1593))
- **backend**: GitHub の Issue への書き戻しで直らない失敗の要求を下ろす ([TASK-874](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-874)) ([#1562](https://github.com/koyori-app/task/pull/1562))
- **docs**: 型に無い audience を消し、CI で astro check を回す ([TASK-771](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-771)) ([#1556](https://github.com/koyori-app/task/pull/1556))
- **backend**: PR の参照に上限を付け、信頼できる PR だけがタスクを動かすようにする ([TASK-875](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-875)) ([#1571](https://github.com/koyori-app/task/pull/1571))
- **backend**: ジョブの再試行に待ち時間を置き、PR の webhook のホストの失敗を待ってから取り直す ([TASK-880](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-880))（[TASK-881](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-881) を解決） ([#1573](https://github.com/koyori-app/task/pull/1573))
- **backend**: 工数の分数とメモに上限を設け、合計のあふれで 500 になるのを直す ([TASK-860](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-860)) ([#1564](https://github.com/koyori-app/task/pull/1564))
- **frontend**: 共同編集で段落の途中を改行しても、下の人が消した文字が戻らないようにする ([TASK-669](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-669)) ([#1596](https://github.com/koyori-app/task/pull/1596))
- **backend**: 管理者の利用者操作を整合させ、最後の管理者の判定と強制削除を安全にする ([TASK-845](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-845)) ([#1558](https://github.com/koyori-app/task/pull/1558))
- **backend**: 入力の長さ・件数の上限をそろえる ([TASK-847](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-847)) ([#1559](https://github.com/koyori-app/task/pull/1559))
- **backend**: Webhook 署名と外部連携の安全性を強化し、選択トークンの共通化と ALLOW_ORIGIN の検証を行う ([TASK-848](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-848)) ([#1561](https://github.com/koyori-app/task/pull/1561))
- 共同編集で 1 MiB を超えた文書の保存をクォータの超過と分けて表示し、保存と改名の取りこぼしを直す ([TASK-876](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-876)) ([#1577](https://github.com/koyori-app/task/pull/1577))
- 共同編集中のセッション切れを削除と出さず、サインインし直した後に入力を送り切る ([TASK-882](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-882))（[TASK-885](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-885) を解決） ([#1582](https://github.com/koyori-app/task/pull/1582))
- タスクの全文検索の検索語と名前・説明・ゴールに長さの上限を設ける ([TASK-852](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-852))（[TASK-856](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-856) を解決） ([#1578](https://github.com/koyori-app/task/pull/1578))
- **collab**: 共同編集の更新の応答が返らなくても、時間切れで同じ要求 ID のまま送り直す ([TASK-886](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-886)) ([#1583](https://github.com/koyori-app/task/pull/1583))
- Issue へ書き戻せなかったことを画面に出して再試行でき、開閉・題だけの変更でメンションを失わない ([TASK-879](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-879))（[TASK-884](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-884) を解決） ([#1580](https://github.com/koyori-app/task/pull/1580))
- **frontend**: 先頭に字下げのある説明文を、変えずに保存しても書き換えない ([TASK-893](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-893)) ([#1585](https://github.com/koyori-app/task/pull/1585))
- **backend**: 再レビュー待ちの Webhook で help_wanted の指摘も未対応に数える ([TASK-940](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-940)) ([#1650](https://github.com/koyori-app/task/pull/1650))
- **frontend**: 配布イメージのブラウザー側の Sentry に release とソースマップを付ける ([TASK-944](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-944)) ([#1652](https://github.com/koyori-app/task/pull/1652))
- **frontend**: 公開タスクの画面で外部リンクの確認を出し、favicon を出さず、活動を文で出す ([TASK-937](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-937)) ([#1653](https://github.com/koyori-app/task/pull/1653))
- **frontend**: 連携先から「戻る」で戻ったときに本人確認のダイアログが固まらないようにする ([TASK-933](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-933)) ([#1651](https://github.com/koyori-app/task/pull/1651))

### 性能

- **backend**: レビュー済みの PR の一覧で総評の列を読まない ([TASK-869](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-869)) ([#1566](https://github.com/koyori-app/task/pull/1566))
## [0.1.77](https://github.com/koyori-app/task/compare/v0.1.76...v0.1.77) - 2026-12-26

レビュー指摘に助けを求める状態を追加し、PDF プレビューと共同編集を改善するとともに、Webhook 配信、Drive の共有、通知メールの不具合を修正する

### 機能追加

- **reviews**: レビュー指摘に助けを求める状態 help_wanted を足す ([TASK-854](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-854)) ([#1581](https://github.com/koyori-app/task/pull/1581))

### 修正

- **frontend**: 添付の PDF の preview を、隔離した iframe の pdf.js で描く ([TASK-868](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-868)) ([#1546](https://github.com/koyori-app/task/pull/1546))
- **frontend**: /sw.js の応答を包み直さずに header を足す ([TASK-870](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-870)) ([#1547](https://github.com/koyori-app/task/pull/1547))
- **backend**: 停止中の利用者へ通知メールを送らない ([TASK-855](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-855)) ([#1551](https://github.com/koyori-app/task/pull/1551))
- **backend**: Drive の本体の配信のヘッダーとファイル名の検めを直す ([TASK-846](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-846)) ([#1548](https://github.com/koyori-app/task/pull/1548))
- **backend**: 共有を持ち込む・持ち出すフォルダの移動で、プロジェクトのファイルが漏れないようにする ([TASK-867](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-867)) ([#1550](https://github.com/koyori-app/task/pull/1550))
- **backend**: SSE に利用者ごとの同時接続の上限を設け、Redis の購読を process で共有する ([TASK-863](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-863)) ([#1552](https://github.com/koyori-app/task/pull/1552))
- **backend**: Webhook の配信は、送る間に行ロックもトランザクションも持たない ([TASK-783](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-783)) ([#1553](https://github.com/koyori-app/task/pull/1553))
- **backend**: 共同編集の更新を、本文に書き出せない大きな文書でも上限で畳む ([TASK-862](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-862)) ([#1555](https://github.com/koyori-app/task/pull/1555))
- **scripts**: verify.sh を bash 3.2 でも最後まで回し、2FA のテストの待ち方を直す ([TASK-877](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-877))（[TASK-878](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-878) を解決） ([#1572](https://github.com/koyori-app/task/pull/1572))
- **backend**: 予定・My Tasks・スプリント詳細・ダッシュボードで説明文を読まず、版の削除の監査ログにテナントを残す ([TASK-888](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-888))（[TASK-772](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-772) を解決） ([#1574](https://github.com/koyori-app/task/pull/1574))
- **backend**: 終わったジョブの行を定期的に消し、古い enum の列に CHECK 制約を入れる ([TASK-849](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-849)) ([#1584](https://github.com/koyori-app/task/pull/1584))
- **frontend**: 添付の PDF の viewer で、見えている頁と前後だけを描き、頁ごとの失敗をその頁に留める ([TASK-873](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-873)) ([#1554](https://github.com/koyori-app/task/pull/1554))
- **test**: 同時の更新の試験の待ちの上限に、CI の負荷に耐える余裕を持たせる ([TASK-906](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-906)) ([#1590](https://github.com/koyori-app/task/pull/1590))
## [0.1.76](https://github.com/koyori-app/task/compare/v0.1.75...v0.1.76) - 2026-12-24

画面の組みを新しいデザインに合わせて更新し、MCP の update_task で担当者を足し外しできるようにするとともに、認証・ログインまわりの抜けと API のエラー応答・Webhook・監査ログの不具合を直す

### 機能追加

- **mcp**: update_task で既存タスクの担当者を足し外しできるようにする ([TASK-818](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-818)) ([#1525](https://github.com/koyori-app/task/pull/1525))
- MCP の親タスク変更・CLI 設定の原子的保存・担当者のまとめ引き・My Tasks の表示共通化 ([TASK-850](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-850))（[TASK-851](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-851) を解決） ([#1539](https://github.com/koyori-app/task/pull/1539))
- **frontend**: 新しいデザインに合わせて画面の組みを更新する ([#1540](https://github.com/koyori-app/task/pull/1540))

### 修正

- **backend**: Webhook の受信記録を 30 日で掃除する ([TASK-427](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-427)) ([#1527](https://github.com/koyori-app/task/pull/1527))
- **backend**: Device Token で連携解除と初回パスワード設定を呼んだときに 403 を返す ([TASK-425](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-425)) ([#1528](https://github.com/koyori-app/task/pull/1528))
- **backend**: 一意制約違反の 409 への変換を SQLSTATE で判定する ([TASK-790](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-790)) ([#1529](https://github.com/koyori-app/task/pull/1529))
- **github**: GitHub App が未設定のときに 503 feature-disabled を返す ([TASK-30](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-30)) ([#1530](https://github.com/koyori-app/task/pull/1530))
- **backend**: review.finding_changed の Webhook の actor をほかのイベントと同じオブジェクトにする ([TASK-426](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-426)) ([#1532](https://github.com/koyori-app/task/pull/1532))
- **backend**: 監査ログの action 絞り込みで % と _ を字義どおりに扱う ([TASK-773](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-773)) ([#1533](https://github.com/koyori-app/task/pull/1533))
- **backend**: 本文が変わらないコメントの編集で編集済みにしない ([TASK-817](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-817)) ([#1534](https://github.com/koyori-app/task/pull/1534))
- **backend**: タスク作成の担当者で空の role を 400 にし、重複は最初の指定を採用する ([TASK-815](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-815)) ([#1531](https://github.com/koyori-app/task/pull/1531))
- **backend**: 認証・ログインまわりの抜けを直す ([TASK-844](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-844)) ([#1538](https://github.com/koyori-app/task/pull/1538))

### リファクタリング

- **backend**: handler から DB を直接操作できないようにする ([TASK-828](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-828)) ([#1535](https://github.com/koyori-app/task/pull/1535))
## [0.1.75](https://github.com/koyori-app/task/compare/v0.1.74...v0.1.75) - 2026-12-22

ラベル操作が重なったときのデッドロックと競合を修正し、GitHub App 連携の失敗の伝え方と API のエラー応答を整えるとともに、MCP の既定の許可リストに Hermes Agent を足す

### 修正

- **backend**: 入力を読めない要求の応答を ServerError の JSON に揃える ([TASK-799](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-799))（[TASK-805](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-805) を解決） ([#1515](https://github.com/koyori-app/task/pull/1515))
- **backend**: GitHub App のインストールから戻ったときの失敗を設定画面へ理由付きで戻す ([TASK-800](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-800))（[TASK-804](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-804) を解決） ([#1516](https://github.com/koyori-app/task/pull/1516))
- **backend**: 通知設定の初回保存とラベルのインポートが同時に走っても 409 にしない ([TASK-801](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-801)) ([#1517](https://github.com/koyori-app/task/pull/1517))
- **backend**: 上書きのラベルのインポートと名前の変更が重なってもデッドロックしない ([TASK-806](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-806)) ([#1519](https://github.com/koyori-app/task/pull/1519))
- **backend**: タスクのラベルの置き換えと削除が重なってもデッドロックしない ([TASK-807](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-807))（[TASK-808](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-808) を解決） ([#1520](https://github.com/koyori-app/task/pull/1520))
- **frontend**: GitHub 連携後に古いインストール失敗のエラーを出さない ([TASK-118](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-118)) ([#1524](https://github.com/koyori-app/task/pull/1524))
- DCR を受けない登録の口と .well-known の無い文書に JSON の 404 を返す ([TASK-831](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-831)) ([#1537](https://github.com/koyori-app/task/pull/1537))
- **backend**: MCP の既定の許可リストに Hermes Agent を足す ([TASK-830](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-830)) ([#1536](https://github.com/koyori-app/task/pull/1536))

### ドキュメント

- **backend**: パスの変数を OpenAPI に path の引数として宣言する ([TASK-770](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-770)) ([#1518](https://github.com/koyori-app/task/pull/1518))
## [0.1.74](https://github.com/koyori-app/task/compare/v0.1.73...v0.1.74) - 2026-12-20

タスク更新が同時に走るときの競合を修正し、外部 Issue への書き戻しの重複を減らすとともに、履歴・通知の処理と API のエラー応答の記載を整える

### 修正

- **backend**: ステータスの分類の変更と削除で変わった完了を Issue に書き戻す ([TASK-774](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-774)) ([#1487](https://github.com/koyori-app/task/pull/1487))
- **backend**: レビューの指摘の繰り延べで作る・畳む・開き直すタスクに履歴・Webhook・通知を残す ([TASK-775](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-775)) ([#1488](https://github.com/koyori-app/task/pull/1488))
- **frontend**: アーカイブの解除と GitLab の Issue の履歴を正しく表示する ([TASK-776](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-776)) ([#1489](https://github.com/koyori-app/task/pull/1489))
- **backend**: 状態の変わらないアーカイブで履歴を増やさない ([TASK-777](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-777)) ([#1490](https://github.com/koyori-app/task/pull/1490))
- **backend**: 削除済みのコメントを編集できないようにする ([TASK-778](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-778)) ([#1491](https://github.com/koyori-app/task/pull/1491))
- **backend**: 削除と重なった返信が削除済みのコメントに付かないようにする ([TASK-779](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-779)) ([#1492](https://github.com/koyori-app/task/pull/1492))
- **backend**: タスクの移動と分類の変更が重なっても完了の時刻がステータスと食い違わないようにする ([TASK-780](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-780)) ([#1493](https://github.com/koyori-app/task/pull/1493))
- **backend**: スプリントの完了・割り当て・削除でタスクを ID 順にロックする ([TASK-781](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-781)) ([#1495](https://github.com/koyori-app/task/pull/1495))
- **backend**: マイルストーンと種別の削除をタスクの更新と重ねてもデッドロックしないようにする ([TASK-782](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-782)) ([#1496](https://github.com/koyori-app/task/pull/1496))
- **backend**: プロジェクトとテナントの削除が、重なったタスクの保存とデッドロックしないようにする ([TASK-784](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-784)) ([#1497](https://github.com/koyori-app/task/pull/1497))
- **backend**: 削除済みのタスクが残るステータスを消せるようにする ([TASK-785](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-785)) ([#1498](https://github.com/koyori-app/task/pull/1498))
- **backend**: PR のマージの通知が結ぶタスクを決まった順で選ぶ ([TASK-786](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-786)) ([#1499](https://github.com/koyori-app/task/pull/1499))
- **backend**: ステータスの分類の変更と連携の解除・付け替えが Issue のリンク行でデッドロックしないようにする ([TASK-788](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-788)) ([#1502](https://github.com/koyori-app/task/pull/1502))
- **backend**: 既定のステータスが完了の区分なら、開き直しで担当者の完了を消さない ([TASK-791](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-791)) ([#1504](https://github.com/koyori-app/task/pull/1504))
- **backend**: 親を変える更新の直列化の失敗とデッドロックをやり直し、使い切ったら 409 にする ([TASK-793](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-793)) ([#1507](https://github.com/koyori-app/task/pull/1507))
- **backend**: 逆向きのブロック関係の同時追加を 500 ではなく 409 にする ([TASK-796](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-796)) ([#1511](https://github.com/koyori-app/task/pull/1511))
- **backend**: 書き戻しのスイープが同じ要求のジョブを 5 分ごとに積み増さないようにする ([TASK-797](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-797))（[TASK-803](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-803) を解決） ([#1513](https://github.com/koyori-app/task/pull/1513))

### 性能

- **backend**: ステータスの分類の変更で Issue への書き戻しのジョブをまとめて登録する ([TASK-789](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-789)) ([#1503](https://github.com/koyori-app/task/pull/1503))
- **backend**: 一括更新・スイープ・PR のマージの効果でも Issue への書き戻しのジョブをまとめて登録する ([TASK-794](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-794)) ([#1508](https://github.com/koyori-app/task/pull/1508))

### リファクタリング

- **backend**: イベントの置き場所を service::events にし、移行前の副作用をテストで固定する ([TASK-714](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-714)) ([#1478](https://github.com/koyori-app/task/pull/1478))
- タスクの履歴の payload を種別ごとに型付けする ([TASK-715](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-715)) ([#1479](https://github.com/koyori-app/task/pull/1479))
- **backend**: タスクの項目・担当者・ラベルの変更をイベント経由にする ([TASK-716](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-716)) ([#1480](https://github.com/koyori-app/task/pull/1480))
- **backend**: タスクの作成・説明文のメンション・関連・版の削除をイベント経由にする ([TASK-716](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-716)) ([#1481](https://github.com/koyori-app/task/pull/1481))
- **backend**: 連携に由来する履歴をイベント経由にする ([TASK-716](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-716)) ([#1482](https://github.com/koyori-app/task/pull/1482))
- **backend**: コメントの履歴・通知・Webhook をイベント経由にする ([TASK-717](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-717)) ([#1483](https://github.com/koyori-app/task/pull/1483))
- **backend**: レビューと PR の通知・Webhook をイベント経由にする ([TASK-718](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-718)) ([#1484](https://github.com/koyori-app/task/pull/1484))
- **backend**: Issue への書き戻しをイベント経由にし、個別の呼び出しを塞ぐ ([TASK-719](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-719)) ([#1485](https://github.com/koyori-app/task/pull/1485))
- 通知の payload を種別ごとに型付けする ([TASK-715](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-715))（[TASK-695](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-695) を解決） ([#1486](https://github.com/koyori-app/task/pull/1486))

### ドキュメント

- **backend**: 409 を返す API の OpenAPI に 409 の応答を宣言する ([TASK-792](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-792)) ([#1505](https://github.com/koyori-app/task/pull/1505))
- **backend**: テナント・プロジェクトの作成・更新とレビューの読み取りの OpenAPI に 400 を宣言する ([TASK-75](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-75)) ([#1509](https://github.com/koyori-app/task/pull/1509))
- **backend**: 一意制約の違反で 409 を返す API の OpenAPI に 409 を宣言する ([TASK-795](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-795)) ([#1510](https://github.com/koyori-app/task/pull/1510))
- **backend**: 入力を検証する API の OpenAPI に 400 を宣言する ([TASK-798](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-798)) ([#1514](https://github.com/koyori-app/task/pull/1514))
## [0.1.73](https://github.com/koyori-app/task/compare/v0.1.72...v0.1.73) - 2026-12-18

テナントの監査ログと管理者アクセスを追加し、GitLab の変更要求と Discord のレビューメンションに対応するとともに、DB のスキーマと Drive の容量設定を整理する

### 機能追加

- **backend**: GitLab の MR に Bot の名義で変更の要求を付けて外す ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1436](https://github.com/koyori-app/task/pull/1436))
- **backend**: レビューの Discord Webhook に通知設定で切り替えられるメンションを含める ([TASK-619](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-619)) ([#1446](https://github.com/koyori-app/task/pull/1446))
- **backend**: テナント Admin の昇格・降格・除名をオーナーだけにする ([TASK-738](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-738)) ([#1469](https://github.com/koyori-app/task/pull/1469))
- セキュリティに関わるテナントの操作に再認証を求め、2FA 強制と PAT の一括失効を Admin に開ける ([TASK-734](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-734))（[TASK-735](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-735) を解決） ([#1470](https://github.com/koyori-app/task/pull/1470))
- テナントの設定の変更と他人の成果物の整理を Admin に開ける ([TASK-731](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-731))（[TASK-732](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-732) を解決） ([#1471](https://github.com/koyori-app/task/pull/1471))
- **frontend**: テナントの 2FA 強制と PAT 一括失効を画面から行えるようにする ([TASK-735](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-735)) ([#1472](https://github.com/koyori-app/task/pull/1472))
- 閉じた共有プロジェクトにテナント Admin が入れるようにする ([TASK-733](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-733)) ([#1473](https://github.com/koyori-app/task/pull/1473))
- **backend**: テナントの管理操作を監査ログに記録する ([TASK-736](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-736)) ([#1475](https://github.com/koyori-app/task/pull/1475))
- テナントの監査ログをオーナーと Admin が画面で読めるようにする ([TASK-737](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-737))（[TASK-730](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-730) を解決） ([#1476](https://github.com/koyori-app/task/pull/1476))

### 修正

- **backend**: アバターの同時更新で 500 を返さないよう利用者の行をロックして読む ([TASK-753](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-753))（[TASK-755](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-755)、[TASK-759](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-759) を解決） ([#1449](https://github.com/koyori-app/task/pull/1449))
- **backend**: 同じリポジトリを連携した他のプロジェクトの変更要求を、承認で上書きしない ([TASK-756](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-756))（[TASK-757](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-757) を解決） ([#1444](https://github.com/koyori-app/task/pull/1444))
- **backend**: 表示用 ID でのタスク取得がコンパイルできないのを直す ([#1468](https://github.com/koyori-app/task/pull/1468))
- **docs**: complete nimbus-docs 0.20 upgrade review and pin Node version ([#1466](https://github.com/koyori-app/task/pull/1466))

### 性能

- scripts/verify.sh の backend・cli の段でビルドの作り直しを減らす ([TASK-760](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-760))（[TASK-672](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-672) を解決） ([#1451](https://github.com/koyori-app/task/pull/1451))
- タスク詳細の表示用 ID の解決を一本にする ([TASK-634](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-634)) ([#1447](https://github.com/koyori-app/task/pull/1447))

### リファクタリング

- **backend**: テナントのオーナーを tenant_members の Owner の行にする ([TASK-702](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-702)) ([#1435](https://github.com/koyori-app/task/pull/1435))
- **backend**: ステータスの bool 5 列を category と既定ステータスの参照に置き換える ([TASK-703](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-703)) ([#1437](https://github.com/koyori-app/task/pull/1437))
- **backend**: 文字列で持っている種別の列を enum にし、値を CHECK で縛る ([TASK-704](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-704)) ([#1438](https://github.com/koyori-app/task/pull/1438))
- **backend**: projects.is_personal を消し、個人プロジェクトを personal_owner_id だけで表す ([TASK-705](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-705)) ([#1439](https://github.com/koyori-app/task/pull/1439))
- **schema**: アイコンとアバターの URL の列を揃え、保存キーとの対応を CHECK で縛る ([TASK-706](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-706)) ([#1440](https://github.com/koyori-app/task/pull/1440))
- **破壊的変更** **schema**: ドライブ容量の列・API・環境変数を bytes に揃える ([TASK-707](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-707)) ([#1441](https://github.com/koyori-app/task/pull/1441))
- **schema**: PAT のプロジェクトの制限を結合表 personal_token_projects にする ([TASK-708](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-708)) ([#1442](https://github.com/koyori-app/task/pull/1442))
- **backend**: 認可の証明 ProjectAccess と ID の newtype を入れ、4 領域のハンドラーを移す ([TASK-694](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-694)) ([#1453](https://github.com/koyori-app/task/pull/1453))
- **backend**: タスク通知とコメントの DB アクセスを service へ移す ([TASK-721](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-721)) ([#1454](https://github.com/koyori-app/task/pull/1454))
- **backend**: タスクのハンドラーの DB アクセスを service へ移す ([TASK-720](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-720)) ([#1455](https://github.com/koyori-app/task/pull/1455))
- **backend**: ステータス・スプリント・作業時間のハンドラーの DB アクセスを service へ移す ([TASK-722](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-722)) ([#1456](https://github.com/koyori-app/task/pull/1456))
- **backend**: 認証のハンドラーの DB アクセスを service へ移す ([TASK-724](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-724)) ([#1457](https://github.com/koyori-app/task/pull/1457))
- **backend**: メンバー管理のハンドラーの DB アクセスを service へ移す ([TASK-723](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-723)) ([#1458](https://github.com/koyori-app/task/pull/1458))
- **backend**: ドライブのハンドラーの DB アクセスを service へ移す ([TASK-725](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-725)) ([#1459](https://github.com/koyori-app/task/pull/1459))
- **backend**: GitHub 連携とレビューのハンドラーの DB アクセスを service へ移す ([TASK-726](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-726)) ([#1460](https://github.com/koyori-app/task/pull/1460))
- **backend**: プロジェクト・マイタスク・予定のハンドラーの DB アクセスを service へ移す ([TASK-727](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-727)) ([#1461](https://github.com/koyori-app/task/pull/1461))
- **backend**: プロジェクトの設定のハンドラーの DB アクセスを service へ移す ([TASK-761](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-761)) ([#1462](https://github.com/koyori-app/task/pull/1462))
- **backend**: 認証の残りのハンドラーの DB アクセスと監査ログの記録を service へ移す ([TASK-762](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-762)) ([#1463](https://github.com/koyori-app/task/pull/1463))
- **backend**: テナントのハンドラーの DB アクセスを service へ移す ([TASK-763](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-763)) ([#1464](https://github.com/koyori-app/task/pull/1464))
- **backend**: そのほかのハンドラーの DB アクセスを service へ移す ([TASK-764](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-764)) ([#1465](https://github.com/koyori-app/task/pull/1465))
- **backend**: ステータス変更の副作用を TaskEvent と dispatch にまとめる ([TASK-695](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-695)) ([#1452](https://github.com/koyori-app/task/pull/1452))

### ドキュメント

- GitLab 連携を立てる手順の頁を足す ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1445](https://github.com/koyori-app/task/pull/1445))
- GitLab 連携の手順の頁を、変更の要求が入った振る舞いに合わせる ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1448](https://github.com/koyori-app/task/pull/1448))
## [0.1.72](https://github.com/koyori-app/task/compare/v0.1.71...v0.1.72) - 2026-12-13

GitLab のリポジトリ連携、Issue 同期、MR のレビュー要約、コード抜粋に対応し、データベースのマイグレーションとリポジトリ・レビュー情報の保存を整理する

### 機能追加

- GitLab の連携の作成と解除、Webhook の登録と受信を足す ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1414](https://github.com/koyori-app/task/pull/1414))
- **backend**: GitLab の Webhook の push と MR を取り込み、改名と移動に追随する ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1416](https://github.com/koyori-app/task/pull/1416))
- **backend**: GitLab の MR の作者を利用者に結び、改名の確認の待ちに上限を置く ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1417](https://github.com/koyori-app/task/pull/1417))
- GitLab の Issue をタスクと同期する ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1418](https://github.com/koyori-app/task/pull/1418))
- **backend**: GitLab の MR にレビュー指摘の要約を note で出す ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1419](https://github.com/koyori-app/task/pull/1419))
- GitLab のパーマリンクをコードの抜粋として出す ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1420](https://github.com/koyori-app/task/pull/1420))
- **backend**: 個人プロジェクトの持ち主とログイン名の一意を DB の部分 UNIQUE で守る ([TASK-699](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-699)) ([#1423](https://github.com/koyori-app/task/pull/1423))

### 修正

- **backend**: GitLab だけの構成でも、タスクの更新で Issue の書き戻しをすぐ積む ([TASK-743](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-743)) ([#1424](https://github.com/koyori-app/task/pull/1424))
- **backend**: GitLab の MR を手で紐付けた時に、壊れた URL にしない ([TASK-747](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-747)) ([#1425](https://github.com/koyori-app/task/pull/1425))
- **backend**: Forgejo と GitLab の改名で、改名の前のラウンドと PR の行も新しい名前へ移す ([TASK-744](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-744)) ([#1426](https://github.com/koyori-app/task/pull/1426))
- GitLab の連携を解除しても Webhook が残らないようにする ([TASK-745](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-745)) ([#1427](https://github.com/koyori-app/task/pull/1427))
- **cli**: GitLab の作業木でも origin から連携のリポジトリを決める ([TASK-750](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-750)) ([#1430](https://github.com/koyori-app/task/pull/1430))
- **frontend**: Webhook の記録に失敗しても、解除の応答から残った Webhook を案内する ([TASK-745](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-745)) ([#1434](https://github.com/koyori-app/task/pull/1434))

### 性能

- 問い合わせと読み込みの無駄を減らし、CI と build の重複を省く ([TASK-623](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-623)〜638、[TASK-739](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-739))（[TASK-624](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-624)、[TASK-625](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-625)、[TASK-626](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-626)、[TASK-627](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-627)、[TASK-628](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-628)、[TASK-629](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-629)、[TASK-630](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-630)、[TASK-631](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-631)、[TASK-632](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-632)、[TASK-633](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-633)、[TASK-635](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-635)、[TASK-636](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-636)、[TASK-637](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-637)、[TASK-638](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-638) を解決） ([#1415](https://github.com/koyori-app/task/pull/1415))

### リファクタリング

- **backend**: 起動時とテストの sync() をやめ、スキーマをマイグレーションだけで作る ([TASK-697](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-697)) ([#1421](https://github.com/koyori-app/task/pull/1421))
- **backend**: マイグレーション 54 本を初期スキーマ 1 本に畳む ([TASK-698](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-698)) ([#1422](https://github.com/koyori-app/task/pull/1422))
- **backend**: forge_repositories 表を作り、forge 系の表のリポジトリ列を FK に置き換える ([TASK-700](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-700)) ([#1431](https://github.com/koyori-app/task/pull/1431))
- **backend**: reviews を forge_pull_requests に FK でつなぎ、PR 情報の二重持ちをやめる ([TASK-701](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-701)) ([#1432](https://github.com/koyori-app/task/pull/1432))

### ドキュメント

- forge を並べた説明に GitLab を足す ([TASK-748](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-748)) ([#1428](https://github.com/koyori-app/task/pull/1428))
## [0.1.71](https://github.com/koyori-app/task/compare/v0.1.70...v0.1.71) - 2026-12-10

Forgejo の認証・リポジトリ連携・Issue 同期・PR レビュー・コード抜粋に対応し、GitLab 連携の設定基盤を追加するとともに、GitHub のコミット SHA-256 に対応して検証 CI を Forgejo Actions に移す

### 機能追加

- **forgejo**: Forgejo の OAuth・リポジトリ連携・Webhook を足す ([TASK-667](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-667)) ([#1400](https://github.com/koyori-app/task/pull/1400))
- Forgejo の Issue の取り込みと同期を足す ([TASK-667](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-667)) ([#1401](https://github.com/koyori-app/task/pull/1401))
- Forgejo の PR に要約コメントと本人名義の承認・変更要求を出す ([TASK-667](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-667)) ([#1402](https://github.com/koyori-app/task/pull/1402))
- Forgejo のパーマリンクをコードの抜粋として出す ([TASK-667](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-667)) ([#1403](https://github.com/koyori-app/task/pull/1403))
- **github**: GitHub の経路でも commit SHA を 64 桁で受ける ([TASK-129](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-129)) ([#1410](https://github.com/koyori-app/task/pull/1410))
- **backend**: GitLab 連携の保存形と設定を足す ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1408](https://github.com/koyori-app/task/pull/1408))

### リファクタリング

- **backend**: owner の検めをホストごとに分け、最後の / で分ける ([TASK-211](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-211)) ([#1406](https://github.com/koyori-app/task/pull/1406))
## [0.1.70](https://github.com/koyori-app/task/compare/v0.1.69...v0.1.70) - 2026-12-09

タスク説明の変更履歴と版の復元・削除、Web 通知の一覧と既読操作、開発者モードでの ID コピーを追加し、テーブルのタスク詳細をオーバーレイに変更するとともに、レビュー履歴をホスト別に分けて SHA-256 に対応する

### 機能追加

- **review**: commit の SHA を 64 桁（SHA-256）でも受ける ([TASK-129](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-129)) ([#1397](https://github.com/koyori-app/task/pull/1397))
- **frontend**: Web の通知一覧と既読の操作を足す ([TASK-620](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-620)) ([#1371](https://github.com/koyori-app/task/pull/1371))
- **frontend**: テーブル表示のタスク詳細を分割ペインからオーバーレイに替える ([TASK-583](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-583)) ([#1372](https://github.com/koyori-app/task/pull/1372))
- 開発者モードを足し、右クリックで ID をコピーできるようにする ([TASK-639](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-639)) ([#1374](https://github.com/koyori-app/task/pull/1374))
- タスクの説明欄に変更履歴と版の復元・削除を足す ([TASK-587](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-587)) ([#1373](https://github.com/koyori-app/task/pull/1373))
- **review**: レビュー履歴をホストごとに分ける ([TASK-667](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-667)) ([#1399](https://github.com/koyori-app/task/pull/1399))

### リファクタリング

- **backend**: github_integrations を forge_integrations に統合する ([TASK-667](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-667)) ([#1398](https://github.com/koyori-app/task/pull/1398))
## [0.1.69](https://github.com/koyori-app/task/compare/v0.1.68...v0.1.69) - 2026-12-07

文書で Mermaid 図の表示切り替え、リンクの確認、表の選択と Markdown でのコピーに対応し、共同編集の操作と認可・通知・タスク一覧の取得を改善する

### 機能追加

- **frontend**: ドキュメントの表を Ctrl+A で選べるようにし、コピーを Markdown にする ([TASK-663](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-663)) ([#1369](https://github.com/koyori-app/task/pull/1369))
- **frontend**: 文書のリンクを開けるようにし、外部のサイトへ移る前に確認を出す ([TASK-664](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-664)) ([#1370](https://github.com/koyori-app/task/pull/1370))
- **frontend**: ドキュメントの Mermaid のコードブロックで図を隠せるようにする ([TASK-661](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-661)) ([#1368](https://github.com/koyori-app/task/pull/1368))

### 修正

- **frontend**: 他の人の入力でスラッシュのメニューの選択が戻るのと、マウスの位置を送りすぎるのを直す ([TASK-660](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-660)) ([#1367](https://github.com/koyori-app/task/pull/1367))

### 性能

- 認可・通知・タスク一覧の重複クエリと二重取得を減らす ([TASK-642](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-642))（[TASK-643](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-643)、[TASK-644](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-644)、[TASK-645](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-645)、[TASK-646](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-646)、[TASK-647](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-647)、[TASK-648](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-648)、[TASK-649](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-649)、[TASK-650](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-650)、[TASK-651](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-651)、[TASK-652](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-652)、[TASK-653](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-653)、[TASK-654](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-654)、[TASK-655](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-655)、[TASK-656](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-656)、[TASK-657](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-657) を解決） ([#1365](https://github.com/koyori-app/task/pull/1365))
## [0.1.68](https://github.com/koyori-app/task/compare/v0.1.67...v0.1.68) - 2026-12-07

中継で ETag が書き換わると共同編集の初期化が繰り返し 409 を返す問題を修正

### 修正

- 共同編集の初期化が中継で書き換えた ETag で 409 を返し続けるのを直す ([TASK-597](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-597)) ([#1366](https://github.com/koyori-app/task/pull/1366))
## [0.1.67](https://github.com/koyori-app/task/compare/v0.1.66...v0.1.67) - 2026-12-06

ドキュメントを複数人でリアルタイムに共同編集できるようにする

### 機能追加

- ドキュメントを Outline のように共同編集できるようにする ([TASK-597](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-597)) ([#1364](https://github.com/koyori-app/task/pull/1364))
## [0.1.65](https://github.com/koyori-app/task/compare/v0.1.64...v0.1.65) - 2026-12-05

Task CLI の接続設定を URL 単位に整理し、タスク詳細のスクロールと、接続元 IP の判定および二段階認証の処理を修正

### 機能追加

- **cli**: プロファイルを廃止し、hosts.<api_url> と .koyori-task.yaml で接続設定を単純化 ([TASK-640](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-640)) ([#1359](https://github.com/koyori-app/task/pull/1359))

### 修正

- **backend**: TOTP の設定の競合と半認証のセッションの扱いを直す ([TASK-521](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-521)) ([#1361](https://github.com/koyori-app/task/pull/1361))
- **security**: 接続元の IP を信用するプロキシの段数で決める ([TASK-418](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-418)) ([#1362](https://github.com/koyori-app/task/pull/1362))
- **frontend**: タスク詳細のオーバーレイで dialog ごとスクロールするのを直す ([TASK-615](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-615)) ([#1357](https://github.com/koyori-app/task/pull/1357))
## [0.1.64](https://github.com/koyori-app/task/compare/v0.1.63...v0.1.64) - 2026-12-05

Discord アカウント連携とプロジェクトアイコンの画像アップロードを追加し、CLI・MCP でタスクの依存関係を編集できるようにするとともに、パスワード保護、スプリントの一意性、テナント切り替えとモバイルの表示を改善

### 機能追加

- プロジェクトのアイコンに画像をアップロードできるようにする ([TASK-613](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-613)) ([#1350](https://github.com/koyori-app/task/pull/1350))
- CLI と MCP からタスクの依存関係を読み書きできるようにする ([TASK-616](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-616)) ([#1351](https://github.com/koyori-app/task/pull/1351))
- Discord アカウントを利用者に連携できるようにする ([TASK-618](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-618)) ([#1353](https://github.com/koyori-app/task/pull/1353))

### 修正

- テナントを削除したらサイドバーから外して別のテナントへ移る ([TASK-617](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-617)) ([#1352](https://github.com/koyori-app/task/pull/1352))
- **frontend**: スマホでサイドバーを開くとテナントのツールチップが出たままになるのを直す ([TASK-608](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-608)) ([#1354](https://github.com/koyori-app/task/pull/1354))
- **backend**: パスワードリセットの同じトークンで確定する更新を 1 件にする ([TASK-417](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-417)) ([#1356](https://github.com/koyori-app/task/pull/1356))
- **backend**: 有効なスプリントの一意性をプロジェクト行のロックで守る ([TASK-415](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-415)) ([#1358](https://github.com/koyori-app/task/pull/1358))
- **backend**: パスワードを確かめる入口に試行回数の制限を足す ([TASK-553](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-553)) ([#1360](https://github.com/koyori-app/task/pull/1360))
## [0.1.63](https://github.com/koyori-app/task/compare/v0.1.62...v0.1.63) - 2026-12-02

PR のドラフト状態に応じたタスクの状態更新を追加し、テナント切り替え時の再読み込みとちらつきを解消

### 機能追加

- PRのドラフト状態に応じてタスクを作業中・レビュー待ちへ移す ([TASK-611](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-611)) ([#1349](https://github.com/koyori-app/task/pull/1349))

### 修正

- **frontend**: テナント切り替え時の再読み込みとちらつきを解消 ([TASK-612](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-612)) ([#1348](https://github.com/koyori-app/task/pull/1348))
## [0.1.62](https://github.com/koyori-app/task/compare/v0.1.61...v0.1.62) - 2026-12-01

テナントのアイコンに画像をアップロードできるようにし、ブロック関係でのタスクの絞り込みと一覧の印、タスク作成時に自分を担当者にする環境設定、CLI の task init による接続設定と .koyori-task.yaml の作成を追加して、自分の完了を取り消した後の状態を見分けやすくした

### 機能追加

- **cli**: task init で接続設定と .koyori-task.yaml を作る ([TASK-371](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-371)) ([#1305](https://github.com/koyori-app/task/pull/1305))
- **frontend**: タスク作成時に自分を担当者にする環境設定を足す ([TASK-589](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-589)) ([#1311](https://github.com/koyori-app/task/pull/1311))
- **tasks**: ブロック関係で絞り込み、一覧に印を出す ([TASK-610](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-610)) ([#1347](https://github.com/koyori-app/task/pull/1347))
- **tenant**: テナントのアイコンに画像をアップロードできるようにする ([TASK-600](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-600)) ([#1316](https://github.com/koyori-app/task/pull/1316))

### 修正

- **frontend**: 自分の完了を取り消した後の状態を見分けやすくする ([TASK-598](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-598)) ([#1315](https://github.com/koyori-app/task/pull/1315))
## [0.1.61](https://github.com/koyori-app/task/compare/v0.1.60...v0.1.61) - 2026-11-30

テナントへの招待を画面上で確認・承諾・辞退できるようにし、全テナントを横断してレビューのある PR を取得する API・CLI・MCP を追加し、タスク作成時にラベルの画像や絵文字を表示して、閉じたダイアログが残っていても T でタスクを作れるよう修正した

### 機能追加

- **frontend**: タスク作成時にラベルの画像や絵文字を表示する ([TASK-606](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-606)) ([#1310](https://github.com/koyori-app/task/pull/1310))
- **backend**: 全テナントを横断してレビューのある PR を取得する API・CLI・MCP を足す ([TASK-604](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-604)) ([#1312](https://github.com/koyori-app/task/pull/1312))
- テナントへの招待を画面上で確認・承諾・辞退できるようにする ([TASK-594](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-594)) ([#1313](https://github.com/koyori-app/task/pull/1313))

### 修正

- **frontend**: 閉じたダイアログが残っていても T でタスクを作れるようにする ([TASK-605](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-605)) ([#1309](https://github.com/koyori-app/task/pull/1309))
## [0.1.60](https://github.com/koyori-app/task/compare/v0.1.59...v0.1.60) - 2026-11-29

ヘッダーを廃止してテナント切り替えを左端のレールに・ユーザーをサイドバー下端に移し、テナントとプロジェクトのアイコン設定を新しい IconPicker に置き換えてサインイン画面の OAuth 不具合を修正し、CLI に名前付きプロファイルによる接続先切り替えと .koyori-task.yaml からの --project 既定値読み込みを追加した

### 機能追加

- **cli**: リポジトリの .koyori-task.yaml から --project の既定値を引く ([TASK-369](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-369)) ([#1302](https://github.com/koyori-app/task/pull/1302))
- **frontend**: テナントとプロジェクトのアイコン設定を新しい IconPicker に置き換える ([TASK-599](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-599)) ([#1301](https://github.com/koyori-app/task/pull/1301))
- **cli**: 名前付きプロファイルで接続先を切り替える ([TASK-370](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-370)) ([#1304](https://github.com/koyori-app/task/pull/1304))
- **frontend**: ヘッダーを廃止し、テナント切り替えを左端のレールに、ユーザーをサイドバー下端に移す ([TASK-601](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-601)) ([#1307](https://github.com/koyori-app/task/pull/1307))

### 修正

- **frontend**: ログイン中にサインイン画面の OAuth で reauth-required になるのを直す ([TASK-602](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-602)) ([#1303](https://github.com/koyori-app/task/pull/1303))
## [0.1.59](https://github.com/koyori-app/task/compare/v0.1.58...v0.1.59) - 2026-11-27

未解決のレビュー指摘の題・本文・位置を編集できるようにし、タスク作成の日付入力とガントの期間がないタスク一覧のスクロールを改善し、GitHub 連携をプロジェクトとテナントの管理者にも許可して権限に応じたボタン制御を修正した

### 機能追加

- **frontend**: タスク作成の日付パネルで開始予定日を選んだら期限→最終期限の行へ進める ([TASK-588](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-588)) ([#1296](https://github.com/koyori-app/task/pull/1296))
- **review**: 出した指摘の題・本文・位置を open の間に直せるようにする ([TASK-577](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-577)) ([#1299](https://github.com/koyori-app/task/pull/1299))

### 修正

- GitHub 連携をプロジェクトとテナントの Admin にも許し、権限の無い人のボタンを止める ([TASK-595](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-595)) ([#1298](https://github.com/koyori-app/task/pull/1298))
- **frontend**: ガントの期間の無いタスクの一覧を巻けるようにする ([TASK-557](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-557)) ([#1249](https://github.com/koyori-app/task/pull/1249))
- **frontend**: [#1295](https://github.com/koyori-app/task/issues/1295) の後に VRT で落ちる物語を直す ([#1300](https://github.com/koyori-app/task/pull/1300))
## [0.1.58](https://github.com/koyori-app/task/compare/v0.1.57...v0.1.58) - 2026-11-26

タスク詳細をリデザインして実装の PR と言及だけの PR を分け、ラベルに色の代わりに絵文字を選べるようにし、他のテナントで連携済みの GitHub インストールを別のテナントから連携できるようにした

### 機能追加

- ラベルに色の代わりに絵文字を選べるようにする ([TASK-559](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-559)) ([#1294](https://github.com/koyori-app/task/pull/1294))
- タスク詳細をリデザインし、実装の PR と言及だけの PR を分ける ([TASK-591](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-591))（[TASK-525](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-525)、[TASK-590](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-590) を解決） ([#1295](https://github.com/koyori-app/task/pull/1295))

### 修正

- **github**: 他のテナントで連携済みの GitHub インストールを別のテナントから連携できるようにする ([TASK-593](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-593)) ([#1297](https://github.com/koyori-app/task/pull/1297))
## [0.1.57](https://github.com/koyori-app/task/compare/v0.1.56...v0.1.57) - 2026-11-25

レビュー画面を PR の一覧と詳細の 2 画面に作り直し、タスク作成ダイアログで続けて作成できテナント内のどのページからも T で作れるようにし、MCP に仕様書の検索と取得のツールを足し、検索欄で値の候補を続けて複数選べるようにした

### 機能追加

- **mcp**: 仕様書の検索と取得のツールを足す ([TASK-570](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-570)) ([#1238](https://github.com/koyori-app/task/pull/1238))
- **frontend**: レビュー画面を PR の一覧と PR の詳細の 2 画面に作り直す ([TASK-585](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-585)) ([#1251](https://github.com/koyori-app/task/pull/1251))
- **frontend**: タスク作成ダイアログで続けて作成でき、テナント内のどのページからも T で作れるようにする ([TASK-548](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-548))（[TASK-582](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-582) を解決） ([#1293](https://github.com/koyori-app/task/pull/1293))

### 修正

- **frontend**: 検索欄で値の候補を選んでも確定せず、続けて複数の値を選べるようにする ([TASK-584](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-584)) ([#1292](https://github.com/koyori-app/task/pull/1292))
## [0.1.56](https://github.com/koyori-app/task/compare/v0.1.55...v0.1.56) - 2026-11-24

ガントを横スクロールとスワイプで送れるようにし、Drive の Markdown 本文をプロジェクト内で検索できるようにし、MCP に CLI の残りの操作とレビュー系のツールを足して名前での指定を受けるようにし、コメントと新規タスクを Ctrl+Enter で送れるようにし、細かいデザインの不具合と OAuth の同意の応答を直した

### 機能追加

- **mcp**: ラベル・担当者などを名前で受ける ([TASK-562](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-562)) ([#1233](https://github.com/koyori-app/task/pull/1233))
- **mcp**: レビュー系のツールを MCP に足す ([TASK-560](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-560)) ([#1234](https://github.com/koyori-app/task/pull/1234))
- **frontend**: コメントと新規タスクを Ctrl+Enter で送信する ([TASK-154](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-154)) ([#1235](https://github.com/koyori-app/task/pull/1235))
- **mcp**: CLI の残りの操作を MCP のツールに足す ([TASK-561](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-561)) ([#1236](https://github.com/koyori-app/task/pull/1236))
- **drive**: Markdown の本文を節ごとに索引し、プロジェクト内で本文検索できるようにする ([TASK-569](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-569)) ([#1237](https://github.com/koyori-app/task/pull/1237))
- **frontend**: ガントを横のスクロールとスワイプで 1 日ずつ送る ([TASK-567](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-567)) ([#1230](https://github.com/koyori-app/task/pull/1230))

### 修正

- **frontend**: ガントの頁の説明文を消す ([TASK-581](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-581)) ([#1246](https://github.com/koyori-app/task/pull/1246))
- **backend**: OAuth の同意の応答の scopes を OrUnknown で包む ([TASK-563](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-563)) ([#1247](https://github.com/koyori-app/task/pull/1247))
- **backend**: Cargo.lock の依存参照を実在する syn 3.0.10 と rand 0.10.4 に直す ([#1290](https://github.com/koyori-app/task/pull/1290))
- **frontend**: タスク詳細の説明欄からクリアボタンを消す ([TASK-580](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-580)) ([#1239](https://github.com/koyori-app/task/pull/1239))
- **frontend**: 細かいデザインの不具合をまとめて直す（説明文・列の揃い・優先度の色・期限の検証・スマホの当たり判定など）（[TASK-389](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-389)、[TASK-391](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-391)、[TASK-395](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-395)、[TASK-524](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-524)、[TASK-532](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-532)、[TASK-555](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-555)、[TASK-558](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-558)、[TASK-574](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-574) を解決） ([#1242](https://github.com/koyori-app/task/pull/1242))
## [0.1.55](https://github.com/koyori-app/task/compare/v0.1.54...v0.1.55) - 2026-11-22

MCP に OAuth を足して claude.ai などのコネクタから使えるようにし、PAT の発行をテナントの Member と Viewer にも許し、統合テストを試験ごとの DB で並列に回せるようにした

### 機能追加

- **auth**: PAT の発行をテナントの Member と Viewer にも許す ([TASK-566](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-566)) ([#1223](https://github.com/koyori-app/task/pull/1223))
- **mcp**: MCP に OAuth を足し、claude.ai などのコネクタから使えるようにする ([TASK-563](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-563)) ([#1231](https://github.com/koyori-app/task/pull/1231))
## [0.1.54](https://github.com/koyori-app/task/compare/v0.1.53...v0.1.54) - 2026-11-20

ガントに依存の矢印を表示し、パスキーの追加・削除と再認証手段の追加に直近の本人確認を求め、VRT と Storybook の試験で失敗するストーリーを修正した

### 機能追加

- **frontend**: ガントに依存の矢印を描く ([TASK-510](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-510)) ([#1220](https://github.com/koyori-app/task/pull/1220))

### 修正

- **auth**: パスキーの追加と削除と、再認証の手段を足す操作に、直近の本人確認を求める ([TASK-543](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-543)) ([#1206](https://github.com/koyori-app/task/pull/1206))
- **frontend**: VRT と storybook の試験で落ちる物語を直す ([#1222](https://github.com/koyori-app/task/pull/1222))
## [0.1.53](https://github.com/koyori-app/task/compare/v0.1.52...v0.1.53) - 2026-11-19

MCP サーバーのエンドポイントと、入力欄へのファイルの貼り付けで Drive へ上げて本文にメディアを表示する機能、本文の GitHub パーマリンクのコード抜粋表示、git-cliff による CHANGELOG とリリースノートの生成を足し、My Tasks のタブや絞り込みを URL に残し、プロフィールのアバターの URL 入力欄を消し、ステータスの並べ替えで空の一覧を 400 にし、passkey の認証の検証を強め、ガントの暗い表示の色と依存の脆弱性を直した

### 機能追加

- **release**: git-cliff で CHANGELOG.md とリリースノートを作る ([TASK-554](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-554)) ([#1216](https://github.com/koyori-app/task/pull/1216))
- **github**: 本文の GitHub パーマリンクをコードの抜粋として表示する ([TASK-482](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-482)) ([#1217](https://github.com/koyori-app/task/pull/1217))
- **backend**: MCP サーバーのエンドポイントを足す ([TASK-550](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-550)) ([#1218](https://github.com/koyori-app/task/pull/1218))
- **frontend**: 入力欄にファイルを貼り付けて Drive へ上げ、メディアを本文に表示する ([TASK-137](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-137)) ([#1219](https://github.com/koyori-app/task/pull/1219))

### 修正

- **auth**: passkey の認証で crossOrigin と topOrigin を検め、credential ID の長さを縛る ([TASK-545](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-545), [TASK-546](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-546)) ([#1204](https://github.com/koyori-app/task/pull/1204))
- **frontend**: ガントの暗い表示の色を見分けられるようにする ([TASK-510](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-510)) ([#1211](https://github.com/koyori-app/task/pull/1211))
- **frontend**: My Tasks のタブやレビューの絞り込みを URL に残す ([TASK-474](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-474)) ([#1214](https://github.com/koyori-app/task/pull/1214))
- **backend**: ステータスの並べ替えで空の一覧を 400 にする ([TASK-542](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-542)) ([#1215](https://github.com/koyori-app/task/pull/1215))

### リファクタリング

- **frontend**: プロフィールのアバターの URL 入力欄を削除する ([TASK-551](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-551)) ([#1213](https://github.com/koyori-app/task/pull/1213))
## [0.1.52](https://github.com/koyori-app/task/compare/v0.1.51...v0.1.52) - 2026-11-17

タスクに種別を持たせ、一覧の検索を条件式の絞り込みにまとめ、アカウント設定にテーマのページを、予定の API に期間の無いタスクを引く口を、CLI に作成時のキーと URL・一覧の項目選択・テナントの名前指定・更新の通知・コメントの読み出しを足し、畳んだサイドバーで開いているプロジェクトとその中の項目を帯で囲み、アカウント設定のナビをサイドバーと同じ部品に揃え、テナント削除と一括失効・利用者単位の取り消しのロック順とガントの日の段の読みにくさを直した

### 機能追加

- **backend**: 期間の無いタスクを引く口を予定の API に足す ([TASK-510](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-510)) ([#1184](https://github.com/koyori-app/task/pull/1184))
- **frontend**: アカウント設定にテーマのページを足し、配色を切り替えられるようにする ([TASK-382](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-382)) ([#1182](https://github.com/koyori-app/task/pull/1182))
- **frontend**: ガントチャートの画面を作り直し、日・週・月の切り替えと期間の無いタスクの一覧を足す ([TASK-510](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-510)) ([#1183](https://github.com/koyori-app/task/pull/1183))
- **frontend**: タスクの説明のチェックボックスを閲覧表示のまま切り替えられるようにする ([TASK-539](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-539)) ([#1198](https://github.com/koyori-app/task/pull/1198))
- タスクに種別を持たせる ([TASK-509](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-509)) ([#1199](https://github.com/koyori-app/task/pull/1199))
- **cli**: 作成のキー・一覧の項目選択・テナントの名前指定・更新の通知・コメントの読み出しを足す ([TASK-533](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-533))（[TASK-489](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-489)、[TASK-523](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-523) を解決） ([#1187](https://github.com/koyori-app/task/pull/1187))
- **review**: 出し直した PR へ未解決の指摘を写して引き継げるようにする ([TASK-495](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-495)) ([#1188](https://github.com/koyori-app/task/pull/1188))
- **frontend**: 説明とコメントの KEY-N のリンクにタスクの概要のカードを出す ([TASK-534](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-534)) ([#1190](https://github.com/koyori-app/task/pull/1190))
- 一覧の検索を条件式の絞り込みにまとめる ([TASK-500](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-500)) ([#1192](https://github.com/koyori-app/task/pull/1192))
- **frontend**: 畳んだサイドバーで、開いているプロジェクトとその中の項目を帯で囲む ([#1200](https://github.com/koyori-app/task/pull/1200))

### 修正

- **gantt**: 日の段の日の数字と範囲の外へ続く印を読めるようにする ([TASK-510](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-510)) ([#1193](https://github.com/koyori-app/task/pull/1193))
- **backend**: テナント削除と一括失効・利用者単位の取り消しのロック順をそろえる ([TASK-529](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-529)) ([#1186](https://github.com/koyori-app/task/pull/1186))
- **frontend**: 権限の無い操作を出さず、拒否されたら権限不足と明記する ([TASK-461](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-461)) ([#1189](https://github.com/koyori-app/task/pull/1189))

### リファクタリング

- **frontend**: アカウント設定のナビをサイドバーと同じ SidebarLink に揃える ([TASK-549](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-549)) ([#1202](https://github.com/koyori-app/task/pull/1202))
## [0.1.51](https://github.com/koyori-app/task/compare/v0.1.50...v0.1.51) - 2026-11-15

アクセストークンを複数のテナントに結び付けられるようにし、プロジェクトのメンバーをテナントから継承する形に改め、担当者全員の完了で完了になるタスク・未解決の指摘がある PR へのレビュワー名義の変更要求・担当者なしでの絞り込み・サブタスク作成時の日付の引き継ぎ・アカウント設定での 2 段階認証の管理・管理者向けのユーザー認証復旧と一般登録ポリシーの画面・説明欄のチェックリスト達成率と外部リンクの favicon・メンションのホバーカード・List 表示でサブタスクを最初から展開する設定を足し、実験的機能を表示するだけでガントが出る不具合・dialog 全体のスクロール・レビュー画面の PR 一覧の初期表示を直した

### 機能追加

- **frontend**: List 表示でサブタスクを最初から展開する設定を足す ([TASK-348](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-348)) ([#1151](https://github.com/koyori-app/task/pull/1151))
- **frontend**: メンションの札にプロフィールのホバーカードを出す ([TASK-512](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-512)) ([#1168](https://github.com/koyori-app/task/pull/1168))
- 管理者向けのユーザー認証復旧と一般登録ポリシーの画面を追加する ([TASK-191](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-191)) ([#1172](https://github.com/koyori-app/task/pull/1172))
- 担当者全員が自分の分を完了にして初めて完了になるタスク ([TASK-494](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-494)) ([#1175](https://github.com/koyori-app/task/pull/1175))
- 説明欄の外部リンクの横にサイトの favicon を出す ([TASK-362](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-362)) ([#1152](https://github.com/koyori-app/task/pull/1152))
- **frontend**: アカウント設定で 2 段階認証の有効化・無効化とリカバリーコードの再生成をできるようにする ([TASK-188](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-188)) ([#1170](https://github.com/koyori-app/task/pull/1170))
- **backend**: サブタスク作成時に親の開始予定日・締切を初期値にする ([TASK-506](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-506)) ([#1173](https://github.com/koyori-app/task/pull/1173))
- **frontend**: 説明欄のチェックリスト達成率を List 表示と詳細に出す ([TASK-519](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-519)) ([#1174](https://github.com/koyori-app/task/pull/1174))
- **backend**: タスク一覧を担当者なしで絞り込めるようにする ([TASK-498](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-498)) ([#1177](https://github.com/koyori-app/task/pull/1177))
- **cli**: task my list にページングと未完了だけの絞り込みを足す ([TASK-493](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-493)) ([#1178](https://github.com/koyori-app/task/pull/1178))
- **backend**: 未解決の指摘がある PR にレビュワー本人の名義で変更要求を出す ([TASK-518](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-518)) ([#1179](https://github.com/koyori-app/task/pull/1179))
- アクセストークンを複数のテナントに結び付けられるようにする ([TASK-491](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-491)) ([#1180](https://github.com/koyori-app/task/pull/1180))

### 修正

- **frontend**: レビュー画面の PR 一覧を、開いた直後は Open の PR だけにする ([TASK-503](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-503)) ([#1158](https://github.com/koyori-app/task/pull/1158))
- **frontend**: タスク詳細などの dialog 全体がスクロールしてしまうのを直す ([TASK-505](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-505)) ([#1159](https://github.com/koyori-app/task/pull/1159))
- **frontend**: 実験的機能を表示するだけでガントが出る不具合を直す ([TASK-517](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-517)) ([#1171](https://github.com/koyori-app/task/pull/1171))
- プロジェクトのメンバーをテナントから継承する形にする ([TASK-501](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-501)) ([#1156](https://github.com/koyori-app/task/pull/1156))
## [0.1.50](https://github.com/koyori-app/task/compare/v0.1.49...v0.1.50) - 2026-11-13

タスクのブロッキング関係の設定・表示とガントの関係を一度で引く API を足し、タスク詳細の応答に添付ファイルを、プロフィール API にテナントとの関わり方を、CLI に projects labels を足し、タスク作成ダイアログを詳細画面の見た目に揃え、メンションを koyori の Mention に載せ替え、PAT の最終使用日時の記録・タスク保存時の更新日の反映・テナントメンバー除外と降格の確認・ヘッダーの歯車の行き先・開発サーバーの SSR 500・BOT の役の読み取りを直し、表示専用のラベルページを削除した

### 機能追加

- **frontend**: タスクのブロッキング関係を設定・表示できるようにする ([TASK-344](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-344)) ([#1149](https://github.com/koyori-app/task/pull/1149))
- **cli**: projects labels でプロジェクトのラベル一覧を出す ([TASK-496](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-496)) ([#1150](https://github.com/koyori-app/task/pull/1150))
- **backend**: タスク詳細の応答に添付ファイルを含める ([TASK-507](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-507)) ([#1161](https://github.com/koyori-app/task/pull/1161))
- **frontend**: タスク作成ダイアログを 1 列 + チップにし、詳細画面の見た目に揃える ([TASK-508](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-508)) ([#1164](https://github.com/koyori-app/task/pull/1164))
- **backend**: プロフィール API にテナントとの関わり方（membership）を足す ([TASK-515](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-515)) ([#1167](https://github.com/koyori-app/task/pull/1167))
- **backend**: ガントの課題同士の関係を一度で引く口を足す ([TASK-510](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-510)) ([#1163](https://github.com/koyori-app/task/pull/1163))
- **frontend**: メンションの札を koyori の Mention の固定 class に載せ替える ([TASK-511](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-511)) ([#1166](https://github.com/koyori-app/task/pull/1166))

### 修正

- **frontend**: タスクの保存で更新日を反映し、全項目に保存完了を出す ([TASK-156](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-156)) ([#1120](https://github.com/koyori-app/task/pull/1120))
- **frontend**: テナントメンバーの除外と自分の降格に確認を挟む ([TASK-459](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-459)) ([#1124](https://github.com/koyori-app/task/pull/1124))
- **backend**: BOT の応答の役を、知らない値でも読める形で包む ([TASK-502](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-502)) ([#1157](https://github.com/koyori-app/task/pull/1157))
- **frontend**: 開発サーバーで SSR が 500 になるのを直す ([TASK-513](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-513)) ([#1165](https://github.com/koyori-app/task/pull/1165))
- **backend**: PAT の最終使用日時を記録する ([TASK-492](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-492)) ([#1162](https://github.com/koyori-app/task/pull/1162))
- **frontend**: ヘッダーの歯車をテナント設定ではなくアカウント設定へ向ける ([TASK-388](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-388)) ([#1169](https://github.com/koyori-app/task/pull/1169))
## [0.1.49](https://github.com/koyori-app/task/compare/v0.1.48...v0.1.49) - 2026-11-11

ホームでプロジェクトが無いときの案内と作ったタスクへのリンクを出し、タスク詳細オーバーレイに閉じるボタンを付け、マージ可でなくなった PR の Approve を取り消して解消後に承認し直すようにし、本番の compose に backend の環境変数を通した

### 修正

- **backend**: マージ可でなくなった PR の Approve を取り消し、解消後に承認し直す ([TASK-253](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-253)) ([#1114](https://github.com/koyori-app/task/pull/1114))
- **frontend**: タスク詳細オーバーレイに閉じるボタンを出す ([TASK-460](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-460)) ([#1121](https://github.com/koyori-app/task/pull/1121))
- **frontend**: プロジェクトが無いホームに作成・参加の案内を出す ([TASK-457](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-457)) ([#1122](https://github.com/koyori-app/task/pull/1122))
- **frontend**: ホームで作ったタスクへのリンクを出し、担当者の初期値を自分にする ([TASK-458](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-458)) ([#1123](https://github.com/koyori-app/task/pull/1123))
## [0.1.48](https://github.com/koyori-app/task/compare/v0.1.47...v0.1.48) - 2026-11-08

テナントの BOT アカウントとプロジェクトごとのガントチャート、タスクの一括作成（API と CLI）を足し、List 表示でタスク ID をコピーできるようにして、スマホのタスク一覧とメンション候補の表示崩れを直した

### 機能追加

- **frontend**: List 表示でタスク ID を表示してコピーできるようにする ([TASK-485](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-485)) ([#1105](https://github.com/koyori-app/task/pull/1105))
- **backend**: タスクの一括作成エンドポイントを追加する ([TASK-480](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-480)) ([#1106](https://github.com/koyori-app/task/pull/1106))
- **cli**: tasks bulk-create を追加する ([TASK-480](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-480)) ([#1107](https://github.com/koyori-app/task/pull/1107))
- テナントが持つ BOT アカウントを足す ([TASK-407](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-407)) ([#1088](https://github.com/koyori-app/task/pull/1088))
- **frontend**: プロジェクトごとのガントチャートを足す ([#1116](https://github.com/koyori-app/task/pull/1116))

### 修正

- **frontend**: スマホのタスク一覧でタイトルが見えないのを直す ([TASK-484](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-484)) ([#1104](https://github.com/koyori-app/task/pull/1104))
- **frontend**: IME の変換確定の Enter や取り消しの Esc で画面の操作が動く問題を直す ([TASK-490](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-490)) ([#1113](https://github.com/koyori-app/task/pull/1113))
- **frontend**: メンションの候補が欄の枠に切られないようにする ([TASK-412](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-412)) ([#1117](https://github.com/koyori-app/task/pull/1117))

### その他

- Revert "chore: mermaid を 11.16.1 で凍結する" ([#1118](https://github.com/koyori-app/task/pull/1118))
## [0.1.47](https://github.com/koyori-app/task/compare/v0.1.46...v0.1.47) - 2026-11-06

Sentry にアプリエラー・パフォーマンス・ジョブの失敗を送るようにしてブラウザ側の初期化を配線し、人の PAT の発行でテナントの 2FA 強制を確かめるようにした

### 機能追加

- Sentry にアプリエラー・パフォーマンス・ジョブ失敗を送り、フロントの初期化を配線する ([TASK-483](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-483)) ([#1108](https://github.com/koyori-app/task/pull/1108))

### 修正

- **backend**: 人の PAT の発行口でテナントの 2FA 強制を確かめる ([TASK-481](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-481)) ([#1102](https://github.com/koyori-app/task/pull/1102))
## [0.1.46](https://github.com/koyori-app/task/compare/v0.1.45...v0.1.46) - 2026-11-05

他の人のタスク変更を再読み込みなしで画面に反映するようにし、サインイン後に元のページへ戻る・/v1/auth/me の一時的な失敗でサインイン画面へ飛ばさない・読み込みの失敗を再試行できるようにし、タスクの説明とコメントとレビューの入力欄で下書きを捨てないよう直し、My Tasks の期限判定をホームに揃え、プロジェクトキーの一意をテナント単位に直し、ドキュメントの書き方の指針を足して既存ページを書き直した

### 機能追加

- 他の人のタスク変更を再読み込みなしで画面に反映する ([TASK-138](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-138)) ([#1077](https://github.com/koyori-app/task/pull/1077))

### 修正

- **frontend**: 読み込みの失敗を「なし」「見つからない」と分け、再試行できるようにする ([TASK-452](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-452)) ([#1094](https://github.com/koyori-app/task/pull/1094))
- **frontend**: /v1/auth/me の一時的な失敗でサインイン画面へ飛ばさない ([TASK-454](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-454)) ([#1096](https://github.com/koyori-app/task/pull/1096))
- **frontend**: 認証ガード外の画面で一時的な失敗を未ログイン扱いしない ([TASK-454](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-454)) ([#1099](https://github.com/koyori-app/task/pull/1099))
- **frontend**: インライン編集の保存に失敗しても入力した下書きを残す ([TASK-250](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-250)) ([#1043](https://github.com/koyori-app/task/pull/1043))
- **backend**: プロジェクトキーの一意をテナント単位に直す ([#1086](https://github.com/koyori-app/task/pull/1086))
- **frontend**: コメントの下書きをタスクごとに持ち、移動しても失わない ([TASK-448](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-448)) ([#1092](https://github.com/koyori-app/task/pull/1092))
- **frontend**: タスクの説明の編集に保存とキャンセルのボタンを置き、破棄とクリアは確認を挟む ([TASK-450](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-450)) ([#1093](https://github.com/koyori-app/task/pull/1093))
- **frontend**: レビューの入力欄に書いた指摘が確定で捨てられないようにする ([TASK-451](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-451)) ([#1095](https://github.com/koyori-app/task/pull/1095))
- **frontend**: サインイン後に元のページへ戻る ([TASK-455](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-455)) ([#1097](https://github.com/koyori-app/task/pull/1097))
- My Tasks の期限判定をホームに揃え、完了済みを除く ([TASK-453](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-453)) ([#1098](https://github.com/koyori-app/task/pull/1098))

### リファクタリング

- **backend**: タスク作成の本体を service に下ろす ([TASK-480](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-480)) ([#1103](https://github.com/koyori-app/task/pull/1103))

### ドキュメント

- ドキュメントの書き方の指針と検査を追加する ([TASK-442](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-442)) ([#1082](https://github.com/koyori-app/task/pull/1082))
- 既存のドキュメントを STYLE.md の指針に合わせて書き直し、dev/ の下へ移す ([TASK-446](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-446)) ([#1083](https://github.com/koyori-app/task/pull/1083))
## [0.1.45](https://github.com/koyori-app/task/compare/v0.1.44...v0.1.45) - 2026-11-05

コメントとタスクの概要に絵文字のリアクションを付けられるようにし、アクティビティ欄を 1 本のタイムラインにまとめ、2FA のログイン継続と強制セットアップの画面を足したほか、新規タスクの入力を確認なしに捨てないようにし、タスク一覧の D&D・Safari の絵文字の字の切り替え・テナントオーナーの所属設定・テナント削除とプロジェクト作成の 500 を直し、本番で Sentry の DSN を backend / frontend それぞれに渡すようにした

### 機能追加

- **frontend**: アクティビティ欄を 1 本のタイムラインにする ([TASK-440](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-440)) ([#1074](https://github.com/koyori-app/task/pull/1074))
- コメントとタスクの概要に絵文字のリアクションを付けられるようにする ([TASK-445](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-445)) ([#1084](https://github.com/koyori-app/task/pull/1084))
- **frontend**: 2FA のログイン継続と強制セットアップの画面を追加 ([TASK-187](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-187)) ([#1090](https://github.com/koyori-app/task/pull/1090))
- **deploy**: 本番で Sentry の DSN を backend / frontend それぞれに渡す ([#1100](https://github.com/koyori-app/task/pull/1100))

### 修正

- **frontend**: macOS の Safari でも絵文字の字の切り替えを効かせる ([TASK-410](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-410)) ([#1075](https://github.com/koyori-app/task/pull/1075))
- **frontend**: タスク一覧の D&D を初回の押下で掴めて群の全域へ落とせるようにする ([TASK-441](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-441)) ([#1076](https://github.com/koyori-app/task/pull/1076))
- **backend**: テナントオーナーが自分の所属を設定できるようにする ([TASK-443](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-443)) ([#1079](https://github.com/koyori-app/task/pull/1079))
- **backend**: 自動生成キーの衝突でプロジェクト作成が 500 になる不具合を直す ([#1087](https://github.com/koyori-app/task/pull/1087))
- **backend**: 管理者のテナント削除が監査ログの外部キー違反で 500 になるのを直す ([TASK-413](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-413)) ([#1089](https://github.com/koyori-app/task/pull/1089))
- **frontend**: 新規タスクの入力を確認なしに捨てない・似たタスクは別タブで開く ([TASK-449](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-449)) ([#1091](https://github.com/koyori-app/task/pull/1091))
## [0.1.44](https://github.com/koyori-app/task/compare/v0.1.43...v0.1.44) - 2026-11-04

ガントで担当者を選んでその人の課題を一つのガントに出せるようにし、アクティビティ欄のスクロールと履歴の文言を直したほか、仕様書を現在のコードに合わせて書き直して図を Mermaid と SVG にした

### 機能追加

- **frontend**: ガントで担当者を選んで、その課題を一つのガントに出す ([TASK-409](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-409)) ([#1072](https://github.com/koyori-app/task/pull/1072))

### 修正

- **frontend**: アクティビティ欄のスクロールと履歴の文言を直す ([TASK-438](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-438)) ([#1073](https://github.com/koyori-app/task/pull/1073))

### ドキュメント

- 仕様書を現在のコードに合わせて書き直し、図を Mermaid と SVG にする ([TASK-397](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-397)) ([#1071](https://github.com/koyori-app/task/pull/1071))
## [0.1.43](https://github.com/koyori-app/task/compare/v0.1.42...v0.1.43) - 2026-11-04

タスク詳細で親タスクを設定・変更・解除できるようにし、ドキュメントサイトを Retype から Nimbus へ置き換えた

### 機能追加

- **docs**: ドキュメントサイトを Retype から Nimbus へ置き換える ([TASK-408](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-408)) ([#1069](https://github.com/koyori-app/task/pull/1069))
- **frontend**: タスク詳細で親タスクを設定・変更・解除できるようにする ([TASK-343](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-343)) ([#1070](https://github.com/koyori-app/task/pull/1070))
## [0.1.42](https://github.com/koyori-app/task/compare/v0.1.41...v0.1.42) - 2026-11-04

カレンダーと同じ予定を棒で見るガントの頁を追加し、環境設定で絵文字の字（Noto Color Emoji・Twemoji）を選べるようにし、担当者欄で部署・チームの候補をまとめて追加できるようにしたほか、最終期限だけが期間に入るタスクがカレンダーに出ない不具合とサインイン画面の空の面・読めない文字色を修正し、E2E を Desktop Safari と iPhone の WebKit でも実行するようにした

### 機能追加

- **tasks**: 担当者欄で部署・チームの候補をまとめて追加できるようにする ([TASK-396](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-396)) ([#1062](https://github.com/koyori-app/task/pull/1062))
- **frontend**: 環境設定で絵文字の字を選べるようにする ([TASK-385](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-385)) ([#1064](https://github.com/koyori-app/task/pull/1064))
- **frontend**: 絵文字の字に Twemoji を選べるようにする ([TASK-385](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-385)) ([#1067](https://github.com/koyori-app/task/pull/1067))
- **frontend**: カレンダーと同じ予定を棒で見るガントの頁を足す ([#1066](https://github.com/koyori-app/task/pull/1066))

### 修正

- **schedule**: 最終期限だけが期間に入るタスクをカレンダーに出す ([TASK-401](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-401)) ([#1063](https://github.com/koyori-app/task/pull/1063))
- **frontend**: サインイン画面の空の面と読めない文字色を直す ([TASK-404](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-404)) ([#1065](https://github.com/koyori-app/task/pull/1065))

### リファクタリング

- **frontend**: テナントメンバーの所属入力を Input に置き換える ([#1060](https://github.com/koyori-app/task/pull/1060))
## [0.1.41](https://github.com/koyori-app/task/compare/v0.1.40...v0.1.41) - 2026-11-02

テナントの 2FA 強制を既存セッション・PAT・Device Token にも効かせ、2FA の試行回数を検証前に予約して同時リクエストで上限を越えられないようにし、Drive 公開共有 API にレートリミットを足し、S3 アップロードを長さ未知でも multipart で流し、deadline_soon 通知を 15 分ごとのバッチで送るようにしたほか、タスク説明文に 100,000 文字の上限を設け、CLI が読む列挙欄を OrUnknown に統一し、作成ダイアログの日付が送られない・タイトルリンクでオーバーレイ直後に遷移する・別タスクへ移っても楽観更新が残る・完了タスクを期限切れ扱いにする不具合を修正

### 機能追加

- **backend**: deadline_soon 通知を 15 分ごとのバッチで送る ([TASK-263](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-263)) ([#1041](https://github.com/koyori-app/task/pull/1041))

### 修正

- **backend**: テナントの 2FA 強制を既存セッション・PAT・Device Token にも効かせる ([TASK-377](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-377)) ([#1036](https://github.com/koyori-app/task/pull/1036))
- **backend**: 2FA の試行回数を検証前に予約して同時リクエストで上限を越えられなくする ([TASK-378](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-378)) ([#1039](https://github.com/koyori-app/task/pull/1039))
- **frontend**: 完了したタスクを期限切れとして扱わない ([TASK-384](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-384)) ([#1035](https://github.com/koyori-app/task/pull/1035))
- **backend**: セッション専用の口を Bearer で叩いたときの 401 を 403 にする ([TASK-260](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-260)) ([#1038](https://github.com/koyori-app/task/pull/1038))
- タスク説明文に 100,000 文字の上限を設け、超過本文は SSR で描画しない ([TASK-122](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-122)) ([#1042](https://github.com/koyori-app/task/pull/1042))
- **backend**: S3 アップロードを長さ未知でも multipart で流し、フィールド順序と実効上限を直す ([TASK-163](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-163)) ([#1044](https://github.com/koyori-app/task/pull/1044))
- **backend**: Drive 公開共有 API に IP × トークン指紋のレートリミットを足す ([TASK-167](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-167)) ([#1040](https://github.com/koyori-app/task/pull/1040))
- **frontend**: タイトルリンクで開くとオーバーレイの直後に詳細ページへ遷移するのを直す ([TASK-337](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-337)) ([#1055](https://github.com/koyori-app/task/pull/1055))
- **frontend**: タスク作成ダイアログで入力済みに見える日付と見積もりが送られないのを直す ([TASK-390](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-390)) ([#1056](https://github.com/koyori-app/task/pull/1056))
- **frontend**: 別のタスクへ移ったときに前のタスクの楽観更新を消す ([TASK-146](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-146)) ([#1057](https://github.com/koyori-app/task/pull/1057))

### リファクタリング

- **payload**: CLI が読む応答の列挙欄を OrUnknown にし、OpenAPI から漏れを落とす固定テストを足す ([TASK-293](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-293)) ([#1045](https://github.com/koyori-app/task/pull/1045))
## [0.1.40](https://github.com/koyori-app/task/compare/v0.1.39...v0.1.40) - 2026-10-29

Drive の本体取得で PAT のテナント・プロジェクト束縛を検査し、プロジェクトから外れたフォルダ作成者の共有操作を拒否するよう修正したほか、アカウント設定のサイドバーに選択中のテナントのナビを出し、本番レシピの backend に RUST_ENV=production を設定

### 修正

- **deploy**: 本番レシピの backend に RUST_ENV=production を設定する ([TASK-379](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-379)) ([#1031](https://github.com/koyori-app/task/pull/1031))
- **frontend**: アカウント設定でもサイドバーに選択中のテナントのナビを出す ([TASK-373](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-373)) ([#1032](https://github.com/koyori-app/task/pull/1032))
- **backend**: Drive 本体取得で PAT のテナント・プロジェクト束縛を検査する ([TASK-375](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-375)) ([#1033](https://github.com/koyori-app/task/pull/1033))
- **backend**: プロジェクトから外れたフォルダ作成者の共有操作を拒否する ([TASK-376](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-376)) ([#1034](https://github.com/koyori-app/task/pull/1034))
## [0.1.39](https://github.com/koyori-app/task/compare/v0.1.38...v0.1.39) - 2026-10-28

類似タスク候補 API と作成ダイアログの重複候補・タスク詳細の「似ているタスク」欄を追加し、DropdownMenu・Card・Separator を @koyori-app/ui-vue に置き換えて shadcn-vue の依存を外したほか、テナント Admin に共有プロジェクトの作成と管理を許可

### 機能追加

- **backend**: 類似タスク候補 API GET /tasks/similar を追加する ([TASK-321](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-321)) ([#977](https://github.com/koyori-app/task/pull/977))
- **backend**: テナント Admin に共有プロジェクトの作成と管理を許す ([TASK-372](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-372)) ([#1010](https://github.com/koyori-app/task/pull/1010))
- **frontend**: 作成ダイアログの重複候補とタスク詳細の「似ているタスク」欄を追加する ([TASK-322](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-322)) ([#978](https://github.com/koyori-app/task/pull/978))

### リファクタリング

- **frontend**: Dialog を @koyori-app/ui-vue に置き換える ([TASK-353](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-353)) ([#996](https://github.com/koyori-app/task/pull/996))
- **frontend**: DropdownMenu を @koyori-app/ui-vue の Dropdown に置き換える ([TASK-354](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-354)) ([#997](https://github.com/koyori-app/task/pull/997))
- **frontend**: タスク詳細オーバーレイの退場アニメーション待ちのタイマーを外す ([TASK-363](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-363)) ([#1005](https://github.com/koyori-app/task/pull/1005))
- **frontend**: Select と UserSelector を @koyori-app/ui-vue の Picker に置き換える ([TASK-355](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-355)) ([#998](https://github.com/koyori-app/task/pull/998))
- **frontend**: Checkbox / Switch を @koyori-app/ui-vue に置き換え、ui/label を削除する ([TASK-356](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-356)) ([#999](https://github.com/koyori-app/task/pull/999))
- **frontend**: サイドバーを @koyori-app/ui-vue の Sidebar / Drawer に置き換える ([TASK-357](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-357)) ([#1000](https://github.com/koyori-app/task/pull/1000))
- **frontend**: Skeleton / Tooltip / Avatar / Breadcrumb を @koyori-app/ui-vue に置き換える ([TASK-358](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-358)) ([#1001](https://github.com/koyori-app/task/pull/1001))
- **frontend**: タスク一覧の Table を @koyori-app/ui-vue の DataList に置き換える ([TASK-359](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-359)) ([#1002](https://github.com/koyori-app/task/pull/1002))
- **frontend**: タスク一覧の分割ペインを @koyori-app/ui-vue の SplitPane に置き換える ([TASK-360](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-360)) ([#1003](https://github.com/koyori-app/task/pull/1003))
- **frontend**: Card / Separator を koyori のクラスに置き換え、shadcn-vue の依存を外す ([TASK-361](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-361)) ([#1004](https://github.com/koyori-app/task/pull/1004))
## [0.1.38](https://github.com/koyori-app/task/compare/v0.1.37...v0.1.38) - 2026-10-26

フロントエンドに @koyori-app/ui-vue を導入して Tailwind のテーマをトークンに結び付け Field / Input / Textarea を置き換えたほか、apalis ワーカーを監督して heartbeat 失敗から自動復帰するように修正

### 機能追加

- **frontend**: @koyori-app/ui-vue を導入し、Tailwind のテーマをトークンに結び付ける ([TASK-350](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-350)) ([#992](https://github.com/koyori-app/task/pull/992))

### 修正

- **backend**: apalis ワーカーを監督して heartbeat 失敗から自動復帰させる ([#1009](https://github.com/koyori-app/task/pull/1009))

### リファクタリング

- **frontend**: Button を @koyori-app/ui-vue に置き換える ([TASK-351](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-351)) ([#993](https://github.com/koyori-app/task/pull/993))
- **frontend**: Field / Input / Textarea を @koyori-app/ui-vue に置き換える ([TASK-352](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-352)) ([#994](https://github.com/koyori-app/task/pull/994))
## [0.1.37](https://github.com/koyori-app/task/compare/v0.1.36...v0.1.37) - 2026-10-24

CLI の tenant_id を PAT から自動解決して設定を任意にし、TASK_API_URL と TASK_TOKEN を組で扱うように変更、中継が弱くした ETag を If-Match に戻すとドキュメント保存が 412 になる不具合を修正

### 機能追加

- **cli**: tenant_id を任意にし PAT から自動解決する ([TASK-367](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-367)) ([#1006](https://github.com/koyori-app/task/pull/1006))
- **破壊的変更** **cli**: TASK_API_URL と TASK_TOKEN を組で扱い片側だけの上書きを止める ([TASK-368](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-368)) ([#1007](https://github.com/koyori-app/task/pull/1007))

### 修正

- **backend**: 中継が弱くした ETag を If-Match に戻すとドキュメントの保存が常に 412 になるのを直す ([TASK-336](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-336)) ([#990](https://github.com/koyori-app/task/pull/990))
## [0.1.36](https://github.com/koyori-app/task/compare/v0.1.35...v0.1.36) - 2026-10-22

テナントメンバーの部署・役職・チーム、タスク検索の @名 でその者をメンションした説明文も当てる検索、コメント本文の KFM での描画、メンションの札からプロフィールへのリンク、新しいアプリのアイコンとファビコンを追加

### 機能追加

- テナントメンバーに部署・役職・チームを持てるようにする ([TASK-334](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-334)) ([#989](https://github.com/koyori-app/task/pull/989))
- **backend**: タスク検索の @名 で、その者をメンションした説明文も当てる ([TASK-306](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-306)) ([#958](https://github.com/koyori-app/task/pull/958))
- **frontend**: コメントの本文を説明文と同じ KFM の描き手で描く ([TASK-308](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-308)) ([#959](https://github.com/koyori-app/task/pull/959))
- **frontend**: メンションの札をプロフィールへのリンクにする ([TASK-305](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-305)) ([#963](https://github.com/koyori-app/task/pull/963))
- **frontend**: アプリのアイコンとファビコンを差し替える ([TASK-299](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-299)) ([#991](https://github.com/koyori-app/task/pull/991))
## [0.1.35](https://github.com/koyori-app/task/compare/v0.1.34...v0.1.35) - 2026-10-21

プロジェクトのドキュメント一覧・詳細・編集画面、pg_trgm による日本語の曖昧検索、カレンダーの帯のドラッグとキーボードでの開始予定日の変更、T キーでのタスク作成、最後の Admin をプロジェクトから外して継承へ戻せる修正、作成したタスクの一覧への即時反映、自分宛ての assigned 通知の抑止を追加

### 機能追加

- **frontend**: プロジェクトのドキュメント一覧・詳細・編集画面を追加する ([#916](https://github.com/koyori-app/task/pull/916))
- **backend**: pg_trgm を導入し、タスク検索を日本語の部分一致と表記ゆれに対応させる ([TASK-320](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-320)) ([#976](https://github.com/koyori-app/task/pull/976))
- **frontend**: カレンダーの帯をドラッグ・キーボードで動かして開始予定日を変える ([TASK-313](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-313)) ([#970](https://github.com/koyori-app/task/pull/970))
- **frontend**: T でタスク作成モーダルを開くキーボードショートカットを足す ([TASK-332](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-332)) ([#987](https://github.com/koyori-app/task/pull/987))

### 修正

- **backend**: 自分を担当にしたときに自分宛ての assigned 通知が作られるのを直す ([TASK-280](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-280)) ([#985](https://github.com/koyori-app/task/pull/985))
- **frontend**: モーダルで作成したタスクを一覧にすぐ反映する ([TASK-333](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-333)) ([#986](https://github.com/koyori-app/task/pull/986))
- **backend**: 最後のメンバーである Admin をプロジェクトから外せるようにする ([TASK-217](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-217)) ([#988](https://github.com/koyori-app/task/pull/988))

### ドキュメント

- **backend**: タスクの曖昧検索・類似タスク候補（pg_trgm）の設計書を追加 ([TASK-319](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-319)) ([#975](https://github.com/koyori-app/task/pull/975))
## [0.1.34](https://github.com/koyori-app/task/compare/v0.1.33...v0.1.34) - 2026-10-21

環境設定と実験的機能の画面、利用者選択部品の作り直しとメンション札のアバター化、カレンダーの山積み表示と残工数の計算、Closes 付き PR のマージによるタスクの自動完了、Drive 本文からのタスク参照、schedule API の作業記録合計、Discord Webhook の見出しと色を追加

### 機能追加

- **backend**: Discord の Webhook の embed に読める見出しとイベントごとの色を付ける ([TASK-295](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-295)) ([#966](https://github.com/koyori-app/task/pull/966))
- **backend**: schedule API に作業記録の合計 logged_minutes と include_overdue を追加 ([TASK-310](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-310)) ([#967](https://github.com/koyori-app/task/pull/967))
- **backend**: Drive の Markdown 本文から KEY-N を抽出してタスクに結び付ける ([#914](https://github.com/koyori-app/task/pull/914))
- Closes 付き PR のマージでタスクを自動完了し、未適用の表示と確認済み操作を足す ([TASK-289](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-289)) ([#923](https://github.com/koyori-app/task/pull/923))
- **frontend**: カレンダーの見積/日を山の棒で表示する ([TASK-311](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-311)) ([#968](https://github.com/koyori-app/task/pull/968))
- **frontend**: 山積みを残工数・今日以降・担当者の均等割りで計算する ([TASK-312](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-312)) ([#969](https://github.com/koyori-app/task/pull/969))
- メンションの札をアバターと @名 の丸い札にする ([TASK-305](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-305)) ([#961](https://github.com/koyori-app/task/pull/961))
- **frontend**: 利用者の選択を一つの部品に作り直す ([TASK-307](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-307)) ([#960](https://github.com/koyori-app/task/pull/960))
- **frontend**: プロジェクトのメンバー追加で、テナントメンバーを UserSelector から選ぶ ([TASK-307](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-307)) ([#962](https://github.com/koyori-app/task/pull/962))
- **frontend**: 環境設定の画面と、既定で隠した実験的機能の画面を足す ([TASK-317](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-317), [TASK-318](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-318)) ([#973](https://github.com/koyori-app/task/pull/973))
## [0.1.33](https://github.com/koyori-app/task/compare/v0.1.32...v0.1.33) - 2026-10-20

タスクと PR・ブランチの連携（CLI のリンク操作・コミット集合の同期・レビューの結線）と取り込み元 Issue の表示を追加し、カレンダーのアバターと Drive のアップロード上限を直す

### 機能追加

- **backend**: Drive のフォルダ・ファイル一覧にプロジェクト・MIME・名前の絞り込みを足す ([#913](https://github.com/koyori-app/task/pull/913))
- タスク詳細に取り込み元 GitHub Issue の行を出す ([TASK-290](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-290)) ([#921](https://github.com/koyori-app/task/pull/921))
- レビューと PR 行の結線（PR の状態・未解決件数・pr_merged 通知） ([TASK-264](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-264)) ([#924](https://github.com/koyori-app/task/pull/924))
- **frontend**: カレンダーのメンバーの行に担当者のアバターを出す ([TASK-304](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-304)) ([#931](https://github.com/koyori-app/task/pull/931))
- **frontend**: オーバーレイの中の KEY-N とカレンダーのタスクをオーバーレイで開く ([TASK-303](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-303)) ([#932](https://github.com/koyori-app/task/pull/932))
- ブランチのリンクと PR のコミット集合の同期 ([TASK-291](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-291)) ([#925](https://github.com/koyori-app/task/pull/925))
- レビューの PR 一覧で承認待ちの指摘を未対応と分けて返す ([TASK-302](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-302)) ([#933](https://github.com/koyori-app/task/pull/933))
- **cli**: タスクと PR の連携（一覧・リンク・解除）を扱えるようにする ([TASK-314](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-314)) ([#965](https://github.com/koyori-app/task/pull/965))

### 修正

- **backend**: 統合テストが試験用と明示した DB と redis にだけ繋ぐようにする ([#957](https://github.com/koyori-app/task/pull/957))
- **backend**: Drive のアップロードが 2 MB を超えると 500 になる問題を直す ([#927](https://github.com/koyori-app/task/pull/927))
- **frontend**: カレンダーの行のアバターを UserAvatar に寄せ、担当者なしの行も同じ色の段にする ([TASK-316](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-316)) ([#972](https://github.com/koyori-app/task/pull/972))

### リファクタリング

- **frontend**: 利用者のアバターを UserAvatar 一つに寄せ、頭文字の色と大きさを揃える ([TASK-305](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-305)) ([#956](https://github.com/koyori-app/task/pull/956))
## [0.1.32](https://github.com/koyori-app/task/compare/v0.1.31...v0.1.32) - 2026-10-19

PR のタイトル・本文のタスク ID による自動リンクと、PR の手動リンク・解除を追加し、依存関係を更新する

### 機能追加

- PR のタイトル・本文のタスク ID から自動で関連付ける ([TASK-220](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-220)) ([#920](https://github.com/koyori-app/task/pull/920))
- PR の手動リンク・解除（API とダイアログ）([TASK-288](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-288)) ([#922](https://github.com/koyori-app/task/pull/922))
## [0.1.31](https://github.com/koyori-app/task/compare/v0.1.30...v0.1.31) - 2026-10-18

カレンダーのタイムライン・アバターのアップロード・メンション・PWA のインストールを追加し、GitLab self-hosted の OAuth を許可した instance に限る

### 機能追加

- **backend**: タスク一覧を作成者で絞り込めるようにする ([#907](https://github.com/koyori-app/task/pull/907))
- 他の利用者のプロフィールを閲覧できるようにする ([TASK-257](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-257)) ([#908](https://github.com/koyori-app/task/pull/908))
- **frontend**: KFM で KEY-N をタスク詳細への自動リンクにする ([#909](https://github.com/koyori-app/task/pull/909))
- **backend**: タスクに開始予定日 planned_start_on を追加する ([#910](https://github.com/koyori-app/task/pull/910))
- **backend**: 期間でタスク・スプリント・マイルストーンを返す schedule API を追加する ([#911](https://github.com/koyori-app/task/pull/911))
- **backend**: Drive ファイル本文に ETag を付け If-Match で楽観ロックする ([#912](https://github.com/koyori-app/task/pull/912))
- **frontend**: テナントカレンダーのタイムライン画面を追加する ([#915](https://github.com/koyori-app/task/pull/915))
- アバター画像をサーバーにアップロードできるようにする ([#917](https://github.com/koyori-app/task/pull/917))
- コメントのメンションを利用者IDの印で持ち、補完と札で扱う ([TASK-298](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-298)) ([#930](https://github.com/koyori-app/task/pull/930))
- **frontend**: web をアプリとして install できるようにする ([TASK-297](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-297)) ([#928](https://github.com/koyori-app/task/pull/928))

### 修正

- **backend**: GitLab self-hosted の OAuth を運用者の許可した instance に限り、登録の設定を OAuth にも効かせる ([#929](https://github.com/koyori-app/task/pull/929))
## [0.1.30](https://github.com/koyori-app/task/compare/v0.1.29...v0.1.30) - 2026-10-15

テナント招待・GitHub 上のレビュー承認・PAT のスコープを追加し、依存関係を更新する

### 機能追加

- レビュー画面の PR 一覧に「自分の PR だけ」とページ送りを入れる ([TASK-243](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-243)) ([#855](https://github.com/koyori-app/task/pull/855))
- PAT のスコープを api / read_api 方式へ整理する ([TASK-199](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-199)) ([#856](https://github.com/koyori-app/task/pull/856))
- **frontend**: サブタスクのオーバーレイを Esc・外側クリックで親タスクへ戻す ([TASK-245](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-245)) ([#877](https://github.com/koyori-app/task/pull/877))
- **frontend**: タスク詳細のインライン編集の保存時に「保存しました」を出す ([TASK-246](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-246)) ([#876](https://github.com/koyori-app/task/pull/876))
- **review**: 指摘の状態に修正中（fixing）を追加する ([TASK-240](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-240)) ([#847](https://github.com/koyori-app/task/pull/847))
- **backend**: レビューが完了した PR をレビュワー本人の GitHub アカウントで Approve する ([TASK-244](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-244)) ([#878](https://github.com/koyori-app/task/pull/878))
- テナントにメールで招待できるようにする ([TASK-184](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-184)) ([#854](https://github.com/koyori-app/task/pull/854))

### 修正

- **frontend**: スマホの List 表示で行の上からスクロールできないのを直す ([TASK-254](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-254)) ([#880](https://github.com/koyori-app/task/pull/880))
- **backend**: Desktop の Device Token で GET /v1/auth/me を呼べるようにする ([TASK-249](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-249)) ([#879](https://github.com/koyori-app/task/pull/879))
## [0.1.29](https://github.com/koyori-app/task/compare/v0.1.28...v0.1.29) - 2026-10-04

タスクの添付プレビューと List 表示のドラッグ移動を追加し、依存関係を更新する

### 機能追加

- **frontend**: List 表示でタスクをドラッグして別のステータスへ移せるようにする（[TASK-239](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-239) を解決） ([#844](https://github.com/koyori-app/task/pull/844))

### 修正

- **frontend**: List 表示でグループ最後の行の下線が消えていたのを直す ([#849](https://github.com/koyori-app/task/pull/849))
- **frontend**: DnD の保存中に届いた一覧で移した行を戻さない（[TASK-241](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-241) を解決） ([#848](https://github.com/koyori-app/task/pull/848))

### その他

- タスクにファイルを添付して画面内でプレビューできるようにする ([#846](https://github.com/koyori-app/task/pull/846))
## [0.1.28](https://github.com/koyori-app/task/compare/v0.1.27...v0.1.28) - 2026-09-28

レビュー操作のマージ判定を追加し、依存関係を更新する

### 機能追加

- **backend**: Koyori Desktop 用の Device Token 認証を追加する ([#782](https://github.com/koyori-app/task/pull/782))
- **backend**: 指摘の available_actions と集計の gate を返す ([#783](https://github.com/koyori-app/task/pull/783))
- **backend**: 通知一覧をカーソル化し kind 絞り込み・project 要約・保持期間を足す ([#785](https://github.com/koyori-app/task/pull/785))
## [0.1.27](https://github.com/koyori-app/task/compare/v0.1.26...v0.1.27) - 2026-09-28

Webhook と通知機能を追加し、依存関係を更新する

### 機能追加

- **backend**: レビューの起票と指摘の状態遷移を in-app 通知にする ([TASK-224](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-224)) ([#770](https://github.com/koyori-app/task/pull/770))
- **backend**: 通知の一覧・既読・設定を CLI から使えるようにする ([TASK-225](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-225)) ([#772](https://github.com/koyori-app/task/pull/772))
- **reviews**: レビュー指摘の PR 一覧を番号で絞れるようにする ([#788](https://github.com/koyori-app/task/pull/788))
- **backend**: 通知設定の email_events に従って通知メールを送る ([TASK-226](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-226)) ([#776](https://github.com/koyori-app/task/pull/776))
- **backend**: プロジェクトのイベントを外部 Webhook へ送る ([TASK-227](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-227)) ([#779](https://github.com/koyori-app/task/pull/779))
- **frontend**: プロジェクト設定に Webhook セクションを追加する ([TASK-230](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-230)) ([#780](https://github.com/koyori-app/task/pull/780))

### 修正

- **cli**: allow auth whoami without TASK_TENANT ([#786](https://github.com/koyori-app/task/pull/786))
- **storybook**: TaskDetail のコメント投稿 story で投稿完了を待つ ([#777](https://github.com/koyori-app/task/pull/777))

### 性能

- **backend**: ビルド高速化 — cargo-hakari 導入と統合テストの単一バイナリ化 ([#778](https://github.com/koyori-app/task/pull/778))
## [0.1.26](https://github.com/koyori-app/task/compare/v0.1.25...v0.1.26) - 2026-09-23

Markdown の表を読みやすくし、個人トークンの me 応答に tenant_id を返す

### 機能追加

- **personal-tokens**: me 応答にバインド先の tenant_id を返す（[TASK-222](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-222) を解決） ([#769](https://github.com/koyori-app/task/pull/769))

### 修正

- **kfm**: GFM 表の列に下限幅を置き、CJK の一字縦落ちを直す ([#774](https://github.com/koyori-app/task/pull/774))
## [0.1.25](https://github.com/koyori-app/task/compare/v0.1.24...v0.1.25) - 2026-09-22

ホーム画面をワークスペースダッシュボードに置き換え、マークダウン表示の横溢れを直す

### 機能追加

- ホームにワークスペースのダッシュボードを追加 ([#768](https://github.com/koyori-app/task/pull/768))

### 修正

- **frontend**: タスク作成モーダルが本番で 2 列にならない原因のルートコメントを除き、閉じるボタンを右上に置く ([#743](https://github.com/koyori-app/task/pull/743))
- **frontend**: 長い URL とインラインコードの横溢れを防ぐ ([#670](https://github.com/koyori-app/task/pull/670))
- **reviews**: 根の要素と並ぶ template コメントを除き、main の赤を消す ([#747](https://github.com/koyori-app/task/pull/747))

### ドキュメント

- **features**: Drive 仕様書を現在の実装に合わせて改訂する ([#676](https://github.com/koyori-app/task/pull/676))
## [0.1.24](https://github.com/koyori-app/task/compare/v0.1.23...v0.1.24) - 2026-09-16

トークンを作る口の認可を共用のテナント Admin 判定へ寄せる

### 修正

- **auth**: 鍵を作る口を共用の require_tenant_admin へ寄せ、GUI を揃える ([#741](https://github.com/koyori-app/task/pull/741))
## [0.1.23](https://github.com/koyori-app/task/compare/v0.1.22...v0.1.23) - 2026-09-16

レビュー画面の URL 共有・KFM 表示と PAT の自己識別を追加する

### 機能追加

- **auth**: PAT が己を名乗る口を建て、CLI の auth whoami を通す ([#740](https://github.com/koyori-app/task/pull/740))
- コミットメッセージの KEY-N でコミットをタスクにリンクする ([TASK-140](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-140)) ([#721](https://github.com/koyori-app/task/pull/721))
- **backend**: コミット作者を GitHub ログイン名で Task ユーザーに紐づける ([TASK-209](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-209)) ([#722](https://github.com/koyori-app/task/pull/722))
- **frontend**: レビュー指摘の画面で、見ているものを URL に載せる ([#745](https://github.com/koyori-app/task/pull/745))

### 修正

- **frontend**: レビュー指摘の本文を KFM で描く ([#744](https://github.com/koyori-app/task/pull/744))
## [0.1.22](https://github.com/koyori-app/task/compare/v0.1.21...v0.1.22) - 2026-09-14

GitHub Issue の同期をタスクのアクティビティに記録する

### 機能追加

- **tasks**: GitHub Issue同期をアクティビティに記録する ([TASK-201](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-201)) ([#717](https://github.com/koyori-app/task/pull/717))
## [0.1.21](https://github.com/koyori-app/task/compare/v0.1.20...v0.1.21) - 2026-09-14

タスク作成モーダルを 2 列に作り直し、タスク ID のコピーとパンくずの実データ表示を入れる

### 機能追加

- **frontend**: パンくずを実データから組み立てる ([#718](https://github.com/koyori-app/task/pull/718))
- **github**: 利用中の GitHub App インストールを別プロジェクトで再利用できるようにする ([#726](https://github.com/koyori-app/task/pull/726))
- **frontend**: タスク作成モーダルを本文とプロパティの 2 列にする ([TASK-216](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-216)) ([#725](https://github.com/koyori-app/task/pull/725))
- **frontend**: タスク詳細のタスクIDをクリックでコピーできるようにする ([#720](https://github.com/koyori-app/task/pull/720))
## [0.1.20](https://github.com/koyori-app/task/compare/v0.1.19...v0.1.20) - 2026-09-10

Git ホスティング↔タスク連携の仕様を固め、PAT に admin:project スコープを追加する

### 機能追加

- **backend**: PAT に admin:project スコープを追加 ([#716](https://github.com/koyori-app/task/pull/716))

### ドキュメント

- **features**: Git ホスティング↔タスク連携の仕様を PR 実体表 + ホスト中立モデルに改訂 ([#669](https://github.com/koyori-app/task/pull/669))
## [0.1.19](https://github.com/koyori-app/task/compare/v0.1.18...v0.1.19) - 2026-09-10

サブタスクと複数の完了ステータスを入れ、テナント設定とタスク一覧の並べ替えを整える

### 機能追加

- **workspace**: 完了ステータスを複数持てるようにする ([#714](https://github.com/koyori-app/task/pull/714))
- **frontend**: テナントの設定とメンバー管理の画面を足す ([#689](https://github.com/koyori-app/task/pull/689))

### 修正

- **frontend**: ヘッダーのスクロールとListの表示順を修正 ([#711](https://github.com/koyori-app/task/pull/711))

### その他

- [TASK-197](https://task.koyori.app/koyori/projects/TASK/tasks/TASK-197) サブタスクの作成と表示に対応 ([#715](https://github.com/koyori-app/task/pull/715))
- List表示の列ヘッダーからタスクを並べ替えられるようにする ([#712](https://github.com/koyori-app/task/pull/712))
## [0.1.18](https://github.com/koyori-app/task/compare/v0.1.17...v0.1.18) - 2026-09-08

認証方法を設定画面から管理できるようにし、担当者の指定と CLI のタスク操作を広げる

### 機能追加

- **cli**: タスクの一覧・検索・作成・更新で API の項目を扱えるようにする ([#687](https://github.com/koyori-app/task/pull/687))
- **frontend**: 作成モーダルで担当者を指定できるようにする ([#707](https://github.com/koyori-app/task/pull/707))
- **workspace**: パスワードと OAuth 連携を認証方法として設定画面から管理する ([#690](https://github.com/koyori-app/task/pull/690))
## [0.1.17](https://github.com/koyori-app/task/compare/v0.1.16...v0.1.17) - 2026-09-07

プロジェクトにだけ参加する客分を通し、Drive のプロジェクト境界と ACL を一貫させる

### 機能追加

- **backend**: project にだけ参加する客分（project-only guest）を一級で通す ([#688](https://github.com/koyori-app/task/pull/688))
- **backend**: テナントに入れずにプロジェクトへ直接招けるようにする ([#709](https://github.com/koyori-app/task/pull/709))

### 修正

- **backend**: Drive のプロジェクトフォルダ境界と ACL を一貫させる ([#679](https://github.com/koyori-app/task/pull/679))
- **frontend**: 作成モーダルを開き直したとき前回の成功表示が残るのを直す ([#663](https://github.com/koyori-app/task/pull/663))
## [0.1.16](https://github.com/koyori-app/task/compare/v0.1.15...v0.1.16) - 2026-09-06

タスク一覧に List 表示とコードブロックの装飾を足し、一覧のページングと CLI の候補表示を整える

### 機能追加

- **frontend**: タスク一覧の表示状態をリロード・戻りで保つ ([#680](https://github.com/koyori-app/task/pull/680))
- **frontend**: コードブロックへ帯・複写・行番号・横スクロールの枠を足す（[#683](https://github.com/koyori-app/task/issues/683) を解決） ([#684](https://github.com/koyori-app/task/pull/684))
- **frontend**: タスク一覧に List 表示を足し、詳細をオーバーレイにする ([#682](https://github.com/koyori-app/task/pull/682))
- **frontend**: テナントとアカウントを専用ヘッダーへ移し、設定のアイコンを分ける ([#674](https://github.com/koyori-app/task/pull/674))
- **cli**: 名前で指定する値の候補が分かるようにする ([#666](https://github.com/koyori-app/task/pull/666))

### 修正

- **backend**: Drive 公開共有 API の二重 prefix を直す ([#678](https://github.com/koyori-app/task/pull/678))
- **backend**: テナント所属欠落の 403 に理由を名指しさせる ([#685](https://github.com/koyori-app/task/pull/685))
- **frontend**: 分割ビューの説明を KFM で描画する ([#677](https://github.com/koyori-app/task/pull/677))
## [0.1.15](https://github.com/koyori-app/task/compare/v0.1.14...v0.1.15) - 2026-09-04

公開イメージに署名を添え、タスクの優先度編集とサイドバーの遷移を直す

### 機能追加

- **frontend**: サイドバーからレビューページへ行けるようにする ([#658](https://github.com/koyori-app/task/pull/658))
- **frontend**: 作成後のタスクの優先度を変えられるようにする ([#665](https://github.com/koyori-app/task/pull/665))
- **ci**: 公開するコンテナイメージへ cosign の keyless 署名を添える（[#673](https://github.com/koyori-app/task/issues/673) を解決） ([#675](https://github.com/koyori-app/task/pull/675))

### 修正

- **frontend**: 一覧のクリックが広い画面でも詳細ページへ飛ぶのを直す ([#668](https://github.com/koyori-app/task/pull/668))
- **frontend**: スマホでナビから遷移したらサイドバーを閉じる ([#664](https://github.com/koyori-app/task/pull/664))
- **backend**: PAT 発行の scopes に最小 1 件の検証を付ける（[#633](https://github.com/koyori-app/task/issues/633) を解決） ([#681](https://github.com/koyori-app/task/pull/681))
## [0.1.14](https://github.com/koyori-app/task/compare/v0.1.13...v0.1.14) - 2026-09-03

説明欄を markdown エディタにし、タスク一覧のタップ判定を直す

### 機能追加

- **cli**: リリース配布物へ cosign の keyless 署名を添える（[#653](https://github.com/koyori-app/task/issues/653) を解決） ([#672](https://github.com/koyori-app/task/pull/672))
- **cli**: タスクの本文をコマンドから渡せるようにする ([#661](https://github.com/koyori-app/task/pull/661))
- **frontend**: 説明欄を CodeMirror 製の markdown エディタにする ([#671](https://github.com/koyori-app/task/pull/671))

### 修正

- **frontend**: トークン発行画面にレビュー系スコープを出す ([#662](https://github.com/koyori-app/task/pull/662))
- **frontend**: タスク一覧のどこをタップしても一番下のタスクが開くのを直す ([#660](https://github.com/koyori-app/task/pull/660))
## [0.1.13](https://github.com/koyori-app/task/compare/v0.1.12...v0.1.13) - 2026-09-02

CLI を Rust 製に置き換え、API プロキシのリダイレクト追跡を直す

### 機能追加

- **cli**: CLI を Rust 製に置き換える（[#650](https://github.com/koyori-app/task/issues/650) を解決） ([#651](https://github.com/koyori-app/task/pull/651))
- **cli**: タグ push で CLI のバイナリをリリースする（[#649](https://github.com/koyori-app/task/issues/649) を解決） ([#654](https://github.com/koyori-app/task/pull/654))

### 修正

- **frontend**: API プロキシが backend のリダイレクトを追わないようにする ([#655](https://github.com/koyori-app/task/pull/655))
## [0.1.12](https://github.com/koyori-app/task/compare/v0.1.11...v0.1.12) - 2026-09-02

GitHub 連携のリポジトリ選択トークンを取り落とさないようにする

### 修正

- **frontend**: GitHub 連携のリポジトリ選択トークンを取り落とさないようにする ([#652](https://github.com/koyori-app/task/pull/652))
## [0.1.10](https://github.com/koyori-app/task/compare/v0.1.9...v0.1.10) - 2026-09-01

v0.1.10 レビュー指摘の CLI と画面を追加し、改行コードを LF に固定

- レビュー指摘の CLI（[#626](https://github.com/koyori-app/task/issues/626)。submit / list / rounds / resolve / summary。
  summary は未レビュー・未解決・HEAD 不一致・連携なしで非 0 終了するゲート）
- レビュー指摘の画面（[#627](https://github.com/koyori-app/task/issues/627)。PR 一覧・指摘一覧・状態遷移・ラウンドの起票。
  マージ可否は鮮度と連携の有無で降格する 6 値）
- 改行コードを LF に固定し既存ファイルを正規化（[#586](https://github.com/koyori-app/task/issues/586)。.gitattributes と
  .git-blame-ignore-revs を追加。内容は不変）

### 機能追加

- レビュー指摘の CLI コマンドを追加する ([#626](https://github.com/koyori-app/task/pull/626))
- レビュー指摘の画面を追加する ([#627](https://github.com/koyori-app/task/pull/627))
## [0.1.9](https://github.com/koyori-app/task/compare/v0.1.8...v0.1.9) - 2026-08-31

v0.1.9 レビュー指摘機能・プロジェクトメンバー管理・パーソナルアクセストークンを追加

- レビュー指摘の基盤（[#623](https://github.com/koyori-app/task/issues/623) / [#624](https://github.com/koyori-app/task/issues/624) / [#625](https://github.com/koyori-app/task/issues/625)。仕様・API・GitHub 要約コメントの更新ジョブ）
- プロジェクトメンバー管理 UI（[#620](https://github.com/koyori-app/task/issues/620)。最後の Admin を守る直列化込み）
- パーソナルアクセストークンの発行・一覧（[#566](https://github.com/koyori-app/task/issues/566) / [#618](https://github.com/koyori-app/task/issues/618)）
- 同じ GitHub インストールを複数プロジェクトで使えるように（[#594](https://github.com/koyori-app/task/issues/594) / [#595](https://github.com/koyori-app/task/issues/595)）
- OpenAPI の operationId の一意性を修正（[#621](https://github.com/koyori-app/task/issues/621)）
- Forgejo CI の整備（[#631](https://github.com/koyori-app/task/issues/631)）

### 機能追加

- **github**: 連携するリポジトリをインストール後に選べるようにする（[#594](https://github.com/koyori-app/task/issues/594) を解決） ([#595](https://github.com/koyori-app/task/pull/595))
- パーソナルアクセストークンの発行画面を追加する ([#566](https://github.com/koyori-app/task/issues/566)) ([#618](https://github.com/koyori-app/task/pull/618))
- レビュー指摘管理の API を実装する ([#624](https://github.com/koyori-app/task/pull/624))
- レビュー要約を PR コメントへ反映するジョブを追加する ([#625](https://github.com/koyori-app/task/pull/625))
- プロジェクトメンバー管理 UI を実装する ([#317](https://github.com/koyori-app/task/issues/317)) ([#620](https://github.com/koyori-app/task/pull/620))

### 修正

- OpenAPI の operationId 重複を解消し、重複検知テストを追加する ([#621](https://github.com/koyori-app/task/pull/621))

### ドキュメント

- レビュー指摘管理の仕様書を追加する ([#623](https://github.com/koyori-app/task/pull/623))
## [0.1.8](https://github.com/koyori-app/task/compare/v0.1.7...v0.1.8) - 2026-08-27

v0.1.8 プロフィール編集・タスクコメント・KFM 本文表示・GitHub Issue 取り込み UI を追加

- プロフィール編集画面（[#581](https://github.com/koyori-app/task/issues/581)）
- タスク詳細のコメント UI（[#597](https://github.com/koyori-app/task/issues/597)）
- 課題本文の KFM 表示（[#580](https://github.com/koyori-app/task/issues/580) / [#583](https://github.com/koyori-app/task/issues/583) / [#596](https://github.com/koyori-app/task/issues/596)。GFM・alerts・コード着色・mermaid）
- GitHub Issue の取り込みを連携セクションから開始（[#590](https://github.com/koyori-app/task/issues/590)）
- タスク一覧のラベル列と作成ダイアログのラベル選択（[#538](https://github.com/koyori-app/task/issues/538)）

### 機能追加

- **backend**: ラベル変更の labels_changed アクティビティ記録 ([#536](https://github.com/koyori-app/task/pull/536))
- **backend**: 一括更新に remove_label_ids を追加 ([#537](https://github.com/koyori-app/task/pull/537))
- **frontend**: 一覧のラベル列と作成ダイアログのラベル選択 ([#538](https://github.com/koyori-app/task/pull/538))
- **frontend**: KFM Phase 1 レンダラ（GFM・alerts・安全 core） ([#580](https://github.com/koyori-app/task/pull/580))
- **frontend**: KFM のコードブロックを starry-night で着色する ([#584](https://github.com/koyori-app/task/pull/584))
- **frontend**: KFM に mermaid の図を入れる（client 描画・状態で待てる） ([#587](https://github.com/koyori-app/task/pull/587))
- **frontend**: 課題本文を KFM で描画する ([#596](https://github.com/koyori-app/task/pull/596))
- **frontend**: タスク詳細にコメント UI を追加する ([#597](https://github.com/koyori-app/task/pull/597))
- **frontend**: GitHub Issue の取り込みを連携セクションから開始できるようにする（[#589](https://github.com/koyori-app/task/issues/589) を解決） ([#590](https://github.com/koyori-app/task/pull/590))
- **frontend**: プロフィール編集画面を追加する（[#576](https://github.com/koyori-app/task/issues/576) を解決） ([#581](https://github.com/koyori-app/task/pull/581))

### 修正

- **frontend**: scope 付き描画で footnote-label も scope 付きにする ([#588](https://github.com/koyori-app/task/pull/588))
- **frontend**: CSS 契約の免除を機械照合へ変える ([#601](https://github.com/koyori-app/task/pull/601))
## [0.1.6](https://github.com/koyori-app/task/compare/v0.1.5...v0.1.6) - 2026-08-20

v0.1.6

### 機能追加

- タスクへのラベル付与（詳細画面での表示・付け外し） ([#534](https://github.com/koyori-app/task/pull/534))
- タスク一覧のラベルフィルタ ([#535](https://github.com/koyori-app/task/pull/535))
- **backend**: GitHub Issue の継続インポートと双方向同期を追加する（[#570](https://github.com/koyori-app/task/issues/570) を解決） ([#578](https://github.com/koyori-app/task/pull/578))

### 修正

- **frontend**: サインインのメール形式検証を入力に追従させる（[#571](https://github.com/koyori-app/task/issues/571) を解決） ([#574](https://github.com/koyori-app/task/pull/574))

### ドキュメント

- フロントエンドを Vike + Vue と正しく書く ([#582](https://github.com/koyori-app/task/pull/582))
## [0.1.4](https://github.com/koyori-app/task/compare/v0.1.3...v0.1.4) - 2026-08-19

v0.1.4 テナントメンバー機能を追加

### 機能追加

- **backend**: テナントにメンバーを持たせる（[#568](https://github.com/koyori-app/task/issues/568)、[#572](https://github.com/koyori-app/task/issues/572) を解決） ([#575](https://github.com/koyori-app/task/pull/575))
## [0.1.0](https://github.com/koyori-app/task/releases/tag/v0.1.0) - 2026-08-18

v0.1.0 初回リリース

### 機能追加

- バックエンドにSentryをセットアップ ([#7](https://github.com/koyori-app/task/pull/7))
- **backend**: 認証周りの実装 ([#5](https://github.com/koyori-app/task/pull/5))
- **backend**: support smtp ([#11](https://github.com/koyori-app/task/pull/11))
- **backend**: メール認証を行えるように ([#13](https://github.com/koyori-app/task/pull/13))
- add renovate ([#20](https://github.com/koyori-app/task/pull/20))
- **backend**: プロジェクトとテナントを追加 ([#19](https://github.com/koyori-app/task/pull/19))
- **front-vike**: vike版フロントエンド ([#4](https://github.com/koyori-app/task/pull/4))
- **backend**: PAT ([#25](https://github.com/koyori-app/task/pull/25))
- **drive**: add drive feature (Phase A — backend) ([#32](https://github.com/koyori-app/task/pull/32))
- front auth pages ([#47](https://github.com/koyori-app/task/pull/47))
- **tasks**: タスクコア機能を実装 ([#1](https://github.com/koyori-app/task/issues/1)) ([#40](https://github.com/koyori-app/task/pull/40))
- **backend**: admin flag ([#41](https://github.com/koyori-app/task/pull/41))
- **auth**: implement OAuth login ([#43](https://github.com/koyori-app/task/pull/43))
- **auth**: implement 2FA (TOTP) ([#45](https://github.com/koyori-app/task/pull/45))
- **auth**: implement password reset ([#42](https://github.com/koyori-app/task/pull/42))
- **tasks**: implement GitHub App wave 0 ([#44](https://github.com/koyori-app/task/pull/44))
- **auth**: implement Passkeys (WebAuthn) ([#46](https://github.com/koyori-app/task/pull/46))
- **frontend**: add Vitest unit test project with happy-dom ([#75](https://github.com/koyori-app/task/pull/75))
- **tasks**: implement sprints ([#78](https://github.com/koyori-app/task/pull/78))
- add tanstack query ([#104](https://github.com/koyori-app/task/pull/104))
- **tasks**: implement collaboration ([#77](https://github.com/koyori-app/task/pull/77))
- **tasks**: implement time-tracking ([#76](https://github.com/koyori-app/task/pull/76))
- openapi vue query（[#112](https://github.com/koyori-app/task/issues/112) を解決） ([#110](https://github.com/koyori-app/task/pull/110))
- setup pinia ([#114](https://github.com/koyori-app/task/pull/114))
- **front**: auth forms ([#134](https://github.com/koyori-app/task/pull/134))
- **front**: add vitest coverage CI for pull requests ([#137](https://github.com/koyori-app/task/pull/137))
- **custom-fields**: カスタムフィールド機能実装 ([#108](https://github.com/koyori-app/task/pull/108))
- feat(notifications): 通知・ウォッチャー機能実装 ([#141](https://github.com/koyori-app/task/pull/141))
- **my-tasks**: My Tasks バックエンド実装 ([#142](https://github.com/koyori-app/task/pull/142))
- ログインとアカウント作成（[#136](https://github.com/koyori-app/task/issues/136) を解決） ([#155](https://github.com/koyori-app/task/pull/155))
- enhance task table view mock ([#157](https://github.com/koyori-app/task/pull/157))
- **frontend**: add TanStack Devtools DX spike ([#159](https://github.com/koyori-app/task/pull/159))
- **auth**: メール未認証時の案内画面を追加 ([#195](https://github.com/koyori-app/task/pull/195))
- **tasks**: search, bulk, saved views, and attachments ([#105](https://github.com/koyori-app/task/pull/105))
- precommit fmt workspace ([#203](https://github.com/koyori-app/task/pull/203))
- zxcvbn v4 migration（[#189](https://github.com/koyori-app/task/issues/189) を解決） ([#204](https://github.com/koyori-app/task/pull/204))
- vite devtools setup ([#245](https://github.com/koyori-app/task/pull/245))
- **backend**: TaskResponse にユーザー情報(作成者・担当者)を内蔵する（[#271](https://github.com/koyori-app/task/issues/271) を解決） ([#275](https://github.com/koyori-app/task/pull/275))
- **backend**: CSRF Origin検査でPAT経路をスキップする（[#17](https://github.com/koyori-app/task/issues/17) を解決） ([#280](https://github.com/koyori-app/task/pull/280))
- **frontend**: パスワード再設定フローの UI を実装する（[#284](https://github.com/koyori-app/task/issues/284) を解決） ([#285](https://github.com/koyori-app/task/pull/285))
- **frontend**: implement real API for task table page ([#244](https://github.com/koyori-app/task/pull/244))
- **frontend**: connect tenant switcher to API（[#305](https://github.com/koyori-app/task/issues/305) を解決） ([#332](https://github.com/koyori-app/task/pull/332))
- **frontend**: タスク詳細ハブ（増分1: 詳細表示・一覧遷移・状態変更）（[#307](https://github.com/koyori-app/task/issues/307)、[#308](https://github.com/koyori-app/task/issues/308)、[#310](https://github.com/koyori-app/task/issues/310) を解決） ([#337](https://github.com/koyori-app/task/pull/337))
- e2e foundation ([#111](https://github.com/koyori-app/task/pull/111))
- **frontend**: 登録成功表示にパスワード再設定への導線を追加する（[#135](https://github.com/koyori-app/task/issues/135) を解決） ([#345](https://github.com/koyori-app/task/pull/345))
- **frontend**: connect project nav to the projects API（[#306](https://github.com/koyori-app/task/issues/306) を解決） ([#349](https://github.com/koyori-app/task/pull/349))
- **frontend**: create tasks from the project view ([#350](https://github.com/koyori-app/task/pull/350))
- **frontend**: focus My Tasks on assigned tasks（[#359](https://github.com/koyori-app/task/issues/359) を解決） ([#360](https://github.com/koyori-app/task/pull/360))
- **frontend**: プロジェクトの作成・編集・削除（デザイン準拠のページ + サイドバー導線）（[#365](https://github.com/koyori-app/task/issues/365)、[#369](https://github.com/koyori-app/task/issues/369) を解決） ([#366](https://github.com/koyori-app/task/pull/366))
- **frontend**: edit and delete tasks from the detail hub（[#309](https://github.com/koyori-app/task/issues/309) を解決） ([#351](https://github.com/koyori-app/task/pull/351))
- **frontend**: サイドバーを整理しプロジェクト展開サブナビを導入（[#376](https://github.com/koyori-app/task/issues/376) を解決） ([#377](https://github.com/koyori-app/task/pull/377))
- **frontend**: connect server-side task search UI（[#316](https://github.com/koyori-app/task/issues/316) を解決） ([#355](https://github.com/koyori-app/task/pull/355))
- **frontend**: プロジェクト設定に連携セクション（GitHub 連携）を追加 ([#382](https://github.com/koyori-app/task/pull/382))
- **frontend**: プロジェクト設定にラベルセクションを追加 ([#383](https://github.com/koyori-app/task/pull/383))
- **frontend**: プロジェクト設定にカスタムフィールドセクションを追加 ([#384](https://github.com/koyori-app/task/pull/384))
- add workflow statuses editor to project settings (v1)（[#370](https://github.com/koyori-app/task/issues/370) を解決） ([#388](https://github.com/koyori-app/task/pull/388))
- **frontend**: タスク一覧に詳細の分割ビューを追加 ([#444](https://github.com/koyori-app/task/pull/444))
- **backend**: ドライブファイルの本文編集エンドポイントを追加する（[#445](https://github.com/koyori-app/task/issues/445) を解決） ([#447](https://github.com/koyori-app/task/pull/447))
- GitLab を用いた OAuth ログインを追加する（[#451](https://github.com/koyori-app/task/issues/451) を解決） ([#452](https://github.com/koyori-app/task/pull/452))

### 修正

- **front-vike**: fix static plugin and optimizeDeps followup ([#24](https://github.com/koyori-app/task/pull/24))
- **frontend**: Vite dev serverにAPIプロキシを追加してCORSを回避 ([#64](https://github.com/koyori-app/task/pull/64))
- **renovate**: group all vite-plus family packages together ([#74](https://github.com/koyori-app/task/pull/74))
- **auth**: Input の :value/:input を :model-value/:update:model-value に修正 ([#194](https://github.com/koyori-app/task/pull/194))
- **backend**: tasks-extensions レビュー指摘対応（FK整合・updated_at・ACLテスト） ([#199](https://github.com/koyori-app/task/pull/199))
- guard prehydration form submits ([#158](https://github.com/koyori-app/task/pull/158))
- **frontend**: resolve lint errors ([#239](https://github.com/koyori-app/task/pull/239))
- コードレビュー指摘の一括修正（board 認証・CSRF・プレースホルダバグ他） ([#272](https://github.com/koyori-app/task/pull/272))
- **backend**: メール認証トークンをジョブペイロードから排除し Redis のみに保持 ([#273](https://github.com/koyori-app/task/pull/273))
- **backend**: admin_tenants の ? プレースホルダ未変換を修正 ([#277](https://github.com/koyori-app/task/pull/277))
- **github**: derive_keyをHKDF-SHA256に置き換える（[#66](https://github.com/koyori-app/task/issues/66) を解決） ([#279](https://github.com/koyori-app/task/pull/279))
- **backend**: アカウント登録のemail enumerationを防ぐ（[#26](https://github.com/koyori-app/task/issues/26) を解決） ([#281](https://github.com/koyori-app/task/pull/281))
- **backend**: POST /v1/tenants の OpenAPI に 409 Conflict を宣言する（[#336](https://github.com/koyori-app/task/issues/336) を解決） ([#338](https://github.com/koyori-app/task/pull/338))
- **frontend**: マイタスクページで tenant display_id を UUID に解決する ([#357](https://github.com/koyori-app/task/pull/357))
- **backend**: create_project で既定ワークフローステータスを seed する（[#368](https://github.com/koyori-app/task/issues/368) を解決） ([#372](https://github.com/koyori-app/task/pull/372))
- **backend**: GitHub callback の戻り先を実在する frontend ルートに修正 ([#386](https://github.com/koyori-app/task/pull/386))
- **backend**: job クレートの sqlx 直接依存を撤廃する ([#446](https://github.com/koyori-app/task/pull/446))
- **storybook**: SignUpForm と SignInForm のストーリーが autosize で幅崩れするのを防ぐ ([#440](https://github.com/koyori-app/task/pull/440))
- **backend**: アップロードされた HTML が同一オリジンで実行される問題を修正 ([#510](https://github.com/koyori-app/task/pull/510))
- **backend**: セッション専用エクストラクタが Bearer 付きリクエストを拒否するよう統一 ([#532](https://github.com/koyori-app/task/pull/532))
- **backend**: テナントレベルのドライブファイルが未認証で取得できる問題を修正 ([#522](https://github.com/koyori-app/task/pull/522))
- **frontend**: サインインの 403 を一律メール未認証と誤判定する問題を修正 ([#533](https://github.com/koyori-app/task/pull/533))

### 性能

- **backend**: dev ビルド高速化 — Cargo profile チューニング / sccache / sea-orm 不要 feature 削除 ([#152](https://github.com/koyori-app/task/pull/152))
- **backend**: dev ビルド高速化 — profile チューニング・sccache 導入・sea-orm debug-print 削除 ([#154](https://github.com/koyori-app/task/pull/154))
- **storage**: aws-sdk-s3 を object_store に置き換えてビルド時間を短縮 ([#153](https://github.com/koyori-app/task/pull/153))

### リファクタリング

- **frontend**: openapi-generator-cli を openapi-typescript + openapi-fetch に移行 ([#101](https://github.com/koyori-app/task/pull/101))
- **front**: clientOnlyは非推奨関数なので、テンプレート側でClientOnlyを使うように ([#193](https://github.com/koyori-app/task/pull/193))
- move DTOs from handlers to dedicated payload module ([#201](https://github.com/koyori-app/task/pull/201))
- SeaORM エンティティをスキーマファースト運用へ移行 ([#202](https://github.com/koyori-app/task/pull/202))
- **backend**: entity を独立クレートへ分離 ([#151](https://github.com/koyori-app/task/issues/151) Phase 1) ([#242](https://github.com/koyori-app/task/pull/242))
- **workspace**: extract common crate ([#151](https://github.com/koyori-app/task/issues/151) Phase 2) ([#267](https://github.com/koyori-app/task/pull/267))
- **workspace**: payload クレートへ DTO を切り出し ([#151](https://github.com/koyori-app/task/issues/151) Phase 3) ([#276](https://github.com/koyori-app/task/pull/276))
- **workspace**: service / job / handler クレートへ分割 ([#151](https://github.com/koyori-app/task/issues/151) Phase 4) ([#278](https://github.com/koyori-app/task/pull/278))
- **backend**: quick-capture API を撤去（[#363](https://github.com/koyori-app/task/issues/363) を解決） ([#364](https://github.com/koyori-app/task/pull/364))
- **frontend**: migrate CreateTenantDialog to shadcn-vue dialog wrapper ([#378](https://github.com/koyori-app/task/pull/378))
- **backend**: GitHub 連携を github-integration クレートに切り出し ([#448](https://github.com/koyori-app/task/pull/448))
- **backend**: reorder_statuses をトランザクション＋FOR UPDATE ロック化し N+1 を解消 ([#450](https://github.com/koyori-app/task/pull/450))
- **backend**: OAuth と GitHub App 連携を auth-core クレート群へ切り出す ([#454](https://github.com/koyori-app/task/pull/454))

### ドキュメント

- 仕様書を追加 ([#38](https://github.com/koyori-app/task/pull/38))
- 実装順序・並行実行判断表を追加 ([#39](https://github.com/koyori-app/task/pull/39))
- ドキュメントをretypeに ([#48](https://github.com/koyori-app/task/pull/48))
