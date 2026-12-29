---
title: アカウント設定
description: ログイン中の利用者が自分のプロフィール・アクセストークン・認証方法を管理する画面と API、他の利用者のプロフィール
status: implemented
updated: 2026-12-24
sidebar:
  order: 3
---

## 概要

ログイン中の利用者は、自分のプロフィール、パーソナルアクセストークン、認証方法、承認した Koyori Desktop の端末を管理できる。同じテナントに関わる人のプロフィールも見られる。編集対象は `users` の列のうち本人が持ち主であるもの（プロフィールの 3 列、開発者モード、自動の承認・変更要求の 2 列）に限り、メールアドレス・管理者フラグ・凍結フラグ・2FA の有効状態はこの API では変更できない。`users` の内容を変更する API には、ほかに管理者専用の `PATCH /v1/admin/users/{id}` がある。アバターの保存は[ドライブのストレージバックエンド](/dev/features/drive#ストレージバックエンド)に依存する。

## 振る舞い

### 編集できる項目

編集できる項目は次のとおりである。

| 項目 | 列 | 備考 |
|---|---|---|
| ユーザー名 | `users.username` | 一意制約は無く、同名を許す |
| 自己紹介 | `users.bio` | |
| アバター | `users.avatar_url` | 画面では画像のアップロード（`POST /v1/auth/me/avatar`）で設定する。API では `PATCH /v1/auth/me` の `avatar_url` で画像の URL も指定できる。アップロードした画像のキーは `users.avatar_storage_key` |

### 同名の利用者

`users.username` に一意制約は無く、`PATCH /v1/auth/me` も重複を確認しない。既存の利用者と同じ `username` に変更でき、登録 API（`POST /v1/auth/register`）も同様に重複を許す。本人によるプロフィール更新は監査ログに記録し、ユーザー名の変更前後を追跡できる。

メンションの宛先は username の一致では決めない。コメント・タスクの説明文のメンションはメンションのマーカー（`<@利用者ID>`）で利用者の ID を指す（[コメント・アクティビティ](/dev/features/tasks/collaboration)の @メンション処理）。同名の利用者が同じプロジェクトにいても補完で選んだ一人にだけ届き、改名してもマーカーは切れない。画面上では、コメント・担当者・`AvatarGroup` の表示名が同じになる。

### 省略と消去

送らなかったフィールドは変更しない。フィールドが 1 つも無い `{}` を送った場合も `200 OK` を返し、値は変わらない。指定の有無ではなく現在値との差を見るので、同じ値を送っても `UPDATE` と監査ログは発行しない。差はトランザクションの中で利用者の行を `FOR UPDATE` で読み直して見る。アバターのアップロードと同時に来ても 2 つの要求は直列になり、後の要求は先の要求が書いた値との差を書く。読み直した利用者が停止中（強制削除を含む）なら `403` にし、何も書かない。

`avatar_url` を消すときは `{ "clear_avatar_url": true }` を送る。空文字（`""`）では消せず、入力チェックで弾かれる。`bio` の消去は `{"bio": ""}` で行う。`bio` は空文字がそのまま有効な値で、新規登録時も空文字が入り、`NULL` と `""` をアプリ側で区別していない。

### アバターの URL

`avatar_url` はフロントエンドで `<img src>` に流し込むので、`https://` 以外を保存段階で弾く（`payload::users::validate_avatar_url`）。`javascript:`、`data:`、HTTP、相対パスは受け付けない。画面（`ProfileForm.vue`）は URL を入力させないので、この判定は API 側にだけある。

`avatar_url` は本人以外の画面でも `<img src>` に載る（担当者一覧の `AvatarGroup` など）。指定された外部 URL は閲覧者のブラウザが直接取りに行くので、その URL を用意した側はアバターを見た人の IP アドレスと User-Agent を知り得る。アップロードしたアバターは自サーバーから配信するので、この問題は無い。そのため画面からは URL を指定できなくした。この問題は、既に外部 URL を保存している利用者と API からの指定には残る。

アップロードで入る `avatar_url`（`{APP_BASE_URL}/v1/avatars/...`）は、`APP_BASE_URL` が http の開発環境では `https://` で始まらない。サーバーが書き込む値なのでこの制限は掛からず、画面は保存済みの値をそのまま表示する。

### アバターのアップロード

`POST /v1/auth/me/avatar` は画像をアップロードし、`avatar_url` を自サーバーの配信 URL に差し替える。規則は次のとおりである。

- リクエストは `multipart/form-data` で、フィールド `file` を 1 つ送る
- 画像は 2 MiB（`service::avatar::AVATAR_MAX_BYTES`）までで、超えたら `413` を返す。本文全体の上限（`RequestBodyLimitLayer`）はこのルートだけに掛け、multipart の境界とヘッダーの分だけ 64 KiB 広げる。本文はメモリに読む
- 形式はクライアントの content-type を信用せず、先頭バイトで判定する（`service::avatar::detect_image_format`）。それ以外・空は `400`（`unsupported-avatar-format`）、`file` が無ければ `400` を返す
- ドライブと同じストレージバックエンドに `avatar-{uuid v4}.{拡張子}` のキーで置く。`drive_files` の行は作らず、リサイズ・寸法の検査・EXIF の除去はしない
- トランザクションの最初に利用者の行を `FOR UPDATE` で読み直し（`service::avatar::lock_user`）、`avatar_url = {APP_BASE_URL}/v1/avatars/{key}`、`avatar_storage_key = key` にし、監査ログ `user.profile.update`（`changed_fields: ["avatar_url"]`、`PATCH /v1/auth/me` と同じ形）を残す
- 画像の保存に失敗したら、途中まで書かれた画像を消してからエラーを返す
- トランザクションの中で失敗したら、置いた画像を消してからエラーを返す。読み直した利用者が停止中（強制削除を含む）なら `403` にし、同じく置いた画像を消す
- コミットの結果が分からない失敗では、新しい画像も古い画像も消さずにエラーを返す
- 応答は `200 OK` / `UserResponse` である

`avatar_url` の生成に使う `APP_BASE_URL` は OAuth のコールバック URL と同じ設定値で、ブラウザから届くバックエンドの公開 URL にする。

判定する形式は次のとおりである。

| 形式 | 先頭バイト | 拡張子 |
|---|---|---|
| PNG | `89 50 4E 47` | `png` |
| JPEG | `FF D8 FF` | `jpg` |
| GIF | `GIF8` | `gif` |
| WebP | `RIFF????WEBP` | `webp` |

### アバターの配信

`GET /v1/avatars/{key}` はアップロードした画像を認証なしで配信する。`<img src>` から取れる必要があり、Koyori Desktop も同じ URL を使う。キーは UUID v4 で推測できない。

- `key` が `^avatar-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.(png|jpg|gif|webp)$` に一致しなければ `404` を返す
- DB は引かず、`Content-Type` は拡張子から決める。画像が無ければ `404` を返す
- ヘッダは `Content-Type`、`Cache-Control: public, max-age=31536000, immutable`、`Content-Disposition: inline` である。`X-Content-Type-Options: nosniff` は全経路共通の層で付く
- 差し替えるとキーごと変わるので、同じ URL の中身は変わらない

### 画像の片付け

使われなくなった画像は、DB の更新をコミットした後に消す。消すのに失敗しても応答は成功のままにし、`tracing::warn!` で記録する。孤児の画像が残るだけで、利用者から見える状態は正しい。

| 契機 | 消す画像 |
|---|---|
| 再アップロード | 直前の `avatar_storage_key` |
| `PATCH /v1/auth/me` で `clear_avatar_url: true`、または `avatar_url` を別の URL に変更 | 直前の `avatar_storage_key`。列は `NULL` に戻す |
| 管理者による利用者の削除（`DELETE /v1/admin/users/{id}`） | 対象の利用者の `avatar_storage_key` |

アバター以外の項目だけを変える `PATCH` では消さない。管理者による利用者の削除だけは、消すのに失敗したら `500` を返し、キーを削除待ちの表（`retired_storage_keys`）に残す（[利用者の強制削除](/dev/features/admin)）。削除した利用者の画像が公開されたまま残らないよう、やり直しで消し直せるようにするため。

### アクセストークン

PAT 自体の認可設計の定義元は[個人アクセストークンの認可](/dev/design/personal-access-tokens-authz)である。`GET /v1/personal_tokens` は自分（`user_id`）のトークンのうち `revoked = false` で、結び付いたテナントが 1 件以上あるものを、名前の昇順（同名は `id` 順）で `PersonalTokenResponse` の配列として返す。テナントが尽きたトークン（結び付け先のテナントがすべて削除されたもの）は、認証にも通らないので出さない。`GET /v1/personal_tokens/{id}` も同じ条件で、尽きたトークンは 404 を返す。平文トークン・ハッシュは含まず、1 件も持たない場合は空配列を返す。

`POST /v1/personal_tokens` の `tenant_ids` は、重複を含めて 20 件までである。件数の検査は重複をまとめる前に行うので、同じ id を並べて 21 件にすると、まとめれば 20 件以下でも 400 になる。`project_ids` を渡すときは、同じく重複を含めて 1〜100 件で、外れると 400 になる。

平文トークンは発行直後の応答でしか取得できない。`DELETE /v1/personal_tokens/{id}` は行を消さず `revoked` フラグを立て、冪等である。取り消したトークンは一覧に出なくなる。

MCP の OAuth の許可は PAT と同じ表の行だが、この 3 つの API には出ない。単体取得と取り消しは 404 を返す。

### 連携中のアプリ

連携中のアプリは、利用者が MCP の OAuth の同意画面で接続を許可したクライアントである。規則の定義元は [MCP サーバーの OAuth での接続](/dev/features/mcp#oauth-での接続)である。

`GET /v1/oauth_grants` は、自分の許可のうち使えるものを、クライアントの名前の昇順（同名は `id` 順）で返す。次のものは出さない。

- 取り消した許可
- 期限の切れた許可
- 結び付いたテナントが尽きた許可
- サーバーが許可するクライアントの一覧に無いクライアントの許可

`DELETE /v1/oauth_grants/{id}` は許可を取り消し、そのアクセストークンとリフレッシュトークンを使えなくする。取り消した許可にも 204 を返す。他人の許可と PAT の id は 404 を返す。
解除したクライアントをもう一度使うには、クライアントから接続し直して同意する。

### Koyori Desktop の端末

Device Token の規則の定義元は [Bearer 認証・認可の「Desktop 認証」](/dev/design/personal-access-tokens-authz)である。

- `GET /v1/users/me/devices` は、失効済み・期限切れと、パスワードの変更などで無効になった（`sessions_revoked_at` 以前に発行した）端末を除いて新しい順に返す
- `DELETE /v1/users/me/devices/{id}` は `revoked_at` を立てるだけで行は残り、一覧からは消える。その端末は次の要求から `401` になる

### 他の利用者のプロフィール

テナントのメンバーは、同じテナントに関わる人のプロフィールを見られる（TASK-257）。ユーザー名・自己紹介・アバターは本人がプロフィール設定で編集し、部署・役職・チームはテナント Admin / オーナーがメンバー設定（`PUT /v1/tenants/{id}/members/{user_id}`）で編集する（TASK-334）。

返すのは `id` / `username` / `account_kind` / `bio` / `avatar_url` / `department` / `position` / `team` / `membership` の 9 項目だけである。部署・役職・チームはこのテナントでの値で、未設定・ゲストでは null になる。`membership` は対象の利用者とこのテナントとの関わり方（`Owner` / `Member` / `Guest`）で、TASK-515 で足した。閲覧者はテナントに入れる人に限られるので、誰がゲストかを見られるのはテナントのオーナー・メンバーだけである。メールアドレス・管理者フラグ・凍結フラグ・2FA の有効状態・`has_password` は返さない。自分自身を指定しても同じ形で返す。

このプロフィールは、プロフィールのページのほか、コメント・説明文のメンションのチップのカード（[プロフィールのカード](/dev/features/tasks/collaboration#プロフィールのカード)）にも出る。カードは名前とアバターを先に出し、所属・自己紹介・`membership` から作る「ゲスト」の表示を、このプロフィールが返ってから足す。

### 開発者モード

開発者モードを有効にすると、右クリックのメニューに ID（UUID）をコピーする項目が出る（TASK-639）。API や CLI に ID を渡すときに使う。

| 対象 | 入口 | 項目 |
|---|---|---|
| 利用者 | アバター（`UserAvatar`）の右クリック。利用者の `id` を渡している所だけ | 「ユーザー ID をコピー」 |
| プロジェクト | サイドバーのプロジェクトの見出しの右クリック。中のリンクは除く | 「プロジェクト ID をコピー」 |
| テナント | レールのアイコンの右クリック・長押しと、サイドバーの見出しの「…」 | 「テナント ID をコピー」 |

- テナントの「表示 ID をコピー」（URL のスラッグ）は、開発者モードに関係なく出す
- 無効なとき、またはまだ `GET /v1/auth/me` が返っていないときは、利用者とプロジェクトの右クリックに触れず、ブラウザの標準のメニューを出す
- 値はアカウント（`users.developer_mode`）に保存し、端末をまたいで引き継ぐ。既定は無効である

### レビューの自動化

本人名義の自動の承認・変更要求を、本人のアカウント設定でそれぞれ ON / OFF できる（TASK-685）。対象は GitHub・Forgejo の全プロジェクトで共通である。GitLab の Bot の動作には効かない。

- 保存先は `users.review_auto_approve` と `users.review_auto_request_changes` で、既定はどちらも有効である。連携を解除しても端末を変えても消えない。利用者を消しても行は墓標として残り、この 2 列の値もそのまま残るが、削除した利用者（墓標）と凍結した利用者は `is_suspended` で判定から外すので本人名義の投稿には使われない。トークンを引いてから PR のロックを待つ間に削除された場合も、ロックの後の読み直しで外れる。読み直しの後、外部へ送るまでの間に凍結や削除をされた場合は、本人名義で投稿することがある
- 設定を変えてもジョブは作らず、投稿済みの決定も書き換えない。OFF にしても、他人の投稿・指摘の集計・再レビュー待ち・要約コメント・通知は変わらない
- 承認の OFF は再承認も止める。変更要求の OFF は新規の変更要求と承認の取り消しの両方を止め、既存の承認は残る。残った変更要求は本人がホストで手動で解消する
- 判定は要約ジョブが投稿のたびに利用者の行から読み、PR ごとのロックを取った後に読み直す。ロックを待つ間に変わった設定は次の判定から効く。外部への送信中の取り消しは保証しない。設定を読めないときは投稿しない（ジョブを再試行する）

## データ

このページで扱う `users` の列は次のとおりである。

| 列 | 説明 |
|---|---|
| `username` | ユーザー名。一意制約は無い |
| `bio` | 自己紹介。空文字が有効な値である |
| `avatar_url` | アバターの URL |
| `avatar_storage_key` | アップロードした画像のキー。URL を指定しているときは `NULL`。キーがあるとき `avatar_url` はその配信 URL（`/v1/avatars/{key}` で終わる）であり、CHECK（`users_avatar_storage_key_url_check`）が縛る |
| `developer_mode` | 開発者モード（`boolean`、既定 `false`） |
| `review_auto_approve` | 本人名義で自動承認するか（`boolean`、既定 `true`） |
| `review_auto_request_changes` | 本人名義で自動で変更を要求し、承認を取り消すか（`boolean`、既定 `true`） |

`username` / `bio` / `avatar_url` / `avatar_storage_key` / `developer_mode`、部署・役職・チームの列、Device Token の定義は [m20261210120000_initial_schema.sql](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261210120000_initial_schema.sql) にある。`review_auto_approve` と `review_auto_request_changes` は [m20261225045000_user_review_automation.rs](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261225045000_user_review_automation.rs) で足した。

## API

| メソッド | パス | 説明 |
|---|---|---|
| PATCH | `/v1/auth/me` | 自分のプロフィールを更新し、`UserResponse` を返す |
| POST | `/v1/auth/me/avatar` | アバター画像をアップロードする |
| GET | `/v1/avatars/{key}` | アップロードしたアバター画像を配信する |
| GET | `/v1/personal_tokens` | 自分のトークンの一覧 |
| POST | `/v1/personal_tokens` | トークンを発行する |
| DELETE | `/v1/personal_tokens/{id}` | トークンを取り消す |
| GET | `/v1/oauth_grants` | 連携中のアプリ（自分の MCP の OAuth の許可）の一覧 |
| DELETE | `/v1/oauth_grants/{id}` | 連携中のアプリの接続を解除する |
| GET | `/v1/users/me/devices` | 承認した端末の一覧 |
| DELETE | `/v1/users/me/devices/{id}` | 端末を失効させる |
| POST | `/v1/desktop/auth/codes` | Koyori Desktop の承認コードを発行する |
| GET | `/v1/tenants/{tenant_id}/users/{user_id}` | 他の利用者のプロフィール（`UserProfileResponse`）を返す |

`PATCH /v1/auth/me` の本文（`UpdateProfileRequest`）は次のとおりである。文字数は UTF-16 コードユニットではなく Unicode コードポイント単位で数える。`avatar_url` と `clear_avatar_url: true` は同時に指定できず、`400 Bad Request` を返す。

| フィールド | 型 | 制約 | 省略時 |
|---|---|---|---|
| `username` | `string?` | 3〜255 文字 | 変更しない |
| `bio` | `string?` | 1000 文字以内 | 変更しない |
| `avatar_url` | `string?` | 2048 文字以内、`https://` で始まる | 変更しない |
| `clear_avatar_url` | `bool` | | `false` |
| `developer_mode` | `bool?` | | 変更しない |
| `review_auto_approve` | `bool?` | | 変更しない |
| `review_auto_request_changes` | `bool?` | | 変更しない |

`GET /v1/auth/me`（`UserResponse`）は `has_password: bool`、`developer_mode: bool`、`review_auto_approve: bool`、`review_auto_request_changes: bool` を返す。ハッシュそのものは返さない。`developer_mode` とレビューの 2 値は他の利用者のプロフィール（`UserProfileResponse`）には出さない。レビューの 2 値を返さない旧い応答は、どちらも有効として読む。`null` は省略と同じく変更しない。

## 認可

| 操作 | 誰が | スコープ |
|---|---|---|
| プロフィールの更新・アバターのアップロード | ログイン中の本人（`CurrentUser`） | セッション専用。下の表のとおり拒否する |
| アバターの配信 | 誰でも | 認証不要 |
| トークンの一覧・発行・取り消し | ログイン中の本人。発行は選んだすべてのテナントに所属していること（プロジェクトだけに参加する利用者を除く） | セッション専用。PAT は `403` |
| 連携中のアプリの一覧・解除 | ログイン中の本人 | セッション専用。PAT は `403` |
| 端末の一覧・失効 | ログイン中の本人 | セッションと Device Token。PAT は `403`。Device Token で失効できるのはその端末自身だけで、別の端末を指定すると `403` |
| 他の利用者のプロフィール | テナントのオーナー・テナントメンバー | PAT は `read:tenant` を要求する（メンバー一覧と同じ） |

`GET /v1/auth/me` は Desktop の Device Token も通すが、更新は通さない。開発者モードも同じ `PATCH /v1/auth/me` で変えるので、変えられるのは本人のセッションだけである。`CurrentUser` の拒否は次のとおりである。PAT で自分のプロフィールを書き換えられないことは、[個人アクセストークンの認可](/dev/design/personal-access-tokens-authz)の「アカウント API は PAT 非対応」に沿う。

| 状態 | 応答 |
|---|---|
| 未ログイン | `401` |
| `Authorization: Bearer` 付き（有効な PAT・Device Token） | `403`。アカウント API は Bearer 非対応 |
| 無効な Bearer（存在しない・失効・期限切れ） | `401` |
| 2FA の途中（half-authed） | `403` |
| 凍結済みの利用者 | `403` |
| 入力チェック違反 | `400` |

他の利用者のプロフィールの結果は次のとおりである。閲覧者の判定はテナントの所属判定（`ensure_tenant_access`）を通し、対象者の判定は `tenant_members` の行と[テナント / プロジェクト認可](/dev/design/tenant-project-authz)の既存関数（`is_tenant_owner` / `explicit_member_project_ids`）で行う。

| 状況 | 結果 |
|---|---|
| 閲覧者がテナントのオーナー・テナントメンバーで、対象がそのテナントのオーナー・メンバー・ゲスト | `200` |
| 閲覧者がテナントに入れない。ゲストと、テナントの 2FA 強制を満たさない場合を含む | `403` |
| 対象がそのテナントに関わっていない / 存在しない | `404` |

## 画面

### プロフィール

| 項目 | 値 |
|---|---|
| URL | `/settings/profile` |
| ページファイル | `apps/frontend/src/pages/settings/profile/+Page.vue` |
| 入口 | サイドバー下端のユーザーパネルの歯車、プロフィールカードの「プロフィールを編集」 |

テナントに紐づかない個人の設定なので、テナントスコープ（`/{tenant}/...`）の外に置く。左のサイドバーには、左端のテナントのレールで選んでいるテナントのナビ（ホーム・My Tasks・カレンダー・プロジェクト一覧）を出す。左にアカウント設定のナビ、右にプロフィールのフォームを並べる。

ナビは 8 項目を表示する。

- リンクとして機能するのは「プロフィール」「環境設定」「テーマ」「セキュリティ」「アクセストークン」「連携中のアプリ」の 6 項目である
- 「通知」「セッション」は `aria-disabled` の押せない項目として並べる
- 環境設定で「実験的機能を表示する」を有効にしたときだけ、区切り線の下に「実験的機能」（`/settings/experiments`）が加わる。この設定はナビの項目を出すだけで、機能ごとの有効・無効はそのページのフラグで切り替える（現在のフラグは「ガントチャート」（`koyoriArcIntegration`）だけ）
- 項目は `apps/frontend/src/components/settings/AccountSettingsNav.vue` の `items` に定義する。`href` を足すとその項目が有効になる

環境設定（`/settings/preferences`）と実験的機能の値はブラウザの localStorage に保存する。アカウントには保存しないので、ほかの端末や別のブラウザには引き継がれない。環境設定の項目は「実験的機能を表示する」「絵文字の字」「タスク一覧でサブタスクを最初から展開する」「タスク一覧にブロック関係の印を出す」「タスク作成時に自分を担当者にする」「ガントに稲妻線を出す」「ガントに依存の矢印を出す」「タスクの作成で、日付を選んだら次の行へ進む」の 8 つで、定義は `apps/frontend/src/lib/preferences.ts` の `PREFERENCE_TABLE` に置く。

環境設定のページの下には、localStorage の一覧とは別にアカウントに保存する欄を置く。端末設定の一覧の下、開発者向けの前に「レビュー」の欄（`ReviewSettingsSection.vue`）があり、「変更を自動で要求する」「自動で承認する」の切り替えを並べる。GitHub・Forgejo の全プロジェクトで本人名義の投稿に効くことと、連携する前でも保存できることを欄の説明に書く。その下に「開発者向け」の欄（`DeveloperModeSection.vue`）があり、開発者モードの切り替えを出す。どちらもアカウントに保存し、ほかの端末にも引き継ぐ。

- 表示は `GET /v1/auth/me` の値に従う。取得前は操作できない。レビューの欄は 2 値が boolean で返るまで操作できず、旧いサーバーで設定できたように見せない
- 切り替えると `PATCH /v1/auth/me` に切り替えたキー 1 個だけを送り、成功したら応答の `UserResponse` で `/v1/auth/me` のクエリと認証ストアを更新してから表示を変える。保存前から飛んでいた取得の応答は、保存結果を上書きしない。同じ画面の `PATCH /v1/auth/me` が飛んでいる間は、どちらの欄も操作できない
- 失敗したら表示は元のままで、「保存できませんでした。時間をおいて再度お試しください。」を操作した欄に出す。結果は `/v1/auth/me` の再取得で確かめる
- 保存処理は `useProfileToggle.ts` に共通化し、両方の欄が使う

テーマ（`/settings/theme`）は、画面の配色（ライト／ダーク）を `ThemeSwitch` で切り替える。選んだ値は localStorage の `koyori-theme` に残し、アカウントには保存しない。まだ選んでいなければ OS の配色に合わせる。head の `themeScript`（`apps/frontend/src/pages/+Head.vue`）が、描画の前に `html` の `data-theme` を `light` か `dark` に決める。

画面上部のパンくずは実データから組む（[パンくず](/dev/frontend/breadcrumbs)）。設定系の画面は `プロフィール` のように一段で出し、`Account settings` に当たる中間の段は置かない。

フォームの挙動は次のとおりである。

- 初期値は `GET /v1/auth/me` の結果である
- アバターはプレビューと「画像を選ぶ」「削除」のボタンである。URL の入力欄は無い。「画像を選ぶ」ボタンで PNG / JPEG / GIF / WebP を選ぶと、その場で `POST /v1/auth/me/avatar` に送る。「変更を保存」は要らない
- 2 MiB を超える画像は送る前に止める
- アップロードに成功したら応答の `UserResponse` で `/v1/auth/me` のクエリと認証ストアを更新し、プレビューを新しい画像にする。失敗は `413`（サイズ）/ `400`（形式）/ それ以外で文言を分けて出す
- 「削除」ボタンはプレビューを頭文字に戻す。この時点では保存せず、保存すると `clear_avatar_url` を送る。削除の後に画像を選ぶと削除は取り消される
- アップロード中は「削除」と「変更を保存」を、保存中は「画像を選ぶ」と「削除」を押せなくする。どちらの通信もアバターを書き換えるので、重なると応答の届く順によって画面とサーバーの状態が食い違う
- 保存済みの値はスキームを問わずプレビューする。`APP_BASE_URL` が http の開発環境で、アップロードした画像を表示するためである
- 保存すると `PATCH /v1/auth/me` を送り、成功したら `/v1/auth/me` のクエリを無効化してサイドバーの表示名・アバターにも反映する
- ユーザー名と自己紹介の入力チェックは送信前（`onSubmit`）と項目からフォーカスが外れたとき（`onBlur`）の両方で走り、条件は API 側と同じものを持たせる

### アクセストークン

| 項目 | 値 |
|---|---|
| URL | `/settings/tokens` |
| ページファイル | `apps/frontend/src/pages/settings/tokens/+Page.vue` |
| 本体 | `apps/frontend/src/components/settings/AccessTokensSection.vue` |

- 一覧の各行に、トークン名、末尾 4 文字だけの伏せ字（`pat_••••••7f3a`）、結び付いたテナントの名前、スコープ数、有効期限、最終使用日時を表示する。テナントは 2 件まで全部、3 件以上は「A、B ほか n 件」とする。スコープの内訳は「スコープを表示」のドロップダウンで開く
- 発行は「トークンを発行」でフォームを開き、`POST /v1/personal_tokens` を送る
- 平文トークンは発行後にコピー付きで 1 度だけ表示し、再表示できないことを明記する
- 取り消しは確認ダイアログを経て `DELETE /v1/personal_tokens/{id}` を送る
- 所属するテナントが無い利用者には発行ボタンを無効にし、その旨を表示する。`403` が返った場合は、本文の `message` が `2fa-setup-required` なら、選んだテナントのどれかが 2 段階認証を必須にしていることを伝えて設定を促し（API は該当のテナントを返さない）、`tenant-membership-missing` なら選んだテナントに所属していないことを伝える。それ以外の `403` は原因を言わず、発行できなかったことだけを伝える
- 取り消しの確認ダイアログには、結び付いたテナントの名前をすべて出す

発行フォームの項目は次のとおりである。

| 項目 | 内容 |
|---|---|
| トークン名 | 1〜100 文字 |
| テナント | 自分が所属するテナント（プロジェクトだけに参加するテナントを除く）。複数選べ、1 件以上必須（API は 1〜20 件）。候補が 1 件なら選択済みで、2 件以上なら未選択から始める。選ばずに送るとエラーを出して送らない。1 件でもフォームに出す |
| 有効期限プリセット | 30日 / 90日（既定）/ 1年 / 無期限 |
| スコープ | backend の全 16 種。1 つ以上必須で、説明付きのチェックボックスである |
| プロジェクトの絞り込み（`project_ids`） | 常に `null`（テナント内の全プロジェクト）で送る |

### 連携中のアプリ

| 項目 | 値 |
|---|---|
| URL | `/settings/apps` |
| ページファイル | `apps/frontend/src/pages/settings/apps/+Page.vue` |
| 本体 | `apps/frontend/src/components/settings/ConnectedAppsSection.vue` |
| 入口 | アカウント設定のナビの「連携中のアプリ」 |

- 一覧の各行に、クライアントの名前、`client_id` の host、結び付いたテナントの名前、スコープ数、期限、最終使用日時を表示する。名前はクライアントの自己申告なので、host を並べて出す。スコープの内訳は「スコープを表示」のドロップダウンで開く
- 1 件も無ければ「連携中のアプリはありません。」を表示する
- 「接続を解除」は確認ダイアログを経て `DELETE /v1/oauth_grants/{id}` を送り、一覧を取り直す。ダイアログには、クライアントの名前と host、結び付いたテナントの名前をすべて出す
- 接続の許可はこの画面では行わない。MCP クライアントが開く[同意画面](/dev/features/mcp#画面)で行う

### セキュリティ

パスワードと OAuth 連携を「サインインできる方法」としてまとめて管理し、2 段階認証（TOTP）と Koyori Desktop の端末も扱う画面である。OAuth の認可フローと解除規則の定義元は [OAuth ログイン](/dev/features/auth/oauth)、2 段階認証の規則の定義元は [2 段階認証](/dev/features/auth/2fa)である。

| 項目 | 値 |
|---|---|
| URL | `/settings/security` |
| ページファイル | `apps/frontend/src/pages/settings/security/+Page.vue` |
| 本体 | `apps/frontend/src/components/settings/AuthMethodsSection.vue` |
| パスワード行 | `apps/frontend/src/components/settings/PasswordMethodRow.vue` |
| 2 段階認証 | `apps/frontend/src/components/settings/TwoFactorSection.vue` |

1 枚のカードに「パスワード」「連携済み」「追加できる連携」を上から並べる。

パスワードの行は `GET /v1/auth/me` の `has_password` で出し分ける。

| 状態 | ボタン | 送信先 | 入力 |
|---|---|---|---|
| 設定済み | パスワードを変更 | `POST /v1/auth/password/change` | 現在 + 新しい + 確認 |
| 未設定（OAuth のみ） | パスワードを設定 | `POST /v1/auth/password` | 新しい + 確認 |

変更はすべてのセッションと PAT を失効させるので、フォームを開いた時点でその旨を出す。成功したら `/signin` へフルページ遷移し、サインイン画面はなぜサインアウトされたのかを表示する。

入力チェックは `lib/auth-methods.ts` の `validatePasswordForm` である。8 文字以上、確認との一致に加え、変更のときだけ「現在のパスワードが空でない」「現在と同じ値でない」を見る。強度表示はサインアップと同じ `PasswordStrengthBar` を使う。

OAuth 連携は次のとおりである。

- 連携済みは `GET /v1/auth/oauth/connections` で取り、プロバイダー名、`provider_email`、接続日時、self-hosted の `instance_url` を出す。プロバイダー名は、一覧に在る instance なら運用者が設定した表示名にする
- 解除は確認を挟んで `DELETE /v1/auth/oauth/connections/{provider}` を送る。self-hosted は `instance_url` をクエリに添える
- 追加できる連携は `GET /v1/auth/oauth/providers` のうち未連携のものである。連携済みかどうかは開始用 slug ではなく `connection_provider`（連携一覧が返す識別子）で突き合わせる。連携一覧を取得できるまでは、取得に失敗したときも含めて候補を出さない
- self-hosted と Forgejo は、運用者が許した instance ごとに入口がある。連携済みかどうかは `instance_url` まで比べ、未連携の instance だけを表示名で候補に出す。URL は入力させない。backend も同じインスタンスの別アカウントの接続を `409` で弾き、同じアカウントの接続し直しはトークンの更新になる
- 「連携する」で既存の OAuth 開始 URL へフルページ遷移する。`redirect_after` にはこの画面のパスだけを渡す。プロバイダー側のエラーは backend が `?oauth_error=` を付けて同じ画面に戻す
- 連携の開始は、ボタンと再認証の後の再開で同じ処理を通す。移る直前に連携一覧をもう一度見て、連携済みか、取得に失敗していれば始めずに知らせる
- 開始 URL の組み立てとプロバイダー表示名は、サインイン画面の `OAuthButtons` と共通の `lib/oauth-providers.ts` に置く

「連携しました」「パスワードを変更しました」は、URL のクエリではなく `lib/one-time-notice.ts` のマーカー（sessionStorage）を根拠に出す。マーカーは操作を始める側が置き、戻ってきた画面が 1 回だけ消費する。連携についてはさらに、`GET /v1/auth/oauth/connections` にその接続が実際に入っていることまで確かめてから出す。マーカーにはプロバイダー名だけでなく `connection_provider` とインスタンス URL も入れて、開始したその接続が入ったことを確かめる。

backend は「その連携がログイン用の最後の 1 件 かつ パスワード無し かつ パスキー無し」のとき解除を `403 oauth-last-auth-method` で拒む。連携専用のプロバイダー（PR 承認用の GitHub と Discord。`sign_in: false`）の連携は数えない。画面はこの判定を先取りして注意書きを出すだけで、可否はサーバーの応答に従う。先取りの数え方（`countAuthMethods`）は backend と揃えてパスキーも数えるので、この画面は件数を見る目的で `GET /v1/auth/passkeys` も呼ぶ。

認証方法の下に 2 段階認証の欄を置く。`GET /v1/auth/me` の `totp_enabled` で出す操作を変える。

| 状態 | 操作 | 送信先 | 入力 |
|---|---|---|---|
| 無効 | 有効にする | `POST /v1/auth/2fa/totp/setup` → `POST /v1/auth/2fa/totp/verify-setup` | QR コードを読み取った後の初回コード |
| 有効 | 無効にする | `DELETE /v1/auth/2fa/totp` | TOTP のコードかリカバリーコード |
| 有効 | リカバリーコードを再生成 | `POST /v1/auth/2fa/recovery-codes/regenerate` | TOTP のコードだけ |

- QR コードと手入力用の URI、リカバリーコードの表示は、ログイン時のセットアップ（`/auth/2fa`）と同じ部品（`TwoFactorSetupForm`・`TwoFactorVerifyForm`・`RecoveryCodesPanel`）を `embedded` で埋め込む
- リカバリーコードは画面の状態にだけ置き、保存の確認を押すか閉じると消す。コードを返す 2 つの mutation は `gcTime: 0` にし、成功後に `reset()` して TanStack Query のキャッシュにも残さない
- 操作が成功したら `/v1/auth/me` を取り直す。失敗したときは状態の表示を切り替えない
- 無効化が `403` のときは、所属するテナントが 2 段階認証を必須にしているので無効化できないことを表示する（[テナントの強制](/dev/features/auth/2fa#テナントの強制)）
- `429` のときは 30 秒のあいだ送信を止める。上限そのものは backend が守る
- 有効化の開始が `409` のときは、別の画面で設定済みとして `/v1/auth/me` を取り直す
- 応答待ちのあいだはキャンセルを押せなくする。初回コードの検証中は「有効にする」も止める。検証中に新しいセットアップを始めると、backend が秘密を入れ替え、古い秘密で通った検証が新しい秘密を検証済みにしてしまう。別のタブから同じ順で操作した場合は画面では防げない

2 段階認証の欄の下に、承認した Koyori Desktop（Device Token）の一覧と失効を出す（`apps/frontend/src/components/settings/DevicesSection.vue`）。各行に端末名、末尾 4 文字だけの伏せ字、有効期限、最終使用を出し、失効は確認ダイアログを経る。

### Koyori Desktop の承認

承認は `/desktop/authorize`（`apps/frontend/src/pages/desktop/authorize/+Page.vue`）で行う。

- Desktop が開いたクエリ（`port` / `code_challenge` / `state` / `name`）を `lib/desktop-authorize.ts` で検証する。`port` は 1024〜65535 の整数のみである
- 承認で `POST /v1/desktop/auth/codes` を呼んで `http://127.0.0.1:{port}/callback?code=&state=` へ遷移する
- 未ログインなら戻り先を `lib/one-time-notice.ts` のマーカーに置いてサインインへ送り、パスワードでのサインイン後にこの画面へ戻す
- OAuth でのサインインは戻らないので、Desktop からやり直す

### 他の利用者のプロフィール

| 項目 | 値 |
|---|---|
| URL | `/{tenant}/users/{user_id}` |
| ページ | `apps/frontend/src/pages/@tenant/users/@userId/+Page.vue` |
| 入口 | タスク詳細の担当者名・コメントの投稿者・テナント設定のメンバー一覧の名前 |

部署・役職・チームは値のあるものだけを username の下に出す。自分のときだけ「プロフィールを編集」を出す。

## 未実装と既知の制限

モックアップにあるが、実装していない項目は次のとおりである。

| 項目 | 理由 | 必要な作業 |
|---|---|---|
| 表示名（Display name） | `users` に列が無い | マイグレーションで列を追加し、`UserResponse` と `UpdateProfileRequest` に載せる |
| タイムゾーン | `users` に列が無い | 同上。加えて日時表示側の適用箇所を決める必要がある |
| 言語 | `users` に列が無い | 同上。i18n の仕組み自体がまだ無い |
| メールアドレスの変更 | 変更後の再確認の流れが無い（`email_verification` は新規登録用） | 変更要求、新アドレスへの確認メール、確認後の反映の経路を新設する |
| 通知 / セッションの各画面 | 画面が無い | 通知は `/v1/users/me/notification-settings/{project_id}` が既にある |
| パスキーの管理 | 認証方法とは別タスク（TASK-189）。[パスキーの未実装](/dev/features/auth/passkeys#未実装と既知の制限) | セキュリティ画面にセクションを足す。API は既にある |
| トークンのプロジェクト絞り込み | アクセストークン画面の対象外 | API（`project_ids`）は既にある。フォームに選択 UI を足す |

ほかの制限は次のとおりである。

- `users.username` の一意制約は入れていない
- アップロード画像の片付けに失敗すると、孤児の画像がストレージに残る

## 決定の記録

| 日付 | 決定 | 理由 |
|---|---|---|
| 2026-08-19 | `/settings/profile` をテナントスコープの外に置く | テナントに紐づかない個人の設定である |
| 2026-08-19 | `users.username` に一意制約を入れず、同名を許す | 記録なし |
| 2026-08-19 | `bio` に `clear_bio` を用意しない | `bio` は空文字がそのまま有効な値で、新規登録時も空文字が入るので、消去は `{"bio": ""}` で足りる |
| 2026-08-19 | `avatar_url` の消去は `clear_avatar_url` のフラグで行う | `avatar_url` は `https://` で始まることを要求するので空文字は入力チェックで弾かれる。既存の `PATCH .../tasks/{id}`（`UpdateTaskRequest`）が nullable な項目に `clear_*` を持たせているのと同じ形にする |
| 2026-08-24 | `avatar_url` は `https://` だけを受け付ける | `javascript:` や `data:` を保存できるとそのまま描画経路に載る。HTTP は mixed content で表示できない |
| 2026-09-05 | パスワードの変更後は `/signin` へフルページ遷移する | クライアントルーティングにすると、失効済みのセッションで取ったキャッシュを持ち越す |
| 2026-09-05 | 最後の認証方法の注意書きは先取りに留め、可否はサーバーの応答に従う | 画面が数えた後に別のタブで増減されうる |
| 2026-09-05 | 開始 URL とプロバイダー表示名を `lib/oauth-providers.ts` で共有する | 片方だけ直すと画面ごとに名前や戻り先が食い違う |
| 2026-09-07 | 成功通知はクエリではなく sessionStorage のマーカーを根拠にする | クエリだけで判定すると、その URL を開かせるだけで、連携していない人に「連携しました」を、変更していない人に「失効しました」を読ませられる |
| 2026-09-07 | 連携の成功通知は連携一覧に接続が入っていることまで確かめる | 承認の途中で失敗してこの画面に戻らなかったとき、マーカーだけが残って次の来訪で誤って出るのを防ぐ |
| 2026-09-07 | マーカーに `connection_provider` とインスタンス URL も入れる | プロバイダー名だけで比べると、GitLab セルフホストのインスタンス A を連携済みのまま B の承認を中断した人に、A を見て「連携しました」が出る |
| 2026-09-07 | 連携済みの判定は `connection_provider` で突き合わせる | 汎用 OIDC は開始用 slug が `oidc`、連携一覧の識別子が `oidc:{issuer}` で形が違い、slug で比べると連携済みでも候補に残り続ける |
| 2026-09-10 | パンくずに `Account settings` の中間の段を置かない | その名で開ける画面が無い |
| 2026-09-24 | Desktop の承認の戻り先は認証ガードに任せず、マーカーに置く | 認証ガードに任せるとクエリが落ちる |
| 2026-10-15 | 対象がテナントに関わらない場合を `403` にせず `404` にする | `users` はテナント横断の表で、`403` と `404` を分けると任意の UUID について利用者が実在するかを調べられる |
| 2026-10-16 | アバターの画像を消す専用の API を設けない | `clear_avatar_url` で足りる |
| 2026-10-16 | 本文全体の上限を multipart の分だけ 64 KiB 広げる | 上限ちょうどの画像を multipart の境界とヘッダーのせいで落とさない |
| 2026-10-16 | 古い画像はコミットの後に消し、失敗しても応答は成功のままにする | 孤児の画像が残るだけで、利用者から見える状態は正しい |
| 2026-10-17 | メンションの宛先は username でなく利用者 ID で決める | 同名の利用者が同じプロジェクトにいても補完で選んだ一人にだけ届き、改名してもマーカーが切れない |
| 2026-11-07 | ヘッダーの歯車はテナント設定ではなくアカウント設定（`/settings/profile`）を開く | 歯車からは自分の設定が開くと期待される。テナント設定はヘッダーのテナント切り替えのメニューからも開ける |
| 2026-11-07 | リカバリーコードを返す mutation は `gcTime: 0` にし、成功後に `reset()` する | 閉じた後も QueryClient に残ると、同じタブの別の画面や開発ツールから読み出せる。コードは応答を受けた直後の表示にしか使わない |
| 2026-11-09 | タスク一覧のサブタスクの初期展開は環境設定（localStorage）に置き、URL やプロジェクト設定にしない | 共有した相手の見え方を変える値ではなく、読む人の好みなので端末ごとでよい |
| 2026-11-14 | 配色の切り替えはヘッダーではなくアカウント設定の「テーマ」ページに置く | 頻繁に替える設定ではない |
| 2026-11-14 | task 側の暗い配色の条件は `html` の `data-theme` が `light` でないこと | ui の既定が暗い配色で、属性が無いときも ui と同じ配色になる |
| 2026-11-17 | プロフィール画面からアバターの URL 入力欄を外し、画像のアップロードだけにする。`PATCH /v1/auth/me` の `avatar_url` は残す（TASK-551） | URL 欄はアップロードが無かった頃の代わりで、外部 URL は閲覧者の IP アドレスと User-Agent を URL の持ち主に渡す。API は既存の値と利用者を壊さないよう変えない |
| 2026-11-19 | MCP の OAuth で許可した接続を、アクセストークンのページではなく新しいページ「連携中のアプリ」（`/settings/apps`）に出す（TASK-563） | PAT は利用者が発行するもので、許可はクライアントが求めて利用者が与えるものである。一覧を分けると、解除する対象を探しやすい |
| 2026-11-25 | タスク作成の日付パネルで行を自動で進めるかは環境設定（localStorage）に置き、既定は有効にする（TASK-588） | 入力の癖の好みなので端末ごとでよい。進めるのは開始予定日を選んだ後だけで、期限だけを入れる流れは変えない |
| 2026-11-28 | 全幅のヘッダーを廃止し、歯車と利用者メニューをサイドバー下端のユーザーパネルへ移す。押しても何も起きなかった「通知」は出さない（TASK-601） | テナントの切り替えを左端のレールに移すと、ヘッダーに残るのはアカウントの導線だけになる。通知の設定ページはまだ無い |
| 2026-11-30 | タスク一覧の行のブロック関係のチップを出すかは環境設定（localStorage）に置き、既定は有効にする（TASK-610）。切り替えるのはチップとカードだけで、一覧の既定の `-is:blocked` と隠した件数の表示は変えない | 行の情報量の好みなので端末ごとでよい。既定の絞り込みまで切り替えると、同じ URL を開いた人どうしで一覧の中身が変わる |
| 2026-12-06 | 開発者モードは `users.developer_mode` に持ち、`PATCH /v1/auth/me` で変える。テナントの「表示 ID をコピー」は残し、UUID のコピーを足す（TASK-639） | 端末をまたいで引き継ぐため、localStorage の環境設定には置かない。本人だけが変える値の入口は `PATCH /v1/auth/me` が既にあり、認証と省略の規則をそのまま使える。スラッグは URL に出ているが、UUID は画面から取れない |
| 2026-12-23 | 自動の承認・変更要求は本人のアカウント設定（`users.review_auto_approve` / `users.review_auto_request_changes`）に持ち、GitHub・Forgejo の全プロジェクトに共通で効かせる。自動の変更要求を OFF にしたら既存の承認の取り消しも止める（TASK-685） | 投稿は本人の名義で、同じ PR に複数プロジェクトが連携するため、プロジェクトごとの設定では同じ人の投稿の可否が場所で変わる。取り消しも同じ `REQUEST_CHANGES` の投稿であり、OFF の本人名義で送らない。承認を OFF にしても既存の承認が残りうることは画面に示す |
| 2026-12-24 | アバターのコミットの結果が分からないときは、新旧どちらの画像も消さない（TASK-845） | コミットが通っていた場合に新しい画像を消すと、`avatar_url` が無い画像を指す。孤児の画像が残る方がよく、テナントとプロジェクトのアイコンも同じ扱いにしている |
| 2026-12-27 | 連携の追加から instance の URL の入力欄を外し、許可の一覧の instance を表示名で候補に出す（TASK-926） | 受け付ける instance は運用者が決めているので、利用者が URL を打っても一覧に無いものは始められない |
