# AGENTS.md

このプロジェクト固有の知見。

## プロジェクト構成

- `apps/backend` — Rust (axum + SeaORM + apalis)。Cargo ワークスペース。CLI（`task`）もこの中
- `apps/frontend` — Vike + Vue 3 (Pinia + TanStack Query)。`openapi.json` から API 型を生成
  - UI 部品は `@koyori-app/ui-vue`（koyori-app/ui）。新しい部品は向こうに足す
  - デザイン変更時に koyori-app/ui 側のバグや、同リポジトリに追加すべきものに気付いたら、内容をユーザーに伝えて対応の判断を仰ぐ
- `docs` — 仕様書サイト（Nimbus）。ワークスペースは別で、手順は `docs/README.md`
- `coder` — 開発用ワークスペースの Coder テンプレート（Docker）。手順は `coder/README.md`

### backend ワークスペース（依存は一方向・逆流禁止）

```
entity → common → payload → service → job → handler → backend(bin)
                     │        ↑
                     │   auth-core / forge-* （外部リポジトリ。git 依存）
                     └→ cli(bin)   （API の型と検証規則を payload / entity から取る）
```

| クレート | 置くもの |
|---|---|
| `entity` | SeaORM エンティティ（sea-orm-cli 生成物。手で整形しない） |
| `common` | error / settings / db ヘルパー / 通知定数など最下層の横断コード |
| `payload` | リクエスト/レスポンス DTO。**依存は entity + common のみに閉じる** |
| `service` | ビジネスロジック・横断サービス（旧 `src/utils`） |
| `job` | apalis ジョブ。ワーカーは `AppState` ではなく `JobState` を受け取る |
| `handler` | axum ハンドラー / extractors / routes / openapi / middlewares / `AppState`。**DB を直接操作しない** |
| `backend` | `main` / `server` / `export_openapi` の glue のみ |
| `cli` | CLI（`task`）。payload / entity / common を読むだけで、逆向きに参照されない |
| `workspace-hack` | cargo-hakari が生成する feature 固定クレート。**手で編集しない**。依存を変えたら `cargo hakari generate` で再生成（CI の backend-fmt で `--diff` 検査。未インストールなら `cargo install cargo-hakari --locked`） |

- 新しい DTO は payload、ロジックは service へ。ハンドラー間で共有したい処理も service に降ろす
- **handler は DB を直接操作しない。** `handler/Cargo.toml` に `sea-orm`・`sqlx`・`apalis-postgres` を足さない。`AppState` の `db`（`service::DbHandle`）・`pg_pool`（`job::JobPool`）・`*_storage`（`job::JobStorage`）は、service / job の関数へ渡すだけの型にしてある
  - handler から呼ぶ service の関数は、接続を `DbConn`（`service::db_handle`。クレートの外へ公開しない）で受け、先頭で `let db = db.conn();` とする。`&DatabaseConnection` は `&impl DbConn<Conn = DatabaseConnection>`、`C: ConnectionTrait` は `C: DbConn`、トランザクションを始めるなら `C: DbConn<Conn: TransactionTrait>` と書く
  - handler から接続を受ける job の関数は `&service::DbHandle` を取り、service へそのまま渡す
  - service / job / common は、handler へ接続・トランザクション・プールを返さず、DB のクレート（`sea_orm`・`sqlx` など）を再公開しない。`DbConn` で受ける関数は、`Select` や条件、接続かトランザクションを受けるクロージャを引数に取らない。ここまでは機械で検査しないので、service / job / common の公開の関数を足す・変えるときのレビューで見る。機械で落ちるのは、handler の依存（`crates/handler/src/db_guard.rs`）と、包んだ型に `Deref` を付ける・フィールドを公開する・`DbConn` を公開する変更（`DbHandle`・`JobPool`・`JobStorage` の doc テスト）。包んだ型に接続を返すメソッドを足す変更は落ちない
- **CLI が読むレスポンス DTO には `Deserialize` を、送るリクエスト DTO には `Serialize` を付ける。**
  付け忘れると CLI 側がコンパイルできない。CLI は payload の型でそのまま送受信するので、
  フィールド名の食い違いは実行時ではなくコンパイル時に出る（#647 の手書き型のドリフト対策）
- `backend::handlers` 等の再エクスポートは統合テスト互換のためのもの。新規コードは各クレートを直接 use する

#### 外部クレート（`github.com/koyori-app/auth-core`、git 依存で `rev` 固定）

OAuth 認証と Git ホスティング連携の土台。VRT ツールなど他プロジェクトと共有するため
別リポジトリに置いている。

