---
title: マイグレーション
description: SeaORM エンティティをスキーマファーストで運用するためのマイグレーション手順とエンティティ再生成の流れ
updated: 2026-12-11
sidebar:
  order: 1
---

バックエンドの DB スキーマとエンティティはスキーマファーストで運用する。

- スキーマの定義元は `apps/backend/migration` crate（SQL マイグレーション）である。
- エンティティ（`apps/backend/crates/entity/src/_generated/`）は手書きせず、稼働中の DB から `sea-orm-cli` で生成する。
- マイグレーション crate は backend のワークスペースから除外した独立 crate である（`apps/backend/Cargo.toml` の `exclude`）。そのため、backend がコンパイルエラーでもマイグレーションを実行できる。

初期スキーマは `migration/src/m20261210120000_initial_schema.rs` と、それが流す `m20261210120000_initial_schema.sql` にまとまっている。以降の変更は増分マイグレーションとして同じディレクトリに並べる。

## マイグレーションの実行

`apps/backend/migration` で実行する。接続先は環境変数 `DATABASE_URL` で渡す。`apps/backend/.env` の `database_url`（小文字）は backend と再生成スクリプトが読むもので、この CLI には渡らない。

```sh
cd apps/backend/migration
export DATABASE_URL=postgresql://task:task@localhost:5432/task

# 未適用のマイグレーションを全適用
cargo run -- up

# 全テーブルを DROP してから再適用（開発 DB 専用）
cargo run -- fresh

# 直近のマイグレーションをロールバック
cargo run -- down

# 適用状況を確認
cargo run -- status
```

Docker Compose では `migration` サービスが `/app/run-migration.sh` を実行し、`up` だけを行う。

backend を起動する前に `up` を流す。backend はスキーマを作らないので、`up` の前に起動すると新しい表が無く、その表を読むクエリが失敗する。Compose の順序（`migration` が成功してから backend）なら手で何もしなくてよい。

> [!WARNING]
> `fresh` は全テーブルを DROP し、`refresh` と `reset` は全マイグレーションをロールバックする。どれもデータを失う操作なので、本番や共有の DB には流さず、捨ててよい DB に向けて実行する。
> 初期スキーマの `down` はエラーを返すので、`down` / `refresh` / `reset` は初期スキーマまで戻る所で止まる。作り直すなら `fresh` を使う。
> `fresh` は `apalis` スキーマ（ジョブの表と、apalis の適用記録 `apalis._sqlx_migrations`）には触れない。apalis-postgres 1.0.0-rc.8 以前では、適用記録が `public` にあったので `fresh` で消え、backend が `42P06`（schema "apalis" already exists）で起動できなくなったが、1.0.0-rc.9 以降では起きない。Compose で初期化するときは `docker compose run --rm migration /app/migration fresh` を手動で実行する。

## 畳む前の DB からの引き継ぎ

TASK-698 で、それまでのマイグレーション 54 本を初期スキーマ 1 本に畳んだ。畳む前の版で作った DB は、適用記録（`seaql_migrations`）に畳む前の 54 本の名前を持つ。

CLI は `fresh` 以外のコマンドの前に適用記録を確かめる。

- 畳む前の 54 本が全部在れば、記録を畳んだ後の 2 本（`m20261117000000_apalis_migration_history_schema` と `m20261210120000_initial_schema`）に置き換える。置き換えは 1 つのトランザクションで行い、表の定義とデータには触れない。
- 記録が今の `Migrator` に並ぶ版だけの DB（空の DB、置き換え済みの DB、その後の増分マイグレーションを適用した DB）では何もしない。
- 畳む前の記録が一部だけ在る DB と、今の `Migrator` に無い記録が在る DB は、何も変えずにエラーで終わる。Compose では `migration` サービスが失敗し、backend は起動しない。

既存の環境は、畳む直前の版（TASK-697 を含む版）で `up` を済ませてから、畳んだ後の版へ上げる。済ませていない DB がエラーになったら、畳む直前の版へ戻して `up` を流し、上げ直す。開発用の DB は `fresh` で作り直してよい。

畳んだ後の版から畳む前の版へは、マイグレーションでは戻せない。置き換えた適用記録を畳む前の版の CLI が読めないので、戻すなら上げる前に取った DB のバックアップから戻す。

## apalis の表

ジョブの表（`apalis` スキーマ）は、backend の起動時に apalis-postgres が自分の移行で作る。SeaORM のマイグレーションには入れない。

apalis-postgres 1.0.0-rc.9 から、その適用記録は `public._sqlx_migrations` ではなく `apalis._sqlx_migrations` に置く。1.0.0-rc.8 以前の版で作った DB は、新しい版の backend を起動する前に、記録の移動と、最初の移行のチェックサムの付け替えが要る。これは SeaORM のマイグレーション `m20261117000000_apalis_migration_history_schema` が行う。`migration` サービスが `up` を終えてから backend を起動する Compose の順序では、手で何もしなくてよい。

