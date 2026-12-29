---
title: GitLab との連携の設定
description: GitLab のプロジェクトを Koyori のプロジェクトに連携するための、OAuth アプリ、bot、環境変数、Webhook の設定手順
updated: 2026-12-27
sidebar:
  order: 10
---

## 目的

GitLab（gitlab.com または self-hosted）のプロジェクトを Koyori のプロジェクトに連携できるようにします。連携すると、push と MR と Issue が Koyori に取り込まれ、レビュー指摘の要約が MR の note として出ます。未解決の High / Medium の指摘がある間は、MR に bot の名義で変更要求が付きます。

この手順は運用者が最初に 1 回行います。連携そのものは、設定が済んだあとに、プロジェクトの管理者が画面から行います。仕様と判断の理由は、[GitHub App・Forgejo・GitLab の連携](/dev/features/tasks/github-app)と[GitLab 連携の設計](/dev/design/gitlab-integration)に書いてあります。

## 前提

- GitLab が 19.1 以上であること。署名つきの Webhook を使える最も古い版です。Free のプランで動き、Premium の機能には頼りません
- レビューの変更要求を付けるには、GitLab の API が `reviewer_state` を受ける版が要ります。GitLab 19.6 の源には受ける宣言があり、19.1 の源には無いので、19.1 では変更要求が付きません。要約の note は出ます。間の版は確かめていません
- GitLab の証明書が、Koyori の backend を動かす OS の信頼の束で検証できること。自己署名の証明書や社内の CA を使う場合は、その CA を OS の信頼の束に入れます。Koyori には CA を足す設定も、検証を外す設定もありません
- GitLab から Koyori に https で届くこと。Webhook は GitLab から Koyori へ配信されます
- Koyori の backend が、frontend の `/api` を通して公開されていること。標準の構成では、frontend が `/api/*` を backend へ転送します
- 管理者の権限が要る操作があること。instance 全体の OAuth アプリの作成と、private の address への Webhook の許可は、GitLab の管理者が行います。group の service account の作成には、group の Owner の権限が要ります
- Koyori に `OAUTH_ENCRYPTION_KEY` を設定済みであること。32 文字以上です。ログイン用の OAuth を 1 つでも有効にするときに要ります

## 手順

### ログイン用の OAuth アプリを作る