| クレート | 置くもの |
|---|---|
| `auth-core` | OAuth 2.0 / OIDC のプロトコル層（PKCE / state / トークン暗号化 / SSRF ガード / `OAuthProvider` trait） |
| `auth-core-github` / `auth-core-gitlab` / `auth-core-discord` / `auth-core-forgejo` | 各サービスの OAuth プロバイダー実装（Discord は連携専用） |
| `forge-core` | ホスト中立の連携抽象（`TokenProvider` trait / `Repository` 型） |
| `forge-github` | GitHub App API クライアント。`Installation` 系の GitHub 固有語彙はこの中に閉じる |
| `forge-forgejo` | Forgejo の REST API クライアントと Webhook の型・署名の検証 |

- **アプリ固有のものを向こうへ入れない。** テナント/プロジェクトに紐づく state、
  「1 プロジェクト = 1 リポジトリ」前提のリポジトリ選定、環境変数の読み込みは
  `service::oauth` / `service::github` に置く
- 向こうを直したら `rev` を上げる必要がある。ワークスペースの `[workspace.dependencies]`
  に 8 クレート分まとめてあるので、そこを書き換える

## 検証（backend、コミット前に必ず）

CI と同じ検証は `scripts/verify.sh` でまとめて回せる。既定の `changed` は main との差分から要る区分（`backend` / `frontend` / `docs`。`backend` は CLI の試験も回す）だけを回し、段ごとに 1 行で結果を出す（全文のログは `.verify/`）。区分を指定するなら `scripts/verify.sh backend frontend`、全部なら `all`。個別に回すときのコマンドは次のとおり。

```bash
cargo fmt                              # 忘れると fmt CI で落ちる
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets
cargo test --workspace --lib
```

- 統合テスト（`tests/`）は実 Postgres / Redis を使う（`.github/workflows/backend-test.yml` が正）。ローカルは docker さえ動いていればこれだけで動く:
  ```bash
  cargo test -- --test-threads=1   # CI は cargo nextest run（並列）
  ```
  - nextest に `TEST_DATABASE_URL` を渡すと、ハーネスは試験ごとに雛形 `<db>_tmpl` から専用の `<db>_slot_<N>` を作り直すので、並列に回せる。`TEST_REDIS_URL` は、渡した DB 番号を起点に枠ごとの番号へ分ける（`/0` なら 0 番から。Valkey の DB は 16 個なので `--test-threads` は「16 − 起点」まで）。`cargo test` は 1 つの DB を共有するので `--test-threads=1` のまま。枠を読むので nextest は 0.9.90 以上が要る（読めなければハーネスが止まる）
  - 同じ行き先へ 2 つの run を同時に向けるなら、Postgres は DB 名を、Valkey は DB 番号の範囲を分ける（`/0` を 8 並列と `/8` を 8 並列など）。どちらかが重なると、相手の DB を落としたり、Redis の鍵がぶつかったりする。`scripts/verify.sh` は並列数を「16 − 起点」とコア数の小さい方にするので、起点 0 の側は `VERIFY_TEST_THREADS=8` で範囲を縮める
  - `scripts/verify.sh backend` は Postgres と Valkey を 1 組起こして nextest を並列に回し、終わりに消す。統合テストに加えて、全クレートの単体テスト・CLI の試験・openapi.json のずれの検査（`--workspace`）と doc テストも回す。`cargo nextest run` を直接叩くと試験ごとにコンテナを起こすので遅い。速く回すなら自分で 1 組起こして `TEST_DATABASE_URL` / `TEST_REDIS_URL` を渡す（Postgres は `-c max_connections=500` で起こす。既定の 100 接続では 12 並列で「too many clients」に当たる）。渡した Postgres には `<db>_tmpl` と `<db>_slot_<N>` が、Valkey には鍵が残るので、使い終えたコンテナは消す。同じ Valkey へ続けて回すと、残ったレート制限の鍵（60 秒）で落ちる試験があるので、Valkey は作り直す。`TEST_DATABASE_URL` / `TEST_REDIS_URL` のどちらかを渡して `scripts/verify.sh` を回すと、verify.sh はコンテナを起こさずそれを使う
  - 統合テストは `tests/integration/` 配下に集約した**単一バイナリ**。新規ファイルはそこへ置き、`main.rs` に `mod` 宣言を足す。参照は `crate::common::`（`mod common;` の宣言は不要）
  - ハーネス（`tests/common/mod.rs` の `ensure_test_env()`）が testcontainers で CI と同一イメージ（`postgres:17` / `valkey/valkey:8.1`）をランダムポートで起動する。手動の `docker run`・`apps/backend/.env` は不要。コンテナはテストプロセスの終了時にハーネス（atexit）が自動削除する
  - 雛形と共有の DB は、ハーネスがマイグレーション（`migration::Migrator::fresh`）で作る。`cargo test` に渡した `TEST_DATABASE_URL` の DB は、実行のたびに表を全部落として作り直す
  - 行き先を自分で渡すときは、試験用と明示した `TEST_DATABASE_URL` / `TEST_REDIS_URL` を使う（CI はこの経路）。docker の無い手元で専用の Postgres / valkey を使う例:
    ```bash
    TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:5432/task_test_me \
    TEST_REDIS_URL=redis://127.0.0.1:6379 cargo test -- --test-threads=1
    ```
  - `DATABASE_URL` / `database_url` / `REDIS_URL` / `redis_url` は、環境にあっても `.env` にあっても試験では読まない。開発用の値は試験用でない DB を指すことがあり、しかも `.env` の小文字の名は環境の大文字の名に勝つため
  - 行き先が loopback（または Unix socket）でなければ、ハーネスは繋ぐ前に止まる。試験専用と分かっている行き先（CI のサービスコンテナなど）だけ `TEST_ALLOW_NON_LOOPBACK=1` で許す
  - SMTP・シークレット系の env はハーネスが CI と同じテスト用の値で補完する。GitHub App 系も設定不要（`load_github_test_env()` が自前注入）。SMTP は実サーバー不要