- `public._sqlx_migrations` に apalis の最初の移行（version 20220530084123）の記録が在る DB だけを対象にする。他の物が同じ名前の表を使っていても、その version が無ければ触らない。
- 新しい DB と、既に移し終えた DB では何もしない。
- 移す前に新しい版の backend を起動して、空の `apalis._sqlx_migrations` ができてしまった DB も、その表を捨ててから移す。両方に記録の行が在る時は、どちらも壊さずに失敗する。
- `down` は元へ戻さない。apalis-postgres を 1.0.0-rc.8 以前へ戻す時は、apalis-postgres の README の「Upgrading to 1.0」の逆の手順を手で行う。

新しい版の apalis-postgres の移行は、`hstore` 拡張（`CREATE EXTENSION IF NOT EXISTS hstore`）を作る。DB の利用者に、その権限が要る。

終わったジョブの行は、backend の起動直後とその後 24 時間ごとに掃除する（`job::apalis_job_retention`）。全キューを対象に、完了した行は終わってから 7 日（168 時間）、打ち切りの行と試行回数を使い切った失敗の行は 30 日（720 時間）を超えたら消す。待ち・実行中の行と、試行回数の残る失敗の行は消さない。失敗の原因（`last_result`）を追えるのもこの期間で、消えた行は管理画面（apalis board）の一覧と件数からも消える。

## エンティティの再生成

スキーマを変更したら、対象テーブルのエンティティを再生成する。

```sh
# カンマ区切りでテーブル名を渡す
scripts/seaorm_generate.sh tasks,sprints
```

このスクリプトは内部で次の二つを行う。

1. `sea-orm-cli generate entity` で `apps/backend/crates/entity/src/_generated/` に生成物を出力する
2. `scripts/seaorm_postprocess.sh` を実行して、生成物に型を付け直す

接続先はスクリプトが `apps/backend/.env` の `database_url` から読み込む。

### postprocess が再適用する内容

`sea-orm-cli` は varchar 列を `String`、json 列を `Json` として出力するので、ドメイン型へ戻す処理を後から当てる。処理は冪等で、再実行しても変わらない。

| テーブル | 列 | 付け直す型 |
|----------|----|-----------|
| `tasks` | `priority` | `TaskPriority` |
| `project_statuses` | `category` | `StatusCategory` |
| `project_custom_fields` | `field_type` | `CustomFieldType` |
| `sprints` | `status` | `SprintStatus` |
| `project_members` | `role` | `ProjectRole` |
| `tenant_members` | `role` | `TenantRole` |
| `drive_files` | `storage_type` | `StorageType` |
| `drive_folder_shares` | `permission` | `SharePermission` |
| `users` | `account_kind` | `AccountKind` |
| `webhooks` | `format` | `WebhookFormat` |
| `forge_pull_requests` | `state` | `PullRequestState` |
| `forge_pull_request_links` | `source` | `LinkSource` |
| `forge_pull_request_roles` | `role` | `PullRequestRole` |
| `task_attachments` | `source` | `AttachmentSource` |
| `oauth_tokens` | `kind` | `TokenKind` |
| `project_task_views` | `view_type` | `ViewType` |
| `github_issue_links` | `github_state` | `IssueState` |
| `reactions` | `target_type` | `TargetType` |
| `audit_logs` | `actor_type` | `ActorType` |
| `personal_tokens` | `scopes` | `ScopeList` |

型の付け直しのほかに、次の修正も行う。

- `drive_files` / `drive_folder_shares` は独自の `ActiveModelBehavior`（CHECK 制約の検証）を持つので、生成された既定の実装を削除して impl の衝突を避ける。
- `sprints.project_id` は、`sea-orm-cli` が誤検出する単一列 unique を除去する。単一列の unique にすると、1 プロジェクトに 1 スプリントしか作れなくなるためである。
- `projects` は、既定のステータスを指す複合の外部キー 2 本から生成される `belongs_to` を除去する。既存の `has_many project_statuses` と重なるためである。既定は `service::statuses` のヘルパーで引く。
- `project_statuses` は、その外部キーの参照先 UNIQUE `(project_id, id)` を拾った `unique_key` を `(project_id, name)` へ戻す。1 列に付けられる `unique_key` は 1 つなので、戻さないと `(project_id, name)` の方が落ちる。

varchar の enum 列や JSON のドメイン型列を新しく追加したら、`scripts/seaorm_postprocess.sh` に対応する `replace` 行を追記する。追記しないと、再生成のたびに `String` / `Json` へ戻る。

## スキーマ変更の手順

1. `apps/backend/migration/src/` に増分マイグレーションを追加する。CHECK 制約、UNIQUE、インデックス、FK の `ON DELETE` まで漏れなく書く。適用済みのマイグレーションは `up` で再実行されないので、初期スキーマを編集しても既存の DB には反映されない。
2. ファイル名は `m<YYYYMMDDhhmmss>_<name>.rs` とする。時刻は既存の最大値より後ろで、main と他のオープン PR のマイグレーションと重ならない値にする。`lib.rs` の `mod` と `Box::new(...)` は時刻順の末尾に足す。
3. 捨ててよい DB で `cargo run -- fresh` を実行し、SQL が通ることを確認する。
4. `scripts/seaorm_generate.sh <変更したテーブル>` でエンティティを再生成する。
5. `_generated/` の差分と、必要なら `scripts/seaorm_postprocess.sh` のマッピングを確認する。
6. `cargo check --workspace --all-targets`（`apps/backend`）で、エンティティとアプリケーションコードの整合を確認する。