ログイン用の OAuth アプリは、GitLab のアカウントで Koyori にログインするためのものです。ログインを使わず、連携だけを使う場合は、この手順を飛ばせます。連携用のアプリ（[連携用の OAuth アプリを作る](#連携用の-oauth-アプリを作る)）とは別に作ります。

1. GitLab の「設定」→「アプリケーション」で、新しいアプリを作ります。instance 全体で使うなら管理者の画面、group で使うなら group の設定で作ります
2. Redirect URI に、次の値を入れます。gitlab.com は `gitlab`、self-hosted は `gitlab_selfhosted` です
   - gitlab.com: `https://task.example.com/api/v1/auth/oauth/gitlab/callback`
   - self-hosted: `https://task.example.com/api/v1/auth/oauth/gitlab_selfhosted/callback`
3. 「機密」を有効にし、scope は `read_user` だけにします
4. 作ったアプリの Application ID と Secret を、次の変数に入れます

| 変数 | 値の例 | 意味 |
|---|---|---|
| `OAUTH_GITLAB_CLIENT_ID`・`OAUTH_GITLAB_CLIENT_SECRET` | `（Application ID）`・`（Secret）` | gitlab.com 用のアプリ |
| `OAUTH_GITLAB_SELFHOSTED_INSTANCE_URLS` | `https://gitlab.example.com` | ログインを受ける self-hosted の instance。カンマ区切りです。空なら無効です |
| `OAUTH_GITLAB_SELFHOSTED_CLIENT_ID`・`OAUTH_GITLAB_SELFHOSTED_CLIENT_SECRET` | `（Application ID）`・`（Secret）` | 一覧の全ての instance に使うアプリ |

instance ごとにアプリを分けるときは、`OAUTH_GITLAB_SELFHOSTED_INSTANCE_CREDENTIALS` に `{"https://gitlab.example.org":{"client_id":"...","client_secret":"..."}}` の形で渡します。ログイン画面には instance ごとのボタンが出ます。ボタンの名前は、`OAUTH_GITLAB_SELFHOSTED_INSTANCE_NAMES` に `{"https://gitlab.example.com":"社内 GitLab"}` の形で渡します。渡さなければ、URL から `https://` を除いたものが名前になります。ログインの仕様は[OAuth ログイン](/dev/features/auth/oauth)に書いてあります。

### 連携用の OAuth アプリを作る

連携用のアプリは、プロジェクトの一覧を引き、Webhook を登録するときに、連携する人の権限で GitLab を呼ぶためのものです。ログイン用とは別に作ります。

1. ログイン用のアプリと同じ画面で、新しいアプリを作ります
2. Redirect URI に `https://task.example.com/api/v1/gitlab/callback` を入れます。`/api` を含めます
3. 「機密」を有効にし、scope は `api` だけにします
4. 作ったアプリの Application ID と Secret を、`GITLAB_CLIENT_ID` と `GITLAB_CLIENT_SECRET` に入れます

Redirect URI に `/api` が要る理由は、[環境変数と URL の組み立て](#環境変数と-url-の組み立て)で説明します。

### bot を用意する

bot は、連携したプロジェクトの MR や Issue を読み、要約の note を書くための GitLab の利用者です。instance 共通の 1 つの bot が、連携する全てのプロジェクトに入ります。

group の service account を勧めます。project の access token で作られる bot は、その project にしか効かず、他の project には入れられません。複数のプロジェクトを連携する運用には使えません。個人の token も使えますが、持ち主が組織を離れたり、権限を失ったりすると止まります。使うなら、この用途の専用の利用者を作り、その利用者の token にします。

service account を使う手順は次のとおりです。ここでは API で書きます。管理者か group の Owner の token で行います。

1. トップレベルの group に、service account を作ります。`POST /groups/:id/service_accounts` です。作った利用者の `id` を書き留めます
2. 連携したいプロジェクトを含む group か subgroup に、その利用者を member として足します。`POST /groups/:id/members` に `user_id` と `access_level` を渡します。`access_level` は Developer が `30`、Maintainer が `40` です
3. service account に token を作ります。`POST /groups/:id/service_accounts/:user_id/personal_access_tokens` に、`name`、`scopes[]=api`、`expires_at` を渡します

```shell
curl --request POST \
  --header "PRIVATE-TOKEN: <管理者か Owner の token>" \
  --data "name=koyori-bot" \
  --data "scopes[]=api" \
  --data "expires_at=2027-12-01" \
  "https://gitlab.example.com/api/v4/groups/35/service_accounts/71/personal_access_tokens"
```

応答の `token` が bot の token です。この 1 回しか表示されないので、そのまま `GITLAB_BOT_TOKEN` に入れます。token は `glpat-xxxxxxxx` のような値で、ログにもドキュメントにも書き写しません。API の詳しい仕様は[GitLab の service accounts API](https://docs.gitlab.com/api/service_accounts/)を参照してください。

token の scope は `api` だけです。期限は instance の上限の中で決めます。`expires_at` を省くと、GitLab は instance が許す最長の期限を入れます。Koyori は token を自動では更新しません。期限の前に、新しい token を作って環境変数を差し替え、backend を起動し直したうえで、古い token を失効させます。

bot の役は、Developer と Maintainer で、連携を解除したときの Webhook の扱いが変わります。

| bot の役 | 連携の解除での Webhook | 運用 |
|---|---|---|
| Maintainer | bot が GitLab の Webhook を消します | 利用者の手は要りません |
| Developer | bot は消せず、GitLab が `403` を返します | 画面に残った Webhook が出ます。連携を解除した人が GitLab の認可をもう一度通して消すか、GitLab の設定から手で消します |

Webhook を消すには Maintainer 以上の役が要るためです。Developer の bot で運用するなら、連携を解除する人が、そのプロジェクトで Maintainer 以上であることを確かめておきます。

bot の役と GitLab の設定で、レビューの変更要求が付くかも変わります。Koyori は、未解決の High / Medium の指摘がある MR に、bot の名義で変更要求（reviewer の状態の `requested_changes`）を付けます。承認はしません。GitLab は、変更要求を付ける利用者に、その MR を承認する権限を求めます。権限が無いと、GitLab は状態を `reviewed` に落とし、変更要求は付きません。承認の権限は、bot の役と、プロジェクトの承認の設定で決まります。[GitLab 連携の設計](/dev/design/gitlab-integration)の記録では、GitLab 19.6.2 の Free で、Developer の bot で変更要求が付きました。ほかの役や設定では確かめていないので、[確かめ方](#確かめ方)の手順で付くことを見ておきます。

連携を作るとき、Koyori は bot がそのプロジェクトに Developer 以上で入っているかを確かめます。入っていなければ連携を断ります。

### 環境変数と URL の組み立て

Koyori の backend に、次の環境変数を設定します。docker compose の構成では、`.env.prod.example` を写した `.env` に書きます。

| 変数 | 値の例 | 意味 |
|---|---|---|
| `GITLAB_INSTANCE_URLS` | `https://gitlab.example.com` | 連携を許す instance の URL。カンマ区切りで、`https` だけです。gitlab.com も一覧に書きます。空なら GitLab の連携は無効です |
| `GITLAB_CLIENT_ID`・`GITLAB_CLIENT_SECRET` | `（Application ID）`・`（Secret）` | 「連携用の OAuth アプリを作る」のアプリ。一覧の全ての instance に使います |
| `GITLAB_BOT_TOKEN` | `glpat-xxxxxxxx` | 「bot を用意する」の bot の token。一覧の全ての instance に使います |
| `GITLAB_INSTANCE_CREDENTIALS` | `{"https://gitlab.example.org":{"client_id":"...","client_secret":"..."}}` | instance ごとの連携用アプリ（任意）。鍵は一覧と同じ URL で、値は `client_id` と `client_secret` を持つ object です |
| `GITLAB_INSTANCE_BOT_TOKENS` | `{"https://gitlab.example.org":"glpat-xxxxxxxx"}` | instance ごとの bot の token（任意）。鍵は一覧と同じ URL で、値は token の文字列です |
| `GITLAB_TOKEN_ENCRYPTION_KEY` | `（32 文字以上の乱数）` | Webhook の署名の token と選択トークンの暗号鍵。空なら `OAUTH_ENCRYPTION_KEY` を使います |
| `GITLAB_WEBHOOK_BASE_URL` | `https://task.example.com/api/v1/gitlab/webhook` | GitLab が Webhook を配信する宛先の基。空なら `{APP_ORIGIN}/api/v1/gitlab/webhook` です |

Koyori が組み立てる URL は、次のとおりです。`APP_ORIGIN` は frontend の公開 URL、`APP_BASE_URL` は backend の公開 URL です。

| 何の URL か | 組み立て | 例 |
|---|---|---|
| ログイン用アプリの Redirect URI | `{APP_BASE_URL}/v1/auth/oauth/{provider}/callback` | `https://task.example.com/api/v1/auth/oauth/gitlab/callback` |
| 連携用アプリの Redirect URI | `{APP_BASE_URL}/v1/gitlab/callback` | `https://task.example.com/api/v1/gitlab/callback` |
| Webhook の宛先 | `{GITLAB_WEBHOOK_BASE_URL}/{連携の id}` | `https://task.example.com/api/v1/gitlab/webhook/（連携の id）` |

標準の compose は、`APP_BASE_URL` に `${APP_ORIGIN}/api` を渡します。backend は frontend の `/api/*` の転送越しにしか公開されないので、`APP_BASE_URL` は `/api` を含みます。そのため Redirect URI も `{APP_ORIGIN}/api/v1/...` になり、`/api` を落とすと GitLab の認可が戻れません。Webhook の既定の宛先も `{APP_ORIGIN}/api/v1/gitlab/webhook` で、`APP_ORIGIN` には `/api` を含めません。

連携の id は、連携を作るたびに Koyori が決めます。Webhook の宛先は、連携ごとに違います。

### Webhook が届くようにする

GitLab から Koyori へ Webhook が届くことを確かめます。

1. GitLab の前に逆プロキシがあるなら、パスの `%2F` を `/` に直さずに通します。直すと、名前空間つきのプロジェクトを path で引く API とコードの抜粋の取得が `404` になります
2. Koyori が GitLab から見て private の address にあるなら、GitLab で配信を許します。GitLab は既定で、private の address への Webhook を断ります。管理者の画面で、Settings > Network > Outbound requests を開きます。「Allow requests to the local network from webhooks and integrations」を有効にするか、「Local IP addresses and domain names that hooks and integrations can access」に Koyori の address を足します。画面の文言は GitLab の表示言語で変わります
3. `GITLAB_WEBHOOK_BASE_URL` は、GitLab から届く URL を書きます。逆プロキシが `/api` を backend へ流さない構成では、backend に届く URL を明示します
4. Koyori の側の証明書も、GitLab から検証できるものにします。Webhook の配信は `enable_ssl_verification` を有効にして登録されます

登録が断られると、連携は `409 gitlab-webhook-rejected` で失敗します。

### backend を起動し直す

環境変数は backend の起動時に読みます。設定を足した、直した、bot の token を替えたときは、backend を起動し直します。

```shell
docker compose -f docker-compose.prod.yml up -d backend
```

設定に誤りがあると、backend は起動を止めます。誤りの文に資格情報と token は入りません。文の意味は[困ったとき](#困ったとき)に書きます。

## 確かめ方

連携を作り、push と MR と Issue が取り込まれ、要約の note が出ることを確かめます。確かめ用の GitLab のプロジェクトで、bot が入っているものを使います。

1. Koyori で、連携を変えられる利用者としてプロジェクトの設定を開き、「連携」の GitLab のカードで「連携する」を押します。「GitLab のインスタンス」を選びます
2. GitLab の認可の画面が開きます。環境によっては、サインインで reCAPTCHA が出ます。人が画面で操作して通します。承認すると、設定画面に戻ります
3. 「連携する GitLab のプロジェクトを選択」から、自分が Maintainer 以上のプロジェクトを 1 つ選びます。選べるのは bot が入っているプロジェクトです
4. カードに、連携中の GitLab のプロジェクトが出ます。GitLab のプロジェクトの「設定」→「Webhooks」に、Koyori の宛先の Webhook が 1 件増えます
5. GitLab のプロジェクトに、Koyori のタスクの識別子を書いたメッセージの commit を push します。Koyori のタスクに、その commit が結ばれます
6. GitLab で MR を作ります。Koyori に、同じ題の MR が現れます。draft、ready、close、reopen、merge の変化も写ります
7. GitLab で Issue を作ります。Koyori のタスクになります。既にある Issue は、カードの「Issue を取り込む」で取り込みます
8. GitLab の Webhooks の画面で、登録した Webhook の配信の履歴（Recent events）を開きます。push、MR、Issue の配信がすべて `200` であることを確かめます
9. レビュー指摘の要約は、その MR にレビューのラウンドを出すと、MR に Koyori の bot の note として 1 本出ます。ラウンドを重ねると、同じ note が書き換わります
10. 未解決の High / Medium の指摘があるラウンドを出すと、MR の reviewer に bot が加わり、bot の状態が変更要求（Requested changes）になります。指摘を片付けて要約が「マージ可」になると、変更要求は外れ、bot の状態は `reviewed` になるはずです。外す側は源で確かめましたが、実機では確かめていません。bot は reviewer に残ります。承認は付きません。bot が reviewer に居らず、人の reviewer が居る MR には、変更要求を付けません。Free の GitLab では、変更要求は merge を止めず、画面に状態が出るだけです。振る舞いは[レビューの要約コメント](/dev/features/review-findings/github-comment)の GitLab の節に書いてあります

## 困ったとき

### 起動しない

backend が起動を止めたときは、ログの文で原因を見ます。文は英語で、資格情報と token は含みません。

| 文 | 原因 | 対処 |
|---|---|---|
| `GitLab instance URL must use https: …` | `GITLAB_INSTANCE_URLS` かその上書きに、`http` の URL がある | `https` の URL に直します |
| `no OAuth client credentials for GitLab instance …` | 一覧の instance に、連携用アプリの資格情報がない | `GITLAB_CLIENT_ID` と `GITLAB_CLIENT_SECRET`、または `GITLAB_INSTANCE_CREDENTIALS` を設定します |
| `empty OAuth client credentials for GitLab instance …` | 資格情報が空の文字列 | 値を入れます |
| `no bot token for GitLab instance …` | 一覧の instance に bot の token がない | `GITLAB_BOT_TOKEN` か `GITLAB_INSTANCE_BOT_TOKENS` を設定します |
| `GITLAB_INSTANCE_CREDENTIALS must be a JSON object keyed by instance URL`（`GITLAB_INSTANCE_BOT_TOKENS` も同じ文） | 値が JSON として読めない、または形が違う。bot の token の形を `GITLAB_INSTANCE_CREDENTIALS` に写した場合もこうなる | `GITLAB_INSTANCE_CREDENTIALS` は URL ごとに `client_id` と `client_secret` の object、`GITLAB_INSTANCE_BOT_TOKENS` は URL ごとに token の文字列にします |
| `GitLab instance … has credentials but is not in GITLAB_INSTANCE_URLS` | 一覧に無い instance の資格情報か token がある | 一覧に足すか、その上書きを消します |
| `GITLAB_TOKEN_ENCRYPTION_KEY (or OAUTH_ENCRYPTION_KEY) must be at least 32 characters when GitLab is enabled` | 暗号鍵が 32 文字に足りない | 32 文字以上の鍵を設定します |

### 連携の操作で断られる

連携を作る操作が断られたときの応答です。画面にも、同じ内容の案内が出ます。

| 応答 | 原因 | 対処 |
|---|---|---|
| `409 gitlab-bot-access-missing` | bot がそのプロジェクトに入っていない、または役が Developer 未満 | bot を、プロジェクトを含む group かそのプロジェクトに Developer 以上で足します。「bot を用意する」を見ます |
| `403 gitlab-project-maintainer-required` | 連携する人が、そのプロジェクトの Maintainer 以上ではない。または GitLab が Webhook の登録を `403` で断った | Maintainer 以上の人が連携します |
| `409 gitlab-webhook-rejected` | GitLab が Webhook の登録を断った。多くは、Koyori が private の address にあり、GitLab が配信を許していない | 「Webhook が届くようにする」で GitLab の管理者に許可してもらいます。宛先の URL が GitLab から届くものかも確かめます |
| `409 gitlab-signing-token-unsupported` | GitLab が署名の token に対応していない（19.1 より前） | GitLab を 19.1 以上に更新します |
| `409 gitlab-version-unsupported` | GitLab の版が 19.1 より前 | GitLab を 19.1 以上に更新します |
| `400 gitlab-project-path-unsupported` | プロジェクトのパスに名前空間がない | group の下にあるプロジェクトを選びます |
| `409 integration-already-connected` | そのプロジェクトが、GitHub か Forgejo と連携している | 先にその連携を解除します |
| `400 oauth-instance-not-allowed` | 選んだ instance が `GITLAB_INSTANCE_URLS` に無い | 一覧に足して backend を起動し直します |

GitLab の認可の画面が `redirect_uri` を断るときは、連携用アプリの Redirect URI が [URL の組み立て](#環境変数と-url-の組み立て)と一致していません。`/api` が抜けていることが多いです。

### Webhook が届かない

GitLab の Webhooks の画面で、配信の履歴を見ます。配信が失敗していれば、原因はここです。

| 症状 | 原因 | 対処 |
|---|---|---|
| 配信が接続できず失敗する | GitLab が private の address への配信を断っている | 「Webhook が届くようにする」の許可を設定します |
| 名前空間つきのプロジェクトの取り込みや、コードの抜粋だけが `404` になる | 逆プロキシが `%2F` を `/` に直している | `%2F` を直さずに通す設定にします |
| TLS の誤りで失敗する | Koyori の証明書が GitLab から検証できない | 公的な CA の証明書にします。GitLab から Koyori への配信は、検証を有効にして登録されています |
| 配信が `404` になる | 宛先の URL が違う。`/api` が抜けている、逆プロキシが転送していない | `GITLAB_WEBHOOK_BASE_URL` を、GitLab から届く URL に直します |
| 配信が `401` になる | 署名が合わない。連携を解除したあとに残った Webhook | 残った Webhook は GitLab で消します。配信は署名の検めで断られ、何も取り込まれません |

### 変更要求が付かない・外れない

bot の変更要求は、付けても外しても失敗にはならず、backend のログに残るだけです。一時的な失敗（`429` と `5xx`、通信の失敗）は再試行されます。ログの文は英語です。

| ログの文 | 原因 | 対処 |
|---|---|---|
| `a human reviewer is assigned; leaving the review state to them` | MR に人の reviewer が居て、bot が居ない | 人の reviewer に任せる仕様です。変更要求は付けません |
| `gitlab did not change the bot's review state (old version, reviewer slot taken, or no permission to request changes); not trying again for this head` | 撃ったが、GitLab が bot の状態を変えなかった。GitLab の版が古い、reviewer の席が埋まっている、bot にその MR を承認する権限が無い、のどれか | 「前提」の版と、「bot を用意する」の承認の権限を確かめます。同じ MR の同じ head では、7 日の間は撃ち直しません。新しい commit を push して、その head にラウンドを出すと、もう一度だけ試します |
| `another project still has unresolved findings at this head; leaving the bot's change request` | 同じ MR を、Koyori の別のプロジェクトも連携していて、そちらに同じ head の未解決の指摘がある | そちらの指摘が片付くと外れます |
| `too many reviewers to find the bot's review state; leaving it alone` | MR の reviewer が多く、bot の状態を読み切れない | 付けも外しもしません |

変更要求は、最新のラウンドがレビューした commit が MR の今の head と同じときだけ付きます。ラウンドの後に commit を push したときは、新しい head にラウンドを出すまで付きません。

### instance の URL を変えたらログインできない

Koyori は、self-hosted の GitLab でのログインの連携を、instance の URL ごとに覚えています。GitLab を新しい URL へ移し、`OAUTH_GITLAB_SELFHOSTED_INSTANCE_URLS` を新しい URL に直すと、旧い URL で結んだ連携は見つからなくなります。その GitLab でしかログインできない利用者は入れなくなり、同じ email が返る場合は、既にあるアカウントとの衝突として断られます。Koyori は GitLab のリダイレクトを追わないので、旧い URL を一覧に残して新しい URL へ転送させる方法では解けません。

旧い URL と新しい URL が同じ instance だと運用者が確かめたうえで、連携の URL を DB で書き換えます。backend を止めてから行います。Koyori は一覧の URL の host を小文字にし、既定の port（https の `:443`、http の `:80`）と末尾の `/` を除いてから DB に保存します。旧い値は `SELECT DISTINCT instance_url FROM oauth_connections WHERE provider = 'gitlab_selfhosted';` で DB に入っている値を確かめて使い、新しい値は同じ形（例: `https://GitLab.Example.com:443/` なら `https://gitlab.example.com`）にします。

1. 書き換えると重なる連携が無いことを確かめます。次の問い合わせが 0 行なら進めます。行が出たら、`reason` ごとに片付けてから、もう一度問い合わせます
   - `same_gitlab_user`: 同じ GitLab の利用者が、新しい URL でも既に結ばれています。どちらの連携を残すかを利用者（両側の `user_id` が違えば双方）と決め、残さない方を消します
   - `same_koyori_user`: 同じ Koyori の利用者が、旧い URL と新しい URL で別の GitLab のアカウントを結んでいます。1 人が持てる連携は instance ごとに 1 件なので、どちらを残すかを利用者と決め、残さない方を消します
   - `same_login_only`: ログイン名だけが一致しています。改名で名前を引き継いだ別の GitLab の利用者のことがあるので、連携は消さずに、両側の `provider_login` を空にします（`UPDATE oauth_connections SET provider_login = NULL WHERE id IN ('<old_id>', '<new_id>');`。次のログインで入れ直されます）。どちらの名前が今の持ち主のものかは DB からは分からず、片側だけ空にすると、残った古い名前で MR の作者や通知先を別の人に解決することがあるためです

```sql
SELECT old.id AS old_id, new.id AS new_id,
       old.user_id AS old_user_id, new.user_id AS new_user_id,
       old.provider_user_id AS old_provider_user_id, new.provider_user_id AS new_provider_user_id,
       old.provider_login AS old_login, new.provider_login AS new_login,
       CASE
         WHEN new.provider_user_id = old.provider_user_id THEN 'same_gitlab_user'
         WHEN new.user_id = old.user_id THEN 'same_koyori_user'
         ELSE 'same_login_only'
       END AS reason
FROM oauth_connections old
JOIN oauth_connections new
  ON new.provider = old.provider
 AND new.instance_url = 'https://gitlab-new.example.com'
 AND (new.provider_user_id = old.provider_user_id
      OR new.user_id = old.user_id
      OR new.provider_login = old.provider_login)
WHERE old.provider = 'gitlab_selfhosted'
  AND old.instance_url = 'https://gitlab-old.example.com';
```

2. 連携の URL を書き換えます

```sql
UPDATE oauth_connections
SET instance_url = 'https://gitlab-new.example.com'
WHERE provider = 'gitlab_selfhosted'
  AND instance_url = 'https://gitlab-old.example.com';
```

3. `OAUTH_GITLAB_SELFHOSTED_INSTANCE_URLS` を新しい URL に直し、instance ごとの設定（`OAUTH_GITLAB_SELFHOSTED_INSTANCE_CREDENTIALS`・`OAUTH_GITLAB_SELFHOSTED_INSTANCE_NAMES`）があれば、その鍵も新しい URL に直してから、backend を起動します

### 解除したのに Webhook が残る

連携を解除すると、Koyori は bot で Webhook を消そうとします。bot が Developer だと、GitLab が `403` を返して消せません。解除は成功し、連携の状態に残った Webhook の場所が出ます。

- 解除した人が Maintainer 以上なら、画面の「GitLab で確かめて Webhook を消す」から、GitLab の認可をもう一度通して消せます。覚えているのは 7 日間です
- 7 日を過ぎたとき、またはプロジェクトを消して残ったときは、GitLab のプロジェクトの「設定」→「Webhooks」で、URL が `{GITLAB_WEBHOOK_BASE_URL}/` で始まる Webhook を手で消します

bot を Maintainer にしておけば、この手間は起きません。