- API 表面を変えたら: `cd apps/frontend && pnpm openapi && node_modules/.bin/vp fmt`
  - CLI 側の型生成は不要。CLI は payload の型を直接使うので、追従漏れはコンパイルエラーになる
  - `pnpm openapi` は **`pnpm install` 済みの作業ツリーで実行する**。未インストールだと
    `vp fmt` が無く、整形前の `openapi.json`（インデント差分だけで数千行）をコミットしかける
  - 整形は **`vp fmt`**（prettier は入っていない）。`api.d.ts` は gitignore 済み
  - API を変えていない PR では `openapi.json` の差分ゼロが検証項目になる

## 地雷（実際に踏まれた・発見されたもの）

新しい地雷を足すときに既存の項目を見直し、回帰ガード（CI・型・lint・固定テスト）で踏めなくなったものは消す。

- **SeaORM の生 SQL に `?` プレースホルダを書かない。** `Statement::from_sql_and_values` は SQL を無変換で sqlx に渡すため、Postgres では実行時構文エラーになる。`common::db` のヘルパー（`table_exists` / `column_exists` / `execute_bound` / `query_one_bool`）か `$N` 直書きを使う。この類のバグは過去に3箇所で見つかっている（#272 / #277）
- **`#[utoipa::path]` の path は nest 位置からの相対パス。** routes 側で同じパスを `.nest()` すると二重連結された URL に登録されて 404 になる（#277 / #678 で実発生）。既存ハンドラーの登録方法に合わせること。二重連結そのものは `routes/mod.rs` の `openapi_paths_are_mounted_once_under_v1` が落とす（`/v1/` の回数と隣接する同一セグメントを見る）が、重複しない形の間違った絶対パスは通るので、登録方法を合わせる原則は残る
- **apalis のジョブペイロードは Postgres（apalis.jobs）に平文で永続化される。** トークン等の機微情報を載せない（Redis のみに保持する）。job クレートの「シリアライズ後キー集合」固定テストが回帰ガード。再送競合は、世代をタスク ID（ULID）の時刻から取り、`email_verification::store_token`・`password_reset::store_token_at` の世代比較（Lua）で後勝ち解決する
- **スキーマを決めるのはマイグレーションだけ。** 起動時にもテストでも `sync()` は流れない。entity（表・列）を変えたら、同じ PR でマイグレーションも変える。既存の DB とまっさらな DB が同じスキーマに着くよう、スキーマの変更は必ずマイグレーションで行い、手で流す SQL やスクリプトで埋めない。食い違いは CI の専用の検査では出ず、その表を読むクエリの実行時エラーとして出る（統合テストはマイグレーションで作った DB で走る）。UNIQUE・CHECK・FK・既定値もマイグレーションが正で、entity の `unique` / `unique_key` は DB を変えない。部分 UNIQUE も使える
- **HTTP の `ETag` ヘッダーをそのまま信用しない。** 本番は Cloudflare（Tunnel）を通り、圧縮時に強い ETag を `W/"..."` に弱めたり、本文を書き換える機能でヘッダーごと消したりする。ローカルとテストは中継を通らないので再現しない（TASK-336 の保存の 412、TASK-597 の共同編集の初期化が 409 を返し続けた件で実発生）。フロントが取った ETag をサーバーへ返すときは JSON の応答の `etag`（`DriveFileResponse.etag`）を使い、サーバーで比べるときは `W/` を外す。`If-Match` ヘッダーは `etag_matches` で比べ、リクエストの本文に入った etag は `W/` だけを外して完全一致で比べる（`etag_matches` は `*` も通すので使わない）
- **`forge_integrations` は `service::forge::integration` 経由で引く。** GitHub・Forgejo・GitLab の連携行が同じ表にある。`forge_integrations::Entity::find()` を直に呼んで `host` の条件を入れ忘れると、GitHub の Webhook が同名のリポジトリと連携した Forgejo のプロジェクトに入る。GitHub の経路は `integration::github()` か `find_github_for_project` を使う
- **ワーカーに `AppState` を渡さない**（job → handler の循環になる）。必要な依存は `JobState` にフィールドを足す