## 全文検索インデックス（USE_PG_BIGM）

`tasks` の全文検索インデックスは環境変数 `USE_PG_BIGM` で切り替わる。値が `1`、`true`、`True`、`TRUE` のいずれかなら有効である。

- 有効なときは `pg_bigm` の GIN インデックス（`idx_tasks_title_bigm` / `idx_tasks_description_bigm`）を作成し、`search_vector` 生成列は作らない。マイグレーションは `pg_bigm` の `CREATE EXTENSION` を行わないので、拡張は先に DB へ入れておく。
- それ以外（既定）は、生成列 `search_vector`（`tsvector`）と `idx_tasks_search_vector`（GIN）を作成する。

初期スキーマの適用時の値で生成されるスキーマが変わるので、`fresh` の実行時には `USE_PG_BIGM` の値に注意する。検索ハンドラーも同じ環境変数で検索方法を切り替えるので、マイグレーションと backend で値を揃える。

これとは別に、初期スキーマは `USE_PG_BIGM` に関係なく `pg_trgm` と `idx_tasks_title_trgm` を作成する。DB の `lc_ctype` が `C` だと日本語の trigram が作られないので、初期スキーマはエラーで止まる。UTF-8 のロケールで作った DB を使う。

## スキーマの正

スキーマを決めるのはマイグレーションだけで、backend は起動時にスキーマを触らない。以前は起動時に SeaORM の schema sync を実行していたが、TASK-697 で止めた。

