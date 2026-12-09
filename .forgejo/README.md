# Forgejo Actions

GitHub と Forgejo のどちらでも CI が回るようにするための置き場。ここには
**検証系**を置いている。タグとリリースに結びつくものは GitHub に残している
（末尾の「移していないもの」）。

Forgejo は `.forgejo/workflows` があればそちらだけを読み、`.github/workflows` は
見ない。GitHub は逆に `.github/workflows` しか見ない。したがって二重には走らず、
それぞれのホストで独立に動く。

## ワークフロー

| ファイル | 見るもの |
|---|---|
| `workflows/backend.yml` | `cargo fmt --check` / `clippy -D warnings` / `cargo test`（実 Postgres・Valkey）/ `openapi.json` の差分 |
| `workflows/frontend.yml` | `fmt:check` / `lint` / `knip` / `vue-tsc --noEmit` / API パスの検査（GitHub の `api-path-param-gate.yml`）/ カバレッジ付きの単体試験 / `build`。PR にはカバレッジの表をコメントする |
| `workflows/cli.yml` | `cargo test -p task-cli`（GitHub の `cli-test.yml` と同じ発火条件・同じ試験対象） |
| `workflows/e2e.yml` | backend の release ビルドと、それを使う E2E 試験（GitHub の `e2e.yml` と `backend-build.yml`） |
| `workflows/docs-lint.yml` | `docs/STYLE.md` の規則の検査と、検査スクリプトの試験 |
| `workflows/docker-build.yml` | 固定した版の突き合わせと、開発用 Docker 構成の backend・frontend のビルド |
| `workflows/report-api-diff.yml` | PR の `openapi.json` の差分を PR にコメントする |
| `workflows/frontend-bundle-diagnostics.yml` | PR の前後のバンドルの大きさを比べ、PR にコメントする |
| `workflows/vrt.yml` | Storybook を VRT（vrt.koyori.app）へ上げて比較し、結果とレビュー画面の URL を PR にコメントする |

`scripts/` には、複数の workflow が使うスクリプトを置く。

| ファイル | すること |
|---|---|
| `scripts/pr-comment.mjs` | PR に、印ごとに 1 つのコメントを足すか書き直す。書き直すのは自動トークンの利用者が書いたコメントだけ。試験は `scripts/pr-comment.test.mjs`（`frontend.yml` が回す） |
| `scripts/coverage-summary.mjs` | カバレッジの合計を Markdown の表にする |

## runner に必要なもの

- **ラベル `docker`**。ジョブはコンテナの中で走る前提で書いている。実イメージは
  runner の `config.yml`（`container.labels`）で決める。Debian/Ubuntu 系であること
  （`apt-get` で `mold` や `jq` を入れるため）
- **`services:` が使えること**（backend のテストが Postgres と Valkey を使う）。
  ジョブがコンテナで走るので、接続先は `localhost` ではなくサービス名
  （`postgres:5432` / `redis:6379`）。ワークフロー側でそう書いてある
- **キャッシュサーバ**（`actions/cache` の保存先）。無くても失敗はしないが、
  cargo と pnpm を毎回取り直すので遅くなる
- **github.com と code.forgejo.org へ出られること**。`uses:` はフル URL で書き、
  SHA で固定している。ほとんどは `https://github.com/...` で、GitHub 側と同じ SHA。
  artifact だけは Forgejo 向けに直した `https://code.forgejo.org/forgejo/upload-artifact`
  を使う（GitHub の v4 以降は Forgejo で動かない）
- **docker の socket**（`docker-build.yml` だけ）。ジョブのコンテナは既定で socket を
  持たないので、runner の設定（`container.docker_host: automount` か dind）で渡す。
  渡っていなければ「Check docker access」で理由を出して落ちる
- **secret `VRT_TOKEN`**（`vrt.yml` だけ）。VRT の UI で発行し、スコープは `write:build` と
  `read:build`。Forgejo のリポジトリの secret に登録する
- **Docker Hub からイメージを取れること**（`vrt.yml` だけ）。vrt の CLI が glibc 2.39 以上を
  要るので、このジョブは `node:24-trixie` の中で走る
- **自動トークンで PR にコメントを書けること**。コメントは同じリポジトリからの PR にだけ書く
  （fork からの PR では自動トークンが読み取りだけになる）。コメントの段は
  `continue-on-error` なので、書けなくても検証の合否は変わらない

## GitHub 側との意図的な違い

- ジョブを分割せず、アプリごとに 1 本にまとめている。runner が 1 台の構成では、
  ジョブごとにビルドや `pnpm install` をやり直す方が高くつくため
- `sccache` を使わない。GitHub Actions のキャッシュ API に乗る仕組みで、
  instance 側の対応が読めないため（cargo のキャッシュだけで足りる）
- `cargo nextest` ではなく `cargo test` を使う。追加のツール取得を増やさないため
  （GitHub 側は nextest が試験ごとの DB で並列に回す。こちらは 1 つの DB を共有するので
  `--test-threads=1` の直列）
- `backend.yml` には `cargo build --release` を入れていない。release ビルドは `e2e.yml` が
  1 回だけ行い、E2E 試験にも使う
- frontend の単体試験は、カバレッジ付きの 1 回で合否を決める（`pnpm test:unit` を別に回さない）
- PR へのコメントは `scripts/pr-comment.mjs` が Forgejo の API で書く。GitHub 側の
  `thollander/actions-comment-pull-request` は GitHub の API に書くため使えない
- バンドルの診断は 1 本にまとめている。GitHub 側は、書き込みの権限を持つ workflow で
  PR のコードを動かさないよう 2 本（inspect と comment）に分けているが、Forgejo には
  `workflow_run` が無い
- VRT の差分は、PR のコメントでだけ知らせる。VRT が貼るコミットのステータスと PR の
  コメントは VRT の GitHub 連携によるもので、Forgejo には貼られない。差分があっても
  ジョブは緑なので、差分が残った PR のマージは止まらない（止めるなら `vrt.yml` の
  `exit-zero-on-changes` を `false` にする）
- docker のレイヤーキャッシュ（`type=gha`）は使わない。GitHub Actions のキャッシュ API に
  乗るため

## 移していないもの

- `publish-images.yml` / `release-cli.yml` / `changelog.yml`。タグとリリースに結びつくので
  GitHub に残す
- Argos / Chromatic / opencode。やめた（`.github` からも消した）