## テスト・PR の流儀

- バグ修正 PR には**修正前の main で fail する回帰テスト**を付ける（バグの証明として機能させる）
- 統合テストは `tests/common` の `TestApp` を使う。`app.state.db` は生の接続なので、SeaORM を直に呼べる（`TestState`）。独自の `PostgresStorage` を組む試験は `app.pg_pool` を使う。拒否系（403/404）と対照の成功系（200/201、過剰拒否でないこと）をセットで書く
- frontend の単体テスト（happy-dom）では、偽の fetch に登録していない通信はテストの後片付けで失敗になる（`apps/frontend/src/test-setup/unregistered-fetch.ts`）。テストが応答を見ないエンドポイントは `failEndpoints`（`src/test-setup/failing-endpoints.ts`）で名指しして通信の失敗として返す。遅延読み込みの部品は `vi.waitFor` の既定の 1 秒で待たず、同じ module を `await import` してから `flushPromises` で描画を流して確かめる（負荷の下で 1 秒を越えて落ちた。TASK-690・TASK-691）
- 外部 API のモックが返す件数は、その API の境界（GitHub のページサイズ既定 30 件など）を**越えた値**にする。境界ちょうどにすると、ページングの欠落のような「境界で切れるバグ」をテストが隠す（#595 で実発生。30 件のモックが 31 件目以降の欠落を隠していた）
- エラーは握り潰さず `?` で伝播する（`unwrap_or(false)` / `let _ =` でのもみ消しが実バグを隠した前例あり）
- コミットは Conventional Commits + 日本語（例: `fix(backend): …` / `refactor(workspace): …`）。1 関心 = 1 PR
- PR 本文も日本語。「概要 / 変更内容 / 挙動の変化 / テスト」の構成
- CHANGELOG.md と GitHub Release の本文は PR の題から git-cliff（`cliff.toml`）が作る。PR の題を Conventional Commits にし、利用者に見える変更は `feat` / `fix` で書く。対応するタスクは題の末尾に `(TASK-123)` と書く（タスクへのリンクになる）。題に無いタスクは、PR の本文の地の文に書いた `Closes TASK-123`（Fixes / Resolves も。語と参照は同じ行に、参照ごとに語を付ける）だけを「解決」として載せる。コード・引用・取り消し線の中と、`Closes` の付かない言及は載せない。生成は GitHub から PR の一覧を取るので `gh` の認証が要る。CHANGELOG.md は手で編集しない。設定を変えたら `scripts/changelog.sh write` で作り直し、`scripts/changelog.sh check` を通す
- テーブル・API・認可規則・ロールなど概念を増減したら、仕様書（`docs/`。設計の記録は `docs/dev/design/`）を同じ PR で追従させる。実装の変更は日本語の説明文・権限表・末尾の決定事項ログに取り残されやすい（#575 で実発生）
- `docs/` のページを新しく書く・書き直すときは `docs/STYLE.md` の規則と雛形（`docs/_template-spec.md`・`docs/_template-guide.md`）に従い、`docs` で `pnpm lint:style` を通す。既存ページへの追記はそのページの形に合わせたうえで、本文に `§N` の参照・行末のコロン・`——`・造語（口・札・印・控え・旗・客分）を増やさない
- 作業用の git worktree（`.claude/worktrees/` 配下）は、PR マージなど作業が終わったら `git worktree remove <path>` で消す（上げっぱなし禁止。Docker コンテナと同じ扱い）
