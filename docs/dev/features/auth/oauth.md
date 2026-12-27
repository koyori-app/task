---
title: OAuth ログイン
description: GitHub・GitLab・Forgejo・Google・汎用 OIDC によるログインと新規登録、Discord を含むアカウントの連携
status: implemented
updated: 2026-12-10
sidebar:
  order: 2
---

## 概要

メール + パスワード認証（Argon2id）に加えて、GitHub・GitLab・Forgejo・Google・汎用 OIDC でのログインと新規登録ができる。Discord のアカウントは、ログインには使わず連携だけできる。Authorization Code + PKCE のみを使い、セッションは既存の Redis セッションと共通である。メール/パスワードの利用者は後から OAuth を連携でき、逆もできる。パスワードの無い OAuth 専用の利用者も許容する。PKCE や state、トークン暗号化といったプロトコル層は外部クレート `auth-core` に置き、プロバイダーの解決と利用者の照合はこのリポジトリの `service::oauth` と `handler::handlers::oauth` が担う。MCP クライアント向けの OAuth の認可サーバーは別物で、[MCP サーバーの OAuth での接続](/dev/features/mcp#oauth-での接続)に書く。

## 振る舞い

### 対応プロバイダー

対応するプロバイダーは次のとおりである。

| プロバイダー | `provider` 値 | 開始用 slug | 方式 | スコープなど |
|---|---|---|---|---|
| GitHub | `github` | `github` | OAuth 2.0 | GitHub Apps とは別。`read:user` / `user:email` |
| GitLab.com | `gitlab` | `gitlab` | OAuth 2.0 | `read_user` |
| GitLab self-hosted | `gitlab_selfhosted` | `gitlab_selfhosted` | OAuth 2.0 | `read_user`。運用者が許した instance から選ぶ |
| Forgejo | `forgejo` | `forgejo` | OAuth 2.0 | スコープは無い。運用者が許した instance から選ぶ |
| Google | `google` | `google` | OIDC | `openid email profile` |
| 汎用 OIDC | `oidc:{issuer}` | `oidc` | OIDC Discovery | `openid email profile`。Okta・Entra ID・Keycloak などを想定する。設定できる issuer は 1 つだけである |
| GitHub（PR 承認用） | `github_app` | `github_app` | GitHub App のユーザー認可 | サインインには使わない連携専用 |
| Discord | `discord` | `discord` | OAuth 2.0 | `identify`。サインインには使わない連携専用 |

### プロバイダーの設定

プロバイダーは環境変数で設定する。

| 変数 | 内容 |
|---|---|
| `OAUTH_GITHUB_CLIENT_ID` / `OAUTH_GITHUB_CLIENT_SECRET` | GitHub の資格情報 |
| `OAUTH_GITLAB_CLIENT_ID` / `OAUTH_GITLAB_CLIENT_SECRET` | GitLab.com の資格情報 |
| `OAUTH_GITLAB_SELFHOSTED_INSTANCE_URLS` | 受け付ける instance のカンマ区切り。例は `https://gitlab.example.com,https://gitlab.example.org`。空・未設定なら `gitlab_selfhosted` は無効になる |
| `OAUTH_GITLAB_SELFHOSTED_CLIENT_ID` / `OAUTH_GITLAB_SELFHOSTED_CLIENT_SECRET` | 一覧の全ての instance に使う既定の資格情報 |
| `OAUTH_GITLAB_SELFHOSTED_INSTANCE_CREDENTIALS` | instance ごとの資格情報（任意）。鍵は一覧と同じ URL で、例は `{"https://gitlab.example.org":{"client_id":"...","client_secret":"..."}}` |
| `OAUTH_GITLAB_SELFHOSTED_INSTANCE_NAMES` | instance ごとの表示名（任意）。鍵は一覧と同じ URL で、例は `{"https://gitlab.example.com":"社内 GitLab"}` |
| `OAUTH_FORGEJO_INSTANCE_URLS` | 受け付ける Forgejo の instance のカンマ区切り。サブパスに置いた instance（`https://example.org/git`）も書ける。空・未設定なら `forgejo` は無効になる |
| `OAUTH_FORGEJO_CLIENT_ID` / `OAUTH_FORGEJO_CLIENT_SECRET` | 一覧の全ての Forgejo の instance に使う既定の資格情報 |
| `OAUTH_FORGEJO_INSTANCE_CREDENTIALS` | Forgejo の instance ごとの資格情報（任意）。形は `OAUTH_GITLAB_SELFHOSTED_INSTANCE_CREDENTIALS` と同じである |
| `OAUTH_FORGEJO_INSTANCE_NAMES` | Forgejo の instance ごとの表示名（任意）。形は `OAUTH_GITLAB_SELFHOSTED_INSTANCE_NAMES` と同じである |
| `GITLAB_INSTANCE_URLS` | GitLab 連携（project との連携。ログインとは別の設定）を許す instance のカンマ区切り。https だけで、http の URL は起動時に断る。gitlab.com も一覧に書く。空・未設定なら GitLab 連携は無効 |
| `GITLAB_CLIENT_ID` / `GITLAB_CLIENT_SECRET` | GitLab 連携で使う OAuth app の既定の資格情報（一覧の全ての instance に使う） |
| `GITLAB_BOT_TOKEN` | GitLab 連携の同期・要約に使う bot のアクセストークンの既定 |
| `GITLAB_INSTANCE_CREDENTIALS` / `GITLAB_INSTANCE_BOT_TOKENS` | instance ごとの OAuth app と bot の token（任意）。鍵は一覧と同じ URL の JSON の object。資格情報か token の無い instance や、一覧に無い instance の分は設定の誤りとして起動を止める |
| `GITLAB_TOKEN_ENCRYPTION_KEY` | GitLab 連携の Webhook の署名の token と選択トークンの暗号鍵（32 文字以上）。未設定なら `OAUTH_ENCRYPTION_KEY` を使う |
| `GITLAB_WEBHOOK_BASE_URL` | GitLab が配信する Webhook の宛先の基。未設定なら `{APP_ORIGIN}/api/v1/gitlab/webhook` |
| `OAUTH_GOOGLE_CLIENT_ID` / `OAUTH_GOOGLE_CLIENT_SECRET` | Google の資格情報 |
| `OAUTH_OIDC_ISSUER_URL` | 汎用 OIDC の issuer。例は `https://accounts.example.com` |
| `OAUTH_OIDC_CLIENT_ID` / `OAUTH_OIDC_CLIENT_SECRET` | 汎用 OIDC の資格情報 |
| `OAUTH_DISCORD_CLIENT_ID` / `OAUTH_DISCORD_CLIENT_SECRET` | Discord の資格情報。[連携専用](#連携専用のプロバイダー)である |
| `OAUTH_ENCRYPTION_KEY` | トークンの暗号鍵の元。ログイン用プロバイダーか Discord を 1 つでも有効にするなら必須で、32 文字以上 |
| `OAUTH_DEFAULT_REDIRECT_PATH` | `redirect_after` の省略時の戻り先。既定は `/dashboard` |
| `GITHUB_APP_CLIENT_ID` / `GITHUB_APP_CLIENT_SECRET` | `github_app` の資格情報。App 連携と同じ値を使う |

### 連携専用のプロバイダー

`github_app` と `discord` は、ログイン済みの利用者のアカウントに結ぶだけで、サインインにも再認証にも使わない。

- ログイン中の利用者にだけ結べる。開始・コールバックとも `link_user_id` が無ければ拒み、これで利用者を作ったりログインしたりはしない。コールバックの時点で半認証になったセッションは `400 invalid-oauth-state` で拒む
- `list_providers` は `sign_in: false` で返し、サインイン画面（`OAuthButtons.vue`）には出さない
- ログイン手段には数えない。連携一覧（`/oauth/connections`）も連携ごとに `sign_in: false` を返し、設定画面はこれで数える

### Discord の連携

`discord` は、利用者の Discord アカウントを Task の利用者に紐づける連携である。

- scope は `identify` だけで、メールアドレスは受け取らない。`provider_user_id` に Discord の利用者 ID、`provider_login` に Discord のユーザー名（小文字）を保存する
- 1 つの Discord アカウントを結べるのは 1 人で、1 人が結べる Discord アカウントは 1 つである
- 設定画面は、連携一覧の `provider_login` を Discord のユーザー名として出す
- レビューの Discord Webhook（[Webhook](/dev/features/tasks/webhooks#discord-の形)）で、プロジェクトの通知設定の `discord_mention` が有効な関係者へ `<@provider_user_id>` のメンションを付けるために使う

### PR 承認用の連携

`github_app` は、レビュー済みの PR に、レビュワー本人の名義で Approve（マージ可のとき）と変更要求（未解決の High / Medium があるとき）を出すための連携である（[レビュー指摘管理](/dev/features/review-findings)の GitHub 要約コメント）。

- [連携専用](#連携専用のプロバイダー)である
- 資格情報は `GITHUB_APP_CLIENT_ID` / `GITHUB_APP_CLIENT_SECRET` である。`OAUTH_ENCRYPTION_KEY` が無ければ有効にしない
- トークンの権限は「App の権限 ∩ 本人の権限」で、scope は無い。`/user` だけを読み、App の Email addresses 権限が要る `/user/emails` は読まない
- トークンは既定で 8 時間で切れる。使う側（要約ジョブ）が期限の近いトークンをリフレッシュトークンで更新し、回転した新しいトークンを保存し直す（`service::oauth::github_app`）

### GitLab self-hosted

self-hosted は GitLab.com と違い、OAuth エンドポイントがインスタンスごとに異なる。受け付ける instance は運用者が `OAUTH_GITLAB_SELFHOSTED_INSTANCE_URLS` で決め、空・未設定ならプロバイダー一覧にも出ない。

一覧と利用者が渡す `instance_url` は、比べる前に同じ形へ揃える。scheme と host を小文字にし、既定の port と末尾の `/` を落とす。資格情報・query・fragment を含む URL は受けない。

許可の一覧に入っていても、`auth-core` の URL 検証（SSRF 対策）を通らない instance は使えない。プライベート IP・リンクローカルへ解決される host を拒み、http は localhost にだけ許す。

client の資格情報は既定で `OAUTH_GITLAB_SELFHOSTED_CLIENT_ID` / `OAUTH_GITLAB_SELFHOSTED_CLIENT_SECRET` を一覧の全ての instance に使い、`OAUTH_GITLAB_SELFHOSTED_INSTANCE_CREDENTIALS` で instance ごとに上書きできる。資格情報の無い instance や、一覧に無い instance の資格情報は設定の誤りとして起動を止める。

画面に出す名前は `OAUTH_GITLAB_SELFHOSTED_INSTANCE_NAMES` で instance ごとに決める。設定の無い instance は、URL から scheme を除いたもの（`gitlab.example.org`）が名前になる。空の名前、同じ instance を指す 2 つ目の名前（鍵の綴りが違っても、形を揃えて同じ URL になるもの）、一覧に無い instance の名前は、設定の誤りとして起動を止める。

`GET /v1/auth/oauth/providers` は、許可の一覧の instance ごとに 1 件を `instance_url` と `display_name` つきで返す。画面はその名前のボタンを出し、開始するときに `instance_url` をそのまま渡す。利用者に URL は入力させない。

```mermaid
sequenceDiagram
    actor U as 利用者
    participant B as API
    participant R as Redis
    participant G as GitLab インスタンス

    U->>B: GET /v1/auth/oauth/gitlab_selfhosted?instance_url=...
    alt 許可の一覧に無い
        B-->>U: 400 oauth-instance-not-allowed（外へは何も送らない）
    else 許可の一覧に在る
        B->>R: state に一覧の形の instance_url を紐付けて保存
        B-->>U: instance の /oauth/authorize へリダイレクト
        U->>G: 認可
        G-->>U: コールバックへリダイレクト
        U->>B: GET /v1/auth/oauth/gitlab_selfhosted/callback
        B->>R: state から instance_url を復元
        Note over B: 今も許可の一覧に在るかを確かめる。無ければ 400 でトークンを交換しない
        B->>G: POST /oauth/token
        B->>G: GET /api/v4/user
        B-->>U: oauth_connections.instance_url に保存してフロントへ戻す
    end
```

同じ利用者が複数の self-hosted インスタンスを接続できる。接続は `(provider, provider_user_id, instance_url)` で識別する。

self-hosted の利用には、対象インスタンスに管理者がシステムの OAuth アプリ（Client ID / Secret）を登録しておく必要がある。`callback URL` は `{APP_BASE_URL}/v1/auth/oauth/gitlab_selfhosted/callback` に統一する。アプリの作り方と変数の設定は [GitLab との連携の設定](/self-hosting/gitlab-integration)に書く。

### Forgejo

`forgejo` は [GitLab self-hosted](#gitlab-self-hosted) と同じ規則で instance を扱う。受け付ける instance は運用者が `OAUTH_FORGEJO_INSTANCE_URLS` で決め、URL は比べる前に同じ形へ揃え、一覧に無い instance には何も送らない。違いは次のとおりである。

- instance をサブパスに置ける。一覧の URL と `instance_url` はパスまで含めて完全一致で比べる
- 表示名は `OAUTH_FORGEJO_INSTANCE_NAMES` で決める
- 同じ一覧をプロジェクトのリポジトリ連携にも使う（[GitHub App 基盤の Forgejo の連携](/dev/features/tasks/github-app#forgejo-の連携)）
- Forgejo の OAuth2 アプリには、スコープの無いトークンしか発行させられない。`/api/v1/user` だけを読む
- アクセストークンとリフレッシュトークンを、サインイン・連携の追加・再認証のたびに暗号化して保存し直す。PR の承認と変更要求を本人の名義で出すために使う
- `email_verified` は採らず `false` で作る

Forgejo の OAuth2 アプリの Redirect URI には、`{APP_BASE_URL}/v1/auth/oauth/forgejo/callback`（サインインとアカウント連携）と `{APP_BASE_URL}/v1/forgejo/callback`（プロジェクトの連携）の 2 つを登録する。

### 本番（Dokploy）の設定

`list_providers` は `is_provider_configured` で client id と secret が両方入っているプロバイダーだけを返す。self-hosted と Forgejo は instance ごとに 1 件になり、`instance_url` と `display_name` が付く。ほかのプロバイダーでは両方とも `null` である。`OAuthButtons.vue` はサインインに使えるプロバイダーが 1 件以上あるときだけ描画する。未設定だとボタンも「または」の区切り線も出ず、エラーにはならない。

本番の設定で使う値は次のとおりである。

| 項目 | 値 |
|---|---|
| compose の環境変数 | `backend.environment` に列挙したキーしかコンテナへ渡らない。Dokploy の Environment に入れるだけでは足りず、`docker-compose.prod.yml` 側にも書く |
| Redirect URI | `{APP_ORIGIN}/api/v1/auth/oauth/{provider}/callback`。`/api` を含める |
| `github_app` の Callback URL | GitHub App の設定に `{APP_ORIGIN}/api/v1/auth/oauth/github_app/callback` を足す。App の Callback URL は複数登録できるので、インストール時のユーザー認可の URL は残す |
| `discord` の Redirect URI | Discord Developer Portal の OAuth2 の Redirects に `{APP_ORIGIN}/api/v1/auth/oauth/discord/callback` を登録する |
| `APP_BASE_URL` | compose で `${APP_ORIGIN}/api` を渡す |
| `EMAIL_VERIFICATION_APP_URL` | `APP_ORIGIN` と同じ値。コールバック後に利用者を戻す先を `build_frontend_redirect` がこれから組む。`/api` は付かない |
| `OAUTH_ENCRYPTION_KEY` | 32 文字以上の文字列。実際の鍵は `auth_core::crypto` の HKDF が導出する。生成の例は `openssl rand -base64 48` である |

backend は frontend の SSR サーバ越しにしか公開しない。SSR サーバは `/api/*` を転送し、`redirect: 'manual'` でバックエンドのリダイレクトをそのまま返す。プロバイダーへ渡す `redirect_uri` は `APP_BASE_URL` から組む。

`OAUTH_ENCRYPTION_KEY` は一度決めたら変えない。

設定できているかは discovery を呼ぶと確かめられる。

```bash
curl -s https://<domain>/api/v1/auth/oauth/providers
# {"providers":[]} なら backend に渡っていない
```

### 認可フロー

認可は Authorization Code + PKCE で進む。

```mermaid
sequenceDiagram
    actor U as 利用者
    participant B as API
    participant R as Redis
    participant P as プロバイダー

    U->>B: GET /v1/auth/oauth/{provider}
    B->>B: code_verifier（32 バイト）と code_challenge（S256）と state（16 バイト）を生成
    B->>R: oauth:state:{state} に code_verifier と戻り先を保存（TTL 10 分）
    B->>B: セッションに待機中の state とプロバイダーを保存
    B-->>U: 認可 URL へリダイレクト
    U->>P: 認可
    P-->>U: コールバックへリダイレクト
    U->>B: GET /v1/auth/oauth/{provider}/callback?code=...&state=...
    B->>B: セッションに保存した値と state とプロバイダーを照合
    B->>R: GETDEL で state を取得して削除
    B->>P: code と code_verifier でトークン交換
    B->>P: ユーザー情報を取得
    B->>B: 利用者の照合と作成
    B->>B: establish_login_session
    alt 2FA が必要
        B-->>U: /auth/2fa?redirect_after=... へリダイレクト
    else 2FA が不要
        B-->>U: redirect_after へリダイレクト
    end
```

`redirect_after` は `/` で始まる相対パスのみ許可する。`//`・`:`・`\`・`@`・`..` を拒否し、開始の時点で `400` を返す。組み立て時はフロントの基底 URL と `url::Url::join` で同一 origin を検証する。省略時の戻り先は `OAUTH_DEFAULT_REDIRECT_PATH` である。

プロバイダーが `error` を返した場合は詳細をログに残し、フロントへ `oauth_error=authorization_failed` のみ付与して `error_redirect_after`（省略時は `redirect_after`）へリダイレクトする。これ以外のコールバックの失敗（メール競合の `409` など）はリダイレクトせず、JSON のエラーをそのまま返す。`oauth_error` を付けるのはプロバイダーのエラーのときだけである。

### 利用者の照合

コールバックは、プロバイダーから受け取った `provider_user_id` と `provider_email` で次の順に判定する。

```mermaid
flowchart TD
    start["コールバック受信"] --> found{"同じ provider と provider_user_id と instance_url の接続があるか"}
    found -- はい --> sameuser{"連携の開始者と別の利用者の接続か"}
    sameuser -- はい --> conflict1["409 oauth-connection-exists"]
    sameuser -- いいえ --> a["A: その利用者としてログインし、トークンを更新"]
    found -- いいえ --> link{"ログイン済みで開始した連携か"}
    link -- はい --> linked["連携を追加"]
    link -- いいえ --> reg{"新規登録を受け付けているか"}
    reg -- いいえ --> disabled["403 registration-disabled"]
    reg -- はい --> email{"provider_email が users.email と一致するか"}
    email -- はい --> b["B: 409 oauth-email-conflict"]
    email -- いいえ --> c["C: 利用者と接続を新規作成"]
```

新規登録の設定は `system_settings.user_registration_enabled` である。止めても、ケース A の既存の利用者のログインと、ログイン済みの利用者への連携は通る。設定の確認はメールの照合より先に行うので、止めている間はケース B の条件でも `403` になる。

ケース A は接続があれば成立し、利用者の `email_verified` を確かめない。凍結中の利用者は照合の後で `403 account-suspended` になる。

ケース B では、既存の利用者と同じメールアドレスでログインせずに OAuth ログインを試みると `409 oauth-email-conflict` を返し、自動マージはしない。ログイン済みで開始した場合はメールを照合せず、セッションの利用者に接続を追加する。

### 新規の利用者の作成

ケース C で作る利用者の値は次のとおりである。

| 項目 | 値 |
|---|---|
| `username` | プロバイダーのログイン名から英数字と `_`・`-` だけを残して先頭 50 文字にする。空なら `oauth_user`。同名がいれば `{name}_2`, `{name}_3` … とし、100 まで試して空かなければ失敗する |
| `email` | 正規化した `provider_email`。プロバイダーが返さなければ `{user_id}@oauth.local` |
| `email_verified` | 次の表のとおり |
| `password_hash` | NULL |
| `bio` | 空文字 |
| `avatar_url` | プロバイダーが返した値 |

`email_verified` は、プロバイダー自身が確かめた結果を採る。

| プロバイダー | 確認の元 |
|---|---|
| GitHub | `/user/emails` の `verified`。verified のメールだけを候補にし、`primary` を優先する |
| gitlab.com | `/api/v4/user` の `confirmed_at` |
| Google・汎用 OIDC | userinfo の `email_verified`。汎用 OIDC は運用者が設定した issuer の値である |
| `gitlab_selfhosted` | 採らず `false` で作る |

確認の元が無いときは `false` で作り、メールアドレスがあれば password の登録と同じ確認メールを送る。確認メールのリンクを開けば `email_verified` が `true` になる。送信のキュー投入に失敗しても利用者の作成は止めず、再送 API で送り直せる。

### 連携の追加

ログイン済みの利用者は次の順に OAuth を接続する。

1. ログイン済みで `GET /v1/auth/oauth/{provider}` をリクエストする。直近 300 秒以内の本人確認（[再認証](/dev/features/auth/passkeys#再認証)）が要り、満たさなければ `403`（`reauth-required`）を返す。連携専用のプロバイダー（`github_app`・`discord`）は、ログインにも再認証にも使えず、足しても再認証の手段が増えないので要らない。開始者の `link_user_id` を state に保存する
2. コールバックは、セッションの利用者が `link_user_id` と同じかを確かめる。違えば `400 invalid-oauth-state` を返す。開始の後にセッションが失効していれば `401 unauthorized`、利用者が凍結されていれば `403 account-suspended` を返し、どちらもトークンを交換しない
3. 現在のセッションの利用者に `oauth_connections` の行を追加する。利用者の行をロックしたトランザクションの中で重複を確かめて追加する

重複の扱いは次のとおりである。

| 状況 | 結果 |
|---|---|
| そのプロバイダーのアカウントが別の利用者に接続済み | `409 oauth-connection-exists` |
| 同じ利用者が同じプロバイダー・インスタンスに別のアカウントで接続済み | `409 oauth-connection-exists` |
| 同じ利用者が同じアカウントを接続し直す | エラーにせず、トークンを更新する |

ログイン中のセッションで開始すると連携の追加になる。連携のコールバックはセッションを作り直さず（`establish_login_session` を通らない）、`redirect_after` へ戻す。TOTP が有効な利用者も半認証にならない。開始の後に同じ cookie で入り直してセッションが半認証になっていれば、連携を足さずに `400 invalid-oauth-state` を返す。

### 再認証

`GET /v1/auth/oauth/{provider}?reauth=true` は、ログイン済みの利用者が、既に結んだ連携で本人確認する。パスキーの追加と削除の前に求める再認証の一手段である（[パスキー認証](/dev/features/auth/passkeys#再認証)）。

- ログインしていない、半認証、ログインに使えないプロバイダー（`github_app`・`discord`）は `401`。
- コールバックは、プロバイダーの利用者が、本人に結んだ連携と一致した時だけ、セッションに本人確認の時刻を残す。一致しなければ時刻を残さず、`error_redirect_after` へ `?oauth_error=` を付けて戻す（JSON の頁で止めない）。利用者も連携も作らない。
- 連携は足さず、セッションも作り直さない。`gitlab`・`gitlab_selfhosted`・`forgejo`・`oidc` の認可 URL には `prompt=login` を付ける。
- `forgejo` の再認証は、一致した連携のアクセストークンとリフレッシュトークンを新しい値に入れ替える。
- 連携の追加（`link`）は、再認証として数えない。連携の追加自体にも再認証を求める（[連携の追加](#連携の追加)）。連携が再認証の手段なので、cookie だけで足せると、盗んだ者が自分の連携で再認証を満たしてしまう。

### 連携の解除

`DELETE /v1/auth/oauth/connections/{provider}` の `{provider}` には開始用 slug か DB の `provider` の値を指定する。`gitlab_selfhosted` と `forgejo` はクエリの `instance_url` が必須で、無ければ `400` を返す。接続が無ければ `404 oauth-connection-not-found` を返す。

最後の認証手段は解除できない。ログイン用の連携が 1 件以下で、パスワードが無く、パスキーも無いときの解除を `403 oauth-last-auth-method` で拒む。判定は利用者の行をロックしたトランザクションの中で行う。連携専用のプロバイダー（`github_app`・`discord`）の連携は件数に数えず、それ自体の解除はこの判定にかけない。

パスワードが NULL の利用者へのパスワード認証は `401 invalid-credentials` を返す。

### ログイン名の保存

`provider_login` はログイン・連携のたびに `ProviderUserInfo.username` を小文字にして保存し直す。本人の識別には `provider_user_id` を使う。`provider_login` はコミット作者を Task の利用者に解決する用途（[Git ホスティングとタスクの連携](/dev/features/tasks/github-tasks)のアクティビティ）、レビュー画面の「自分が作成した PR」の判定（[レビュー指摘管理](/dev/features/review-findings)の画面）、設定画面での Discord のユーザー名の表示に使う。

同じ `provider`・`instance_url` で同じ `provider_login` を持つ接続は 1 件だけである（`idx_oauth_connections_provider_login`）。別の利用者が同じ名前で保存すると、前の持ち主の接続から名前が外れる。この付け替えは `(provider, instance_url)` ごとのアドバイザリロックを取った 1 つのトランザクションで行うので、同時の保存はどれも失敗せず、後から保存した接続に名前が残る。

列を足す前からある接続は空のまま残るので、連携一覧（`GET /v1/auth/oauth/connections`）を開いたときに保存済みのアクセストークンでプロバイダーに問い合わせて補完する。補完の規則は次のとおりである。

- 期限切れ・失効・復号できないトークンでは補完できず、空のまま返す。一覧そのものは止めない
- 問い合わせは接続ごとに 3 秒で打ち切り、接続どうしは並行に待つ
- 汎用 OIDC の接続は slug から実装を解決できないので補完の対象外である

改名で同じ名前が別の人に移ることがあるので、保存するときに同じ `provider` / `instance_url` で同じ名前を持つ別の接続からは外す。一意性はこの付け替えと、照合側の「ちょうど 1 件のときだけ採る」で保つ。

### 脅威と対策

脅威ごとの対策は次のとおりである。

| 脅威 | 対策 |
|---|---|
| CSRF | `state` を Redis で管理し（TTL 10 分、`GETDEL` で使い捨て）、開始したセッションに保存した値とも照合する |
| Code Injection | PKCE（`code_challenge_method=S256`）。`code_verifier` は Redis にのみ保存する |
| トークンの漏洩 | `access_token` / `refresh_token` は AES-256-GCM で暗号化して保存する。鍵は `OAUTH_ENCRYPTION_KEY` から HKDF で導出する。API の応答では返さない |
| メールの偽装 | プロバイダーのメールが一致しても自動マージしない。セッションなしのときは `409` を返す |
| オープンリダイレクト | `redirect_after` を相対パスに限り、組み立て時に同一 origin を確かめる |
| SSRF | self-hosted と Forgejo は運用者の許可の一覧に限り、URL 検証も通す。汎用 OIDC の issuer も同じ URL 検証を通す。self-hosted と Forgejo への通信（トークンの交換・利用者の情報、Forgejo だけにあるトークンの更新）はリダイレクトを追わない |
| Forgejo のトークンの漏洩 | Forgejo のトークンにはスコープが無く、漏れるとそのアカウントで何でもできる。保存は暗号化した形だけで、使うのは PR の承認と変更要求の投稿だけである。保存をやめたい利用者は連携を解除する。ただし最後の認証手段なら解除できない |
| `provider_user_id` の衝突 | 接続は `provider` を含む複合 UNIQUE で識別するので、プロバイダーをまたいで ID が同じでも別の接続になる |
| 最後の認証手段の削除 | 解除前にパスワード・ログイン用の連携の件数・パスキーの件数を確かめる |

## データ

`users.password_hash` は NULL を許容する。`oauth_connections` の列は次のとおりである。

| 列 | 型 | 制約 | 説明 |
|---|---|---|---|
| `id` | UUID | PK | |
| `user_id` | UUID | NOT NULL, FK users CASCADE | |
| `provider` | VARCHAR | NOT NULL | `github` / `gitlab` / `gitlab_selfhosted` / `forgejo` / `google` / `oidc:{issuer}` / `github_app` / `discord` |
| `provider_user_id` | VARCHAR | NOT NULL | プロバイダー側の不変の利用者 ID |
| `provider_email` | VARCHAR | NULL 可 | プロバイダーが返したメール。参照用で、主キーとして使わない |
| `instance_url` | VARCHAR | NULL 可 | GitLab self-hosted と Forgejo のインスタンス URL（例: `https://gitlab.example.com`）。クラウド版は NULL |
| `access_token_enc` | TEXT | NULL 可 | AES-256-GCM 暗号化 |
| `refresh_token_enc` | TEXT | NULL 可 | AES-256-GCM 暗号化 |
| `token_expires_at` | TIMESTAMPTZ | NULL 可 | |
| `created_at` | TIMESTAMPTZ | NOT NULL DEFAULT now() | |
| `updated_at` | TIMESTAMPTZ | NOT NULL DEFAULT now() | |
| `provider_login` | VARCHAR | NULL 可 | プロバイダー上のログイン名（小文字） |
| `(provider, provider_user_id, instance_url)` | | UNIQUE NULLS NOT DISTINCT | self-hosted の複数インスタンスに対応する。NULL どうしも重複として扱うので、クラウド版も一意になる |

`users.password_hash` の NULL 許容と `oauth_connections`（`provider_login` を含む）の定義は [m20261210120000_initial_schema.sql](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261210120000_initial_schema.sql) にある。`provider_login` の一意のインデックスは [m20261210130000_restore_unique_indexes.rs](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261210130000_restore_unique_indexes.rs) が足す。

## API

| メソッド | パス | 説明 |
|---|---|---|
| GET | `/v1/auth/oauth/providers` | 有効なプロバイダーの一覧。self-hosted と Forgejo は instance ごとに 1 件 |
| GET | `/v1/auth/oauth/{provider}` | 認可 URL へリダイレクトする |
| GET | `/v1/auth/oauth/{provider}/callback` | コールバックを処理する |
| GET | `/v1/auth/oauth/connections` | 連携済みプロバイダーの一覧 |
| DELETE | `/v1/auth/oauth/connections/{provider}` | 連携を解除する |
| POST | `/v1/auth/password` | OAuth の利用者がパスワードを新規に設定する |

連携一覧の `provider_email`・`instance_url`・`provider_login` は値があるときだけ含める。

`POST /v1/auth/password` は、直近 300 秒以内の本人確認（[再認証](/dev/features/auth/passkeys#再認証)）を要し、満たさなければ `403`（`reauth-required`）を返す。パスワードは再認証の手段になるので、cookie だけで付けられると、盗んだ者が自分のパスワードで再認証を満たしてしまう。パスワードは 8 文字以上で、成功は `204` である。既にパスワードが設定されている場合は `409 password-already-set` を返す。変更は `/v1/auth/password/change` を使う（[パスワードのリセットと変更](/dev/features/auth/password-reset)のログイン中の変更）。

## 認可

| 操作 | 誰が | スコープ |
|---|---|---|
| プロバイダー一覧・コールバック | 誰でも | 認証不要。コールバックは公開エンドポイントである |
| 認可の開始 | 誰でも。連携専用のプロバイダー（`github_app`・`discord`）はログイン中の利用者のみ | 認証不要 |
| 連携一覧・解除 | ログイン中の本人 | セッション専用 |
| パスワードの新規設定 | ログイン中の本人 | セッション専用 |

セッション専用の操作では、有効な PAT・Device Token での呼び出しは `403`（`forbidden`）、無効なトークンでの呼び出しは `401`（`unauthorized`）を返す。

## 画面

サインイン画面はメールアドレスとパスワードの欄の下に、区切り線「または」と OAuth のボタンを並べる（`OAuthButtons`）。ボタンにはプロバイダーのアイコンを付け、文言は「{プロバイダー名} で続ける」とする。self-hosted と Forgejo は、運用者が許した instance ごとに表示名のボタンを出す。プロバイダーのエラーで戻ると（`?oauth_error=`）、「外部プロバイダーでの認証に失敗しました。もう一度お試しください。」を表示する。

連携の一覧・追加・解除は `/settings/security` にまとめる。画面の定義元は[アカウント設定の画面](/dev/features/account-settings#画面)である。連携の追加は既存の開始 URL（`GET /v1/auth/oauth/{provider}`）をそのまま使い、`redirect_after` にこの画面を指定して戻す。

| コンポーネント | ファイル |
|---|---|
| `OAuthButtons` | `components/auth/OAuthButtons.vue` |
| `AuthMethodsSection` | `components/settings/AuthMethodsSection.vue` |
| `PasswordMethodRow` | `components/settings/PasswordMethodRow.vue` |
| プロバイダーの表示名・開始 URL | `lib/oauth-providers.ts`。サインイン画面と共通 |

## 未実装と既知の制限

| 項目 | 内容 |
|---|---|
| テナント単位 OIDC | 企業向けに Okta などを「テナント独自の IdP」として設定できるようにするか（SaaS の標準機能）。プロバイダーの設定は今、環境変数だけである |
| アカウント統合 UI | メール競合時に「ログインして連携」へ誘導する画面が無い。`409` はコールバックの JSON のまま表示され、サインイン画面に戻らない |
| ログイン名の追跡 | ログインし直さない人の改名は追えない |
| Forgejo のトークンの使い道 | 保存したトークンの更新と、それを使う PR の承認・変更要求の投稿はまだ無い（TASK-667 の後続） |
| 暗号鍵の変更 | `OAUTH_ENCRYPTION_KEY` を変えると保存済みのトークンが復号できず、連携済みの利用者は OAuth をやり直すことになる |

## 決定の記録

| 日付 | 決定 | 理由 |
|---|---|---|
| 2026-05-27 | Authorization Code + PKCE のみを使い、Implicit Flow は使わない | 記録なし |
| 2026-05-27 | パスワードの無い OAuth 専用の利用者を許容する | 記録なし |
| 2026-05-27 | プロバイダーのメールが一致しても自動マージしない | プロバイダーが返すメールアドレスは不変ではないので、なりすましを防ぐ |
| 2026-09-05 | 連携の一覧・追加・解除はパスワードと同じ `/settings/security` に置く | どちらも「最低 1 つは残す」という同じ制約を共有する |
| 2026-09-11 | `provider_login` に UNIQUE 制約を張らない | SeaORM の entity は 1 列に `unique_key` を 1 つしか持てず、`provider` は既に複合 UNIQUE に入っているので表せない。表せない UNIQUE 制約は起動時の schema sync が黙って DROP する |
| 2026-10-10 | `github_app` の連携はログイン手段に数えず、それ自体の解除は最後の認証手段の判定にかけない | サインインに使えないので、それだけ残るとログインできない。解除してもログイン手段は減らない |
| 2026-10-17 | 受け付ける self-hosted の instance は運用者が許可の一覧で決める | 記録なし |
| 2026-11-04 | `github_app` は `OAUTH_ENCRYPTION_KEY` が無ければ有効にしない | ここで鍵を必須にすると、ログイン用 OAuth を使っていない環境が起動しなくなる |
| 2026-11-04 | `gitlab_selfhosted` の `email_verified` は採らず `false` で作る | 記録なし |
| 2026-11-04 | 設定画面は連携一覧の `sign_in` でログイン手段を数える | プロバイダー一覧の `sign_in` で引くと、GitHub App の設定を外した後に残った連携をログイン手段に数えてしまう |
| 2026-11-04 | `APP_BASE_URL` に `${APP_ORIGIN}/api` を渡す | `${APP_ORIGIN}` にすると、認可画面から `/v1/auth/...` へ戻されて frontend のルーティングに落ち、コールバックが届かない |
| 2026-12-02 | Discord は連携専用にし、サインインと再認証に使わない（TASK-618） | 求めているのは Discord アカウントと利用者の紐づけで、ログイン手段を増やすことではない |
| 2026-12-02 | Discord の scope は `identify` だけにする（TASK-618） | 紐づけに要るのは利用者 ID とユーザー名だけである |
| 2026-12-03 | 連携の追加のコールバックはセッションを作り直さず、半認証のセッションでは連携を足さない | 作り直すと、TOTP が有効な利用者の完全認証のセッションが半認証に落ちる |
| 2026-12-07 | `forgejo` のトークンはサインインの時点から保存する（TASK-667） | `gitlab_selfhosted` と同じ扱いにし、OAuth の処理に Forgejo だけの分岐を作らない |
| 2026-12-10 | `provider_login` を `(provider, instance_url, provider_login)` の部分 UNIQUE で守り、付け替えはアドバイザリロックで直列にする（TASK-699） | 起動時の schema sync をやめたので、エンティティに表せない UNIQUE を DB に置ける |
| 2026-12-27 | self-hosted と Forgejo の instance の表示名を、URL を鍵にした JSON の環境変数で持つ。種別は環境変数の系統で決め、画面は URL を入力させない（TASK-926） | 受け付ける instance は運用者が決めているので、利用者に URL を打たせる必要が無い。連携は URL で識別しているので、URL を鍵にすれば既存の連携と設定がそのまま動く |
