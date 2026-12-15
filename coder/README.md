# Coder テンプレート

task を開発できる最低限のワークスペース（Docker）。Coder のホストで Docker が動いていれば使える。
個人の道具（Tailscale・T3 Code・Paradev など）は入れていないので、要るなら各自でホームに入れる。

```bash
coder templates push task -d coder
```

## 入っているもの

| 場所 | 中身 |
|---|---|
| イメージ（`build/Dockerfile`） | Rust（rustfmt / clippy）、cargo-nextest、cargo-hakari、mold、Node、pnpm（corepack）、ripgrep、gh、jq、psql、tmux、Docker（compose / buildx）、Noto CJK フォント、Playwright の Chromium が要る OS のライブラリ |
| ホーム（初回起動時に `main.tf` の `startup_script` が入れる） | Claude Code、Codex、Cursor CLI（`cursor-agent`） |
| ホーム（`git-clone` モジュールが入れる） | リポジトリ（`~/works/task`）。既にあれば何もしない |

ホーム（`/home/coder`）と Docker のデータはボリュームに残り、ワークスペースを止めても消えない。
それ以外はイメージを作り直すと元に戻る。

Rust と Node の版は `build/Dockerfile` の `ARG` で決めている。Renovate が `rust-toolchain.toml` と
`.node-version` を上げる PR に、この `ARG` も含める（`.github/renovate.json5` の `rust-toolchain` と
`node-runtime` の群れ）。手で上げる時は、`rust-toolchain.toml`・`apps/backend/Dockerfile` の tag・`ARG RUST_VERSION` の
三か所と、`.node-version`・`ARG NODE_VERSION` の二か所を、それぞれ揃える。

## 初回にやること

1. Coder の SSH 公開鍵（`coder publickey`）を GitHub に登録する。登録前に起動すると clone が失敗するので、登録後にワークスペースを再起動する
2. `claude` を起動してログインし、Codex は `codex login --device-auth`、Cursor CLI は `cursor-agent login` でログインする（Codex は ChatGPT の契約。ログイン情報はホームに残る）。Claude Code は、手元で `claude setup-token` を実行して作ったトークンを Coder のユーザーシークレットに登録しておくと、新しいワークスペースでもログイン済みになる（登録した本人のワークスペースにだけ入る。動いているワークスペースには再起動後に反映される）
   ```bash
   echo -n "<トークン>" | coder secret create claude-token --env CLAUDE_CODE_OAUTH_TOKEN
   ```
3. コミットに署名するなら GPG 鍵を取り込む

## Remote Control

パラメーター「Claude Code Remote Control」をオンにすると、起動のたびに `~/works/task` で
`claude remote-control --spawn worktree` を tmux のセッション `rc` に立ち上げる（既にあれば何もしない）。
claude.ai/code や Claude のプロジェクトから、ssh せずにこのワークスペースでセッションを動かせる。
セッションごとに git worktree を作るので、同時に動かしても互いの変更はぶつからない。

ユーザーシークレットの `CLAUDE_CODE_OAUTH_TOKEN`（`claude setup-token` のトークン）では Remote Control を開けない。
最初に一度だけ次を済ませる（資格情報と確認の結果はホームに残る）。ログインしていないと `claude remote-control` は
エラーで終わり、tmux のセッションも消える。

1. ワークスペースで `env -u CLAUDE_CODE_OAUTH_TOKEN claude auth login` を実行し、claude.ai のアカウントでログインする
2. ワークスペースを再起動し、`tmux attach -t rc` で信頼と Enable Remote Control の確認に `y` で答えて、Ctrl-b d で抜ける

止めるときは `tmux kill-session -t rc`。パラメーターをオフにすると次の起動から立ち上げない。

## 注意

- コンテナは `privileged` で動く。統合テストのハーネス（testcontainers）と `docker compose` のために、コンテナの中で dockerd を動かしているため。信頼できる利用者だけに使わせること
- 開発サーバー（3000 / 3400）は `coder port-forward <workspace> --tcp 3000:3000` か、ダッシュボードのポート転送で開く