- エンティティとマイグレーションは手で揃える。エンティティの表や列を変えたら、同じ変更でマイグレーションも変える。UNIQUE・CHECK・FK・既定値もマイグレーションが正で、エンティティの `unique` / `unique_key` は DB を変えない。
- 統合テストのハーネスと e2e（`e2e/scripts/start-backend.sh`）は、マイグレーションで DB を作る。食い違いは、その表を読むテストの失敗として出る。
- TASK-697 より前の版の DB は、schema sync と索引の削除で索引 3 件（`labels_project_name_unique`、sync が作った `"idx-labels-labels_project_name_unique"`、`idx_sprints_active_per_project`）がまっさらな DB と食い違っている。TASK-697 を含む版の `up` がこれを揃えるので、その版を経てから上げる（[畳む前の DB からの引き継ぎ](#畳む前の-db-からの引き継ぎ)）。
- `idx_sprints_active_per_project`（`sprints(project_id) WHERE status = 'active'`）は、まっさらな DB にも既存の DB にも在る。「プロジェクトで有効なスプリントは一つ」という規則は、スプリント開始のハンドラーがプロジェクトの行をロックして守り、DB もこのインデックスで守る。
- 部分 UNIQUE インデックス（`CREATE UNIQUE INDEX ... WHERE`）をマイグレーションに足してよい。
- 「テナントと利用者ごとに個人プロジェクトは一つ」という規則は `idx_projects_personal_owner`（`projects(tenant_id, personal_owner_id) WHERE personal_owner_id IS NOT NULL`）が守る。同時の作成は、後の要求が一意制約違反を受けて既存の行を返す。
- 「同じプロバイダー・インスタンスで同じログイン名を持つ接続は一つ」という規則は `idx_oauth_connections_provider_login`（`oauth_connections(provider, instance_url, provider_login) NULLS NOT DISTINCT WHERE provider_login IS NOT NULL`）が守る。`instance_url` が NULL の行どうしも同じインスタンスとして比べる。保存側は `(provider, instance_url)` ごとのアドバイザリロックで付け替えを直列にするので、同時の保存は違反にならない。

## 一意のインデックスを足す版への上げ方

TASK-699 の `m20261210130000_restore_unique_indexes` は、上の 2 本のインデックスを足す。既存の DB では、作る前に重複を確かめる。

- 個人プロジェクトを 2 つ以上持つ利用者がいると、`up` は何も変えずにエラーで止まる。エラーは重複した `tenant_id` / `personal_owner_id` の組を出す。Compose では `migration` サービスが失敗し、backend は起動しない。どちらを残すかは自動で決められないので、残さない方のプロジェクトを削除してから `up` を流し直す。
- 同じログイン名を持つ接続が 2 件以上あると、`updated_at` の最も新しい 1 件に名前を残し、ほかの接続の `provider_login` を NULL にする。接続そのものとトークンには触れない。名前を外した接続は、その利用者の次のログインか、連携一覧の表示で埋め直される。

上げる前に、次の SQL で個人プロジェクトの重複を確かめられる。0 行ならそのまま上げられる。

```sql
SELECT tenant_id, personal_owner_id, count(*)
  FROM projects
 WHERE is_personal = true AND personal_owner_id IS NOT NULL
 GROUP BY tenant_id, personal_owner_id
HAVING count(*) > 1;
```

旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してインデックスを落としてから、旧い版を起こす。流さないと、旧い版の CLI が適用記録にある知らない版で止まり、backend が起動しない。`down` は外したログイン名を戻さない。

## リポジトリの表を足す版への上げ方

TASK-700 の `m20261210140000_forge_repositories` は、`forge_pull_requests`・`forge_commits`・`forge_branch_links`・`forge_integrations` が持っていたリポジトリの列を `forge_repositories` に寄せる。

- `up` は 4 つの表の既存の行からリポジトリの行を作り、各行を `repository_id` で結んでから、元の列を消す。行は消えない。1 本が 1 トランザクションなので、途中で止まれば何も変わらない
- 上げる間は backend を止める。旧い版の backend は、新しいスキーマでは連携の読み書き（Webhook のジョブ、タスクの PR 一覧、連携の設定）が「列が無い」で失敗する。ジョブは再試行されるので、データは壊れない
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` は 4 つの表の列を元の値で戻し、`forge_repositories` を消す。戻した列は表の末尾に付く（列の並び順は戻らない）
- TASK-699 より前の版まで戻すなら `down -n 2` を流す

## レビューを PR 行へ結ぶ版への上げ方

TASK-701 の `m20261210150000_reviews_pull_request_fk` は、`reviews` が持っていた PR を指す列（`host`・`host_url`・`repo_owner`・`repo_name`・`pr_number`）とラウンドに保存した PR 情報（`pr_title`・`pr_author`・`pr_head_sha`・`pr_head_checked_at`）、`integration_id` を消し、`pull_request_id` で `forge_pull_requests` を指す形にする。

- `up` はラウンドの値からリポジトリの行と PR 行を足し、各ラウンドを `pull_request_id` で結び、保存していた題・作者・head を PR 行へ写してから、元の列を消す。ラウンドは消えない。連携の無いラウンドは、4 つの値が空文字列のリポジトリの行に属す PR 行を指す。1 本が 1 トランザクションなので、途中で止まれば何も変わらない
- 上げる間は backend を止める。旧い版の backend は、新しいスキーマではレビューの読み書きと要約ジョブが「列が無い」で失敗する
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` は PR を指す列を元の値で戻す。題・作者・head の列は PR 行の今の値で埋まり、ラウンドごとに違っていた値は戻らない。`up` が足した PR 行とリポジトリの行は残る。戻した列は表の末尾に付く
- TASK-700 より前の版まで戻すなら `down -n 2` を流す


## オーナーを所属行へ移す版への上げ方

TASK-702 の `m20261210160000_tenant_owner_member` は、テナントのオーナーを `tenant_members` の `Owner` の行へ移し、`tenants` の `owner_id`・`owner_department`・`owner_position`・`owner_team` を消す。

- `up` は書く前に、オーナーが BOT のテナントを探す。あればテナントの ID を並べて止まり、何も変えない。`owner_id` を人の利用者へ付け替えてから流し直す
- オーナーが既に所属行を持つテナントは、その行のロールだけを `Owner` に変える。所属（部署・役職・チーム）は行の値のまま残る。この場合の `tenants` の所属 3 列は画面に出ていなかった値なので、移さずに消す
- 所属行の無いオーナーには、`tenants` の所属 3 列を写した `Owner` の行を足す。ほかの所属行は変えない
- `Owner` の行は部分 UNIQUE `idx_tenant_members_owner` で 1 テナントに 1 行に保つ。招待のロールは `tenant_invitations_role_check` で `Owner` を拒む
- 上げる間は backend を止める。旧い版の backend は、新しいスキーマではテナントを読むエンドポイントが「列が無い」で失敗する
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` はオーナーと所属を `tenants` の列へ戻し、`Owner` の行を消す。`up` の前にオーナーが持っていた所属行とそのロールは戻らない（所属は `tenants` の列から読まれるので、表示と権限は変わらない）。戻した列は表の末尾に付く


## ステータスの区分へ移す版への上げ方

TASK-703 の `m20261210170000_status_category` は、`project_statuses` の `is_default`・`is_done_state`・`is_default_done`・`is_review_state`・`is_in_progress_state` を消し、区分 `category` と、`projects` の `default_status_id`・`default_done_status_id` に置き換える。

- `up` が止まる条件は無い。どの組み合わせの行も `todo`・`in_progress`・`review`・`done` のどれかに写る。ステータスとタスクの行は増減しない
- 5 列の値が矛盾した行（完了かつレビュー待ちなど）は `done`、`review`、`in_progress` の順で先に当たった 1 つに寄せる。完了かどうかは変わらない
- 既定のステータスは `is_default` の行を指す。2 行以上あれば並び順が最初の行、無ければ NULL になる
- 既定の完了は、旧い版が選んでいた行（`is_default_done` の完了、無ければ並び順が最初の完了）を指す。完了でない行の `is_default_done` は捨てる
- PR からの自動移動の移動先は、矛盾した行を除いて変わらない。旧い版も、`is_in_progress_state`・`is_review_state` が真の行のうち並び順が最初のものへ移していた。両方が真の行は `review` になり、作業中の移動先ではなくなる。旧い版の API はこの組を 400 で止めていたので、DB を直に書いた行だけが当たる。上げる前に `SELECT count(*) FROM project_statuses WHERE is_in_progress_state AND is_review_state` が 0 であることを確かめ、0 でなければその行のどちらかを偽にしてから上げる
- 上げる間は backend を止める。旧い版の backend は、新しいスキーマではステータスを読むエンドポイントが「列が無い」で失敗する
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` は 5 列を戻す。`is_in_progress_state` と `is_review_state` は、区分ごとに並び順が最初の 1 行だけを真にする。同じ区分の 2 行目以降は、どちらも偽のステータスへ戻る。戻した列は表の末尾に付く

## 種別の列に CHECK を足す版への上げ方

TASK-704 の `m20261210180000_enum_value_checks` は、値の決まっている種別の 9 列に CHECK を足す。entity はこれらの列を enum で読むので、値の外の文字列がある行は読めない。列の型と既存の行は変えない。

| 表 | 列 | 値 |
|---|---|---|
| `forge_pull_requests` | `state` | `open` / `closed` / `merged` / `unknown` |
| `forge_pull_request_links` | `source` | `title` / `body` / `branch` / `manual` |
| `forge_pull_request_roles` | `role` | `implementation` / `mention` |
| `task_attachments` | `source` | `manual` / `body` |
| `oauth_tokens` | `kind` | `access` / `refresh` |
| `project_task_views` | `view_type` | `board` / `list` / `table` |
| `github_issue_links` | `github_state` | `open` / `closed` / `unknown` |
| `reactions` | `target_type` | `task` / `comment` |
| `audit_logs` | `actor_type` | `user` / `system` |

制約の名前は `<表>_<列>_check` である。`users.account_kind` と `webhooks.format` は初めから CHECK を持つので足さない。

- 値の外の文字列がある行があると、`up` は何も変えずにエラーで止まる。エラーは `<表>.<列>` と見つかった値を並べる。行を直してから `up` を流し直す
- `forge_pull_requests.state` はホストの文字列をそのまま保存していた。値の外の行があれば `unknown` に直す。次の PR イベントで埋め直る
- 上げる間は backend を止める。止めずに流すと、検査と制約の追加の間に旧い版が値の外の行を書いたとき、`up` が制約違反で落ちる（同じトランザクションなので制約は 1 本も付かない）。上げた後に旧い版が値の外の状態を書くと、その webhook のジョブが失敗する
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` は 9 本の制約を消す

上げる前に、次の SQL で値の外の行を確かめられる。0 行ならそのまま上げられる。

```sql
SELECT 'forge_pull_requests.state', state FROM forge_pull_requests
 WHERE state NOT IN ('open', 'closed', 'merged', 'unknown')
UNION ALL SELECT 'forge_pull_request_links.source', source FROM forge_pull_request_links
 WHERE source NOT IN ('title', 'body', 'branch', 'manual')
UNION ALL SELECT 'forge_pull_request_roles.role', role FROM forge_pull_request_roles
 WHERE role NOT IN ('implementation', 'mention')
UNION ALL SELECT 'task_attachments.source', source FROM task_attachments
 WHERE source NOT IN ('manual', 'body')
UNION ALL SELECT 'oauth_tokens.kind', kind FROM oauth_tokens
 WHERE kind NOT IN ('access', 'refresh')
UNION ALL SELECT 'project_task_views.view_type', view_type FROM project_task_views
 WHERE view_type NOT IN ('board', 'list', 'table')
UNION ALL SELECT 'github_issue_links.github_state', github_state FROM github_issue_links
 WHERE github_state NOT IN ('open', 'closed', 'unknown')
UNION ALL SELECT 'reactions.target_type', target_type FROM reactions
 WHERE target_type NOT IN ('task', 'comment')
UNION ALL SELECT 'audit_logs.actor_type', actor_type FROM audit_logs
 WHERE actor_type NOT IN ('user', 'system');
```

PR の状態を直すときは次の SQL を流す。

```sql
UPDATE forge_pull_requests SET state = 'unknown'
 WHERE state NOT IN ('open', 'closed', 'merged', 'unknown');
```

## 以前から enum で読む列に CHECK を足す版への上げ方

TASK-849 の `m20261225000000_legacy_enum_value_checks` は、TASK-704 より前から enum で読んでいた 7 列に CHECK を足す。列の型と既存の行は変えない。

| 表 | 列 | 値 |
|---|---|---|
| `tasks` | `priority` | `critical_fire` / `critical` / `high` / `medium` / `low` / `trivial` |
| `review_findings` | `severity` | `high` / `medium` / `low` / `nit` |
| `review_findings` | `state` | `open` / `fixing` / `help_wanted` / `fixed` / `verified` / `deferred` / `rejected` |
| `review_finding_transitions` | `from_state` | `review_findings.state` と同じ（NULL も通す） |
| `review_finding_transitions` | `to_state` | `review_findings.state` と同じ |
| `drive_files` | `storage_type` | `s3` / `local` |
| `drive_folder_shares` | `permission` | `viewer` |

制約の名前は `<表>_<列>_check` である。enum に値を足すときは、同じ PR で CHECK も作り直す。

- 値の外の文字列がある行があると、`up` は何も変えずにエラーで止まる。エラーは `<表>.<列>` と見つかった値を並べる。どの値が正しいかは移行では決められないので、行を正しい値へ直してから `up` を流し直す
- 上げる間は backend を止める。止めずに流すと、検査と制約の追加の間に値の外の行が書かれたとき、`up` が制約違反で落ちる（同じトランザクションなので制約は 1 本も付かない）
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` は 7 本の制約を消す

上げる前に、次の SQL で値の外の行を確かめられる。0 行ならそのまま上げられる。

```sql
SELECT 'tasks.priority', priority FROM tasks
 WHERE priority NOT IN ('critical_fire', 'critical', 'high', 'medium', 'low', 'trivial')
UNION ALL SELECT 'review_findings.severity', severity FROM review_findings
 WHERE severity NOT IN ('high', 'medium', 'low', 'nit')
UNION ALL SELECT 'review_findings.state', state FROM review_findings
 WHERE state NOT IN ('open', 'fixing', 'help_wanted', 'fixed', 'verified', 'deferred', 'rejected')
UNION ALL SELECT 'review_finding_transitions.from_state', from_state FROM review_finding_transitions
 WHERE from_state NOT IN ('open', 'fixing', 'help_wanted', 'fixed', 'verified', 'deferred', 'rejected')
UNION ALL SELECT 'review_finding_transitions.to_state', to_state FROM review_finding_transitions
 WHERE to_state NOT IN ('open', 'fixing', 'help_wanted', 'fixed', 'verified', 'deferred', 'rejected')
UNION ALL SELECT 'drive_files.storage_type', storage_type FROM drive_files
 WHERE storage_type NOT IN ('s3', 'local')
UNION ALL SELECT 'drive_folder_shares.permission', permission FROM drive_folder_shares
 WHERE permission NOT IN ('viewer');
```

## 工数の分数に上限を足す版への上げ方

TASK-860 の `m20261225020000_time_logs_minutes_max` は、`time_logs.logged_minutes` の CHECK（`time_logs_logged_minutes_check`）を作り直し、`0 < logged_minutes <= 1440` にする。1440 分は 1 日ぶんで、API の上限（`MAX_LOGGED_MINUTES`）と同じ値である。既存の行は書き換えない。

- 1440 分を超える行があると、`up` は何も変えずにエラーで止まる。エラーは件数・最大値・超えた行の id（分数の多い順に 20 件まで）を出す。1 件の工数は 1 日の作業を表すので、正しい分数は移行では決められない。次のどれかで直してから `up` を流し直す
  - 正しい分数が分かるなら、その値へ直す: `UPDATE time_logs SET logged_minutes = <分> WHERE id = '…';`
  - 何日ぶんかをまとめた行なら、日ごとに 1440 分以下の行へ分ける（`logged_at` を日ごとに変えて INSERT し、元の行を直すか消す）
  - 止め忘れたタイマーなどで要らない行なら消す: `DELETE FROM time_logs WHERE id = '…';`
- 上げる間は backend を止める。旧い版の backend は 1440 分を超える工数を書けるので、検査と制約の作り直しの間に書かれると `up` が制約違反で落ちる（同じトランザクションなので制約は元のまま残る）
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` は CHECK を `logged_minutes > 0` だけに戻す

上げる前に、次の SQL で超える行を確かめられる。0 行ならそのまま上げられる。

```sql
SELECT id, task_id, user_id, logged_at, logged_minutes
  FROM time_logs
 WHERE logged_minutes > 1440
 ORDER BY logged_minutes DESC, id;
```

## 個人プロジェクトを持ち主で判定する版への上げ方

TASK-705 の `m20261210190000_drop_projects_is_personal` は、`projects.is_personal` を消し、個人プロジェクトかどうかを `personal_owner_id` の有無だけで決める。`idx_projects_personal_owner` は同じトランザクションの中で `WHERE personal_owner_id IS NOT NULL` の条件に作り直すので、一意を守らない時間はできない。API の応答の形は変わらない（`is_personal` は持ち主の有無から求めて返す）。

- `is_personal` と `personal_owner_id` が食い違う行があると、`up` は何も変えずにエラーで止まる。エラーは食い違うプロジェクトの id を出す。アプリはこの行を作らないので、在るのは DB を直に書いた行だけである
- 検査は 2 つの列が揃っているかを見るので、残し方に合わせて両方の列を直す。直してから `up` を流し直す
  - 共有プロジェクトとして残すなら `UPDATE projects SET is_personal = false, personal_owner_id = NULL WHERE id = '…';` を流す。共有にすると、継承の既定（真）でテナントの全員が入れるようになる
  - 個人プロジェクトとして残すなら `UPDATE projects SET is_personal = true, personal_owner_id = '<持ち主の id>' WHERE id = '…';` を流す
  - 要らない行なら、そのプロジェクトを削除する
- 旧い版へ戻すときは、新しい版の CLI で `down -n 1` を流してから旧い版を起こす。`down` は列を戻し、持ち主のある行を真にして、旧い条件のインデックスを作り直す。戻した列は表の末尾に付く

上げる前に、次の SQL で食い違う行を確かめられる。0 行ならそのまま上げられる。

```sql
SELECT id, tenant_id, is_personal, personal_owner_id
  FROM projects
 WHERE is_personal <> (personal_owner_id IS NOT NULL);
```

## アイコンの列を揃える版への上げ方

TASK-706 の `m20261210200000_icon_columns` は、アイコンとアバターの URL の列の型と `NULL` の扱いを揃え、保存キーと URL の対応を CHECK で縛る。

- `tenants.icon_url` の既定値と `NOT NULL` を外し、空文字の行を `NULL` にする。画像の無いテナントの応答の `icon_url` は `""` ではなく `null` になる
- `projects.icon_url` を `varchar` から `text` にする
- 保存キーのある行は、URL の列が配信 URL で終わることを CHECK で縛る

| 表 | URL の列 | 保存キーの列 | 配信 URL の末尾 | 制約 |
|---|---|---|---|---|
| `tenants` | `icon_url` | `icon_storage_key` | `/v1/tenant-icons/{key}` | `tenants_icon_storage_key_url_check` |
| `projects` | `icon_url` | `icon_storage_key` | `/v1/project-icons/{key}` | `projects_icon_storage_key_url_check` |
| `users` | `avatar_url` | `avatar_storage_key` | `/v1/avatars/{key}` | `users_avatar_storage_key_url_check` |

- 対応しない既存の行は、表示に使う URL を残して保存キーを `NULL` にする。直した行の数は表ごとに `NOTICE` へ出す。アプリはこの行を作らないので、通常は 0 行である。外したキーは、表の名前・行の `id`・その時の URL と一緒に `retired_storage_keys` へ残す。画像の実体はストレージに残るので、この表のキーで後から回収できる
- `labels` は保存キーを持たず、`icon_url` は初めから `NULL` 可の `text` なので変えない
- 旧い版へ戻すときは、新しい版の CLI で `down -n 2` を流してから旧い版を起こす。`down` は 3 本の制約を消し、`projects.icon_url` を `varchar` に戻し、`tenants.icon_url` の `NULL` を空文字にして既定値と `NOT NULL` を戻す。外した保存キーは `retired_storage_keys` から元の行へ戻し、戻した行を表から消す。上げた後に新しい画像が入った行や消えた行のキーは戻せないので表に残し、表が空になったときだけ表を消す。表が残った DB にも、もう一度上げられる。後ろに並ぶ `m20261213000000_notification_discord_mention` が先に戻るので、`-n 1` ではこの版の変更が戻らない。一緒に戻る Discord のメンションの設定は、上げ直すと既定（有効）になる

`retired_storage_keys` の画像を回収するときは、先に、そのキーを配信 URL として指す行が無いことを確かめる。配信の入口は DB を見ずにキーだけで画像を返すので、別の行の URL がそのキーを指していると、消した時点でその表示が壊れる。URL の列は種別を問わず任意の URL を受け付けるので、ラベルの `icon_url` も含めた 4 列を、配信の種別を問わず見る。配信の入口はクエリ（`?v=1`）とフラグメントを見ず、パスのパーセントエンコードも解いてからキーを取るので、`/{キー}` で終わるかでは参照を見落とす。そこで URL をパーセントデコードし、大文字と小文字を区別せずにキーの文字列をどこかに含む行があれば、そのキーは残す（無関係な行が当たって残りすぎるのは構わないが、見落として消すと使用中の画像が失われる）。UTF-8 にならないバイト列（`%FF` や `%00`）を含む URL でも止まらないように、デコードした結果は文字列へ戻さず、ASCII 以外を `\377` の形で表した文字列にして比べる（キーは ASCII だけなので、照合には影響しない）。次の SQL が行を返さないキーだけをストレージから消し、消したキーの行を表からも消す（残すと、後の `down` が消えた画像のキーを行へ戻す）。全部回収して空になった表は残してよい。

```sql
-- URL のパーセントエンコードを解く（このセッションだけの一時関数。ASCII 以外は \ooo の形になる）
CREATE FUNCTION pg_temp.url_decode(s text) RETURNS text LANGUAGE sql IMMUTABLE AS $$
    SELECT coalesce(encode(string_agg(
               CASE WHEN m[1] IS NOT NULL THEN decode(substr(m[1], 2), 'hex')
                    ELSE convert_to(m[2], 'UTF8') END,
               ''::bytea ORDER BY n), 'escape'), '')
      FROM regexp_matches(s, '(%[0-9A-Fa-f]{2})|([^%]+|%)', 'g') WITH ORDINALITY AS t(m, n)
$$;

SELECT r.table_name, r.row_id, r.storage_key
  FROM retired_storage_keys r
 WHERE EXISTS (
         SELECT 1 FROM (
             SELECT icon_url AS url FROM tenants
             UNION ALL SELECT icon_url FROM projects
             UNION ALL SELECT icon_url FROM labels
             UNION ALL SELECT avatar_url FROM users
         ) u
          WHERE strpos(lower(pg_temp.url_decode(u.url)), lower(r.storage_key)) > 0
     );

DELETE FROM retired_storage_keys WHERE storage_key = '<回収したキー>';
```

上げる前に、次の SQL で保存キーを外す行を確かめられる。

```sql
SELECT 'tenants', id, icon_storage_key FROM tenants
 WHERE icon_storage_key IS NOT NULL
   AND coalesce(right(icon_url, length(icon_storage_key) + 17), '') <> '/v1/tenant-icons/' || icon_storage_key
UNION ALL SELECT 'projects', id, icon_storage_key FROM projects
 WHERE icon_storage_key IS NOT NULL
   AND coalesce(right(icon_url, length(icon_storage_key) + 18), '') <> '/v1/project-icons/' || icon_storage_key
UNION ALL SELECT 'users', id, avatar_storage_key FROM users
 WHERE avatar_storage_key IS NOT NULL
   AND coalesce(right(avatar_url, length(avatar_storage_key) + 12), '') <> '/v1/avatars/' || avatar_storage_key;
```

## ドライブ容量を bytes にする版への上げ方

TASK-707 の `m20261210210000_drive_quota_bytes` は、`system_settings` の `drive_default_quota_mb`・`drive_system_max_quota_mb` を `drive_default_quota_bytes`・`drive_system_max_quota_bytes` に改名し、値を 1048576 倍して bytes にする。同じ版で、容量の環境変数も bytes の名前に変わる。

- 列の既定は `10737418240`・`107374182400`（10240 MB・102400 MB と同じ容量）になる。`0`（無制限・上限なし）は `0` のまま
- `bigint` に収まらない値（8796093022207 MB を超える値）は `9223372036854775807` に飽和させる
- `/v1/admin/system/settings` の欄名も `_bytes` になり、値は bytes で受け渡す。監査ログ `system.settings.update` の過去の行は `_mb` の鍵と MB の値のまま残す
- 旧い版へ戻すときは、新しい版の CLI で `down -n 2` を流し、環境変数を MB の名前と値へ戻してから旧い版を起こす。`down` は列名と既定を戻し、値を MB に切り上げる。1 MiB の倍数でない値は切り上げになり、飽和した値は元に戻らない。後ろに並ぶ `m20261213000000_notification_discord_mention` が先に戻るので、`-n 1` ではこの版の変更が戻らない。一緒に戻る Discord のメンションの設定は、上げ直すと既定（有効）になる

上げる前に、環境変数を書き換える。Compose ならホストの `.env`、Dokploy などは環境変数の設定を直す。

- `DRIVE_DEFAULT_QUOTA_MB=<n>` を消して `DRIVE_DEFAULT_QUOTA_BYTES=<n × 1048576>` を置く。`DRIVE_SYSTEM_MAX_QUOTA_MB` も同じく `DRIVE_SYSTEM_MAX_QUOTA_BYTES` にする。`0` は `0` のまま
- 例として、`10240` は `10737418240`、`51200` は `53687091200` になる
- どちらの名前も置いていなかった環境は何もしなくてよい

書き換え忘れると、backend は起動の最初（DB に繋ぐ前）で止まり、ログに置き換える名前と値が出る。そのとおりに直して起こし直す。

## PAT のプロジェクトの束縛を表に移す版への上げ方

TASK-708 の `m20261210220000_personal_token_projects` は、`personal_tokens.allowed_project_ids`（`jsonb`）を消し、制限の有無を `personal_tokens.project_restricted` に、束縛先を `personal_token_projects`（`token_id`・`project_id`）に移す。API の応答の形は変わらない。

- `up` は配列だったトークンを `project_restricted = true` にし、今あるプロジェクトの id だけを行にする。消えたプロジェクトの id と重複は落ちるが、制限は残るので届く範囲は広がらない。`NULL` と JSON の `null` は今と同じく制限なしになる
- 書く前に、配列でも `NULL` でもない値や、UUID でない要素を持つトークンを探す。あればトークンの ID を並べて止まり、何も変えない。値を直すかトークンを消してから流し直す。アプリは UUID の配列しか書かないので、通常は止まらない
- 上げる間は backend を止める。旧い版の backend は、新しいスキーマでは PAT の認証が「列が無い」で失敗する
- 旧い版へ戻すときは、新しい版の CLI で `down -n 2` を流してから旧い版を起こす。`down` は `allowed_project_ids` を `project_id` の昇順の配列で戻す（束縛先が全部消えたトークンは `[]`）。消えたプロジェクトの id と、要素の元の順は戻らない。後ろに並ぶ `m20261213000000_notification_discord_mention` が先に戻るので、`-n 1` ではこの版の変更が戻らない。一緒に戻る Discord のメンションの設定は、上げ直すと既定（有効）になる
