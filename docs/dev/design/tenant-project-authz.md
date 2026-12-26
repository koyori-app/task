---
title: テナントとプロジェクトの認可
description: 誰がどのテナント・プロジェクトに入れるかの判定と、継承・明示 ACE・招待の規則
updated: 2026-12-23
sidebar:
  order: 1
---

## 概要

「誰がどのテナント・プロジェクトに入れるか」の判定を記述する（#568 / #572）。

権限の形は NTFS や NFSv4 の ACL に倣う。プロジェクトは既定でテナントの所属を受け継ぎ、これを継承と呼ぶ。その上に、プロジェクト単位の明示 ACE（`project_members` の行）が重なる。明示は継承より強く、テナントに行が無い利用者でも明示 ACE があるプロジェクトには入れる。この利用者を project-only のゲストと呼ぶ。継承元を外しても（テナント除名）、明示 ACE は独立して残る。

判定は「テナントに入れるか（継承）」、「プロジェクトに入れるか」の順に進む。明示 ACE を見るのは、継承で入れない場合に限る。

PAT に結び付けたテナント（複数あり得る）は「どのテナントを触れるか」の制限であって所属の証明ではない。セッションと PAT はどちらも同じ所属判定を通る。

関連するコードは `crates/service/src/access.rs`、`crates/service/src/project_members.rs`、`crates/service/src/tenant_members.rs`、`crates/handler/src/extractors.rs`、`crates/handler/src/auth_helpers.rs`、`crates/handler/src/handlers/tenant_members.rs`、`crates/handler/src/handlers/projects.rs`、`crates/handler/src/handlers/project_members.rs`、`crates/entity/src/tenant_members.rs` である。

## 継承と明示

ACL の概念と、この実装での表現の対応は次のとおりである。

| ACL の概念 | ここでの表現 | 意味 |
|---|---|---|
| 所有者 | `tenant_members` の `Owner` の行（1 テナントに 1 行） | そのテナントの全プロジェクトに無条件で入れる。設定の変更（テナント `Admin` もできる）と削除もできる |
| 継承（inherited） | `tenant_members` の行 | テナントに入れ、配下のプロジェクトに既定で入れる。ロールが `Admin` の人は、継承の停止に関わらず共有プロジェクトの全部に入れる |
| 明示（explicit ACE） | `project_members` の行（`ProjectRole` 付き） | そのプロジェクトに、載った役で入れる。継承で入る人の役（メンバー）を上書きする。継承元と独立に残る |
| 継承の停止 | `projects.inherit_tenant_members` が偽（明示の操作） | 明示 ACE を持つ人だけに絞る。継承だけの `Member` と `Viewer` は入れない。オーナーとテナント `Admin` は外れない |

明示 ACE の持ち主がテナントに居ない状態が、project-only のゲスト（guest）である。ゲストは明示 ACE のあるプロジェクトの中だけ入れ、テナント全体のエンドポイントは開かない。

以前「所属の 3 層」と呼んでいた区分（オーナー、テナントメンバー、ゲスト）は、この表の所有者、継承のみ、明示のみに対応する。

### 除名が消すもの

テナント除名（`DELETE /v1/tenants/{id}/members/{user_id}`）が消すのは、継承（`tenant_members` の行）だけである。明示 ACE（`project_members` の行）は残る。明示 ACE は管理者が手で置いたものであり、継承元の変化を理由に黙って消すわけにはいかない。NTFS でグループから外してもファイルの explicit ACE が残るのと同じ理屈である。したがって、除名された人は残った明示 ACE のプロジェクトにゲストとして入り続ける。

例外は個人プロジェクト（Inbox）の本人の行である。この行は Inbox を初めて開いたときに `my_tasks::seed_personal_project_defaults` が自動で作るもので、管理者が置いた ACE ではない。在籍中の入口は個人プロジェクトの分岐（本人なら通す）が担うので、この行は継承が前提の付随物にすぎない。ゲストの判定（`access::is_shared_project_explicit_member`、`guest_tenant_ids`、`explicit_member_project_ids`、`list_explicit_projects`）はすべて個人プロジェクトを外す。除名された人は自分だった Inbox にも入れず、その行だけではテナント一覧にも出ず、2FA 強制の対象にもならない。

管理者が「除名したのにまだ入れる」と驚かないよう、`GET /v1/tenants/{id}/members/{user_id}/explicit-projects` でその人の明示 ACE（project_id、key、name、role）を確かめられる。除名の前に確かめるエンドポイントだが、対象がテナントに居るかは問わないので、除名の後に「まだ何が残っているか」を見るのにも使える。呼び出せるのはオーナーとテナント `Admin` だけで、どちらも共有プロジェクトの全部に入れるので、全件が名前と key 付きで見える。呼び出し側が入れないプロジェクトの件数を載せる `hidden_count` は 0 になる。閉め出したい場合は、そこに挙がったプロジェクトのメンバーからも外す。除名（`DELETE`）自体の応答は 204 で、body は持たない。

この定めは旧版（#688 以前）のデータにも遡って効く。旧版で除名された人の残存行も明示 ACE であり、デプロイ後はそのプロジェクトにゲストとして入れる。migration では消さない。理由は[決定の記録](#決定の記録)に書く。

### 継承の停止

NTFS と同じく、継承を止めるのは明示の操作である。プロジェクト設定のメンバーの画面で「テナントのメンバーを継承する」を切ると、`projects.inherit_tenant_members` が偽になる（[プロジェクトの公開規則](#プロジェクトの公開規則)）。明示 ACE を置いても継承は止まらない。明示 ACE は継承に足す用途（役を変える）だけに使う。

以前は、明示 ACE を 1 件置いた時点で暗黙に継承が止まっていた。役を付けるためにメンバーを載せただけで、他のテナントのメンバーと BOT が外れていたので、TASK-501 で改めた。

### ゲスト（project-only guest）の定め

- ゲストが入れるのは `project_members` に明示指定されたプロジェクトだけである。「テナントのメンバーを継承する」規則はテナントメンバー限りで、ゲストには開かない
- テナント全体のエンドポイントのうち次のものは、ゲストには自分が明示 member の project の分に絞って返す。公開 project は含めない。判定は `AuthUser::ensure_tenant_access_or_guest_scope` と `access::explicit_member_project_ids` に集約し、ハンドラーには散らさない
  - プロジェクト一覧（`GET /v1/tenants/{id}/projects`）
  - My Tasks（`GET /v1/tenants/{id}/users/me/tasks`）とホーム（`GET /v1/tenants/{id}/users/me/dashboard`）
  - 予定（`GET /v1/tenants/{id}/schedule`）と、その関係（`GET .../schedule/relations`）
  - 期間なしのタスクの一覧と件数（`GET .../schedule/unscheduled` と `GET .../schedule/unscheduled/count`）
- その他のテナント全体のエンドポイント（テナント取得・メンバー一覧・Drive・テナント設定など）は 403 である。frontend は 403 を空表示・案内文で穏当に受ける（下の表）
- テナント一覧（`GET /v1/tenants`）にはゲストとして関わるテナントが `membership: "Guest"` を付けて出る（[テナント一覧の membership](#テナント一覧の-membership)）
- ゲストは 2 つの経路で生まれる。1 つはテナントに居ない利用者をプロジェクトへ直接招く経路（`project_members::add_member`。GitHub の outside collaborator に相当）である。もう 1 つはテナントメンバーへ明示 ACE を置いた後にテナントから外す経路で、残った `project_members` の行がゲストの指定になる。`list_explicit_projects` がその行を挙げる
- 招けるのはプロジェクト Admin・オーナー・テナント `Admin` だけである
- 通知・メンションの宛先には入らない（`project_accessible_user_ids` はテナント在籍者に絞る）
- Drive のファイル配信（`access::can_access_project`）はゲストを通さない
- ゲストもテナントの `require_2fa`（2FA 強制）の対象である。`login_session::user_in_require_2fa_tenant` が `access::guest_tenant_ids` でゲストのテナントも見る
- 個人プロジェクト（Inbox）にはゲストとして入れない。本人の自動生成行は継承が前提で、除名の後は効かない（[除名が消すもの](#除名が消すもの)）

### frontend がテナント全体に対して呼ぶエンドポイントとゲストへの扱い

対応は次のとおりである。

| エンドポイント | frontend の呼び元 | ゲストへの扱い |
|---|---|---|
| `GET /v1/tenants` | stores/tenant.ts（TenantRail の一覧）・useResolvedTenantId（URL の display_id から UUID を解決） | `membership` を Guest にして返す。テナント設定の欄は null |
| `GET /v1/tenants/{id}/projects` | api-vue-query の useProjectsQuery（AppSidebar の NavProjects・useResolvedProjectId の projectKey から UUID を解決）、ProjectCreateForm / DeleteProjectDialog / ProjectSettingsView（cache 更新） | **自分の明示 member の project に絞って 200** |
| `GET /v1/tenants/{id}/users/me/tasks` | pages/@tenant/my-tasks（テナント選択直後の着地） | **自分の project の分に絞って 200** |
| `GET /v1/tenants/{id}/members` | ProjectSettingsView の MembersSection | 403 のまま。MembersSection は 403 を「権限なし」表示で受け、画面は壊れない |
| `GET /v1/tenants/{id}/users/{user_id}` | pages/@tenant/users/@userId（タスクの担当者・コメント投稿者・メンバー一覧の名前から開く） | 403 のまま。画面は「閲覧できません」と出す |
| `GET /v1/tenants/{id}` | 呼び元なし（一覧で足りる） | 403 のまま |
| `GET /v1/tenants/{id}/users/me/personal-project` | 呼び元なし | 403 のまま |
| Drive 系（`/v1/tenants/{id}/drive...`） | テナント全体に対しては呼ばない | 403 のまま |

## テナントのアイコン画像

テナントのオーナーと `Admin` は、セッション認証で `POST /v1/tenants/{id}/icon` を呼び出せる。テナントが 2FA を必須にしている場合は、既存の設定変更と同じ条件を満たす必要がある。multipart の `file` に PNG または JPEG を指定する。形式は先頭バイトで判定し、画像は 2 MiB、リクエスト全体は 2 MiB + 64 KiB を上限とする。

アップロードすると絵文字が解除され、`icon_url` に配信 URL が入る。`GET /v1/tenant-icons/{key}` は認証なしで呼び出せる。画像を外すには既存の PUT で `icon_url` に空文字列を指定する。画像の無いテナントの `icon_url` は `null` である。

テナントはアップロードした画像のキーを `icon_storage_key` に保持する。画像の差し替え・解除・テナント削除が確定した後、そのキーに対応する旧画像を削除する。外部 URL を指定した場合はキーを保持しない。キーがあるとき `icon_url` はそのキーの配信 URL であり、DB の CHECK（`tenants_icon_storage_key_url_check`）が縛る。プロジェクトも同じく `projects_icon_storage_key_url_check` が縛る。旧 URL がブラウザーなどにキャッシュされていれば、有効期限までは表示されることがある。

## プロジェクトのアイコン画像

`POST /v1/tenants/{id}/projects/{project_id}/icon` は、名前・説明・アイコンの更新と同じ人が呼び出せる。共有プロジェクトはテナントのオーナーとテナント `Admin`、個人プロジェクトはテナントのオーナーである。`write:project` が要り、更新の PUT と同じく PAT でも呼び出せる。形式と上限はテナントのアイコン画像と同じである。

アップロードすると絵文字が解除され、`icon_url` に配信 URL が入る。`GET /v1/project-icons/{key}` は認証なしで呼び出せる。画像を外すには既存の PUT で `clear_icon_url` を指定する。

プロジェクトはアップロードした画像のキーを `icon_storage_key` に保持する。画像の差し替え・解除・プロジェクトの削除・テナントの削除が確定した後、そのキーに対応する旧画像を削除する。テナントの削除では、テナントの行の後に配下のプロジェクトの行をロックしてキーを読む。

## `tenant_members`

列は次のとおりである。

| カラム | 型 | 説明 |
|---|---|---|
| `id` | `UUID` PK | |
| `tenant_id` | `UUID` NOT NULL | `tenants(id)` ON DELETE CASCADE |
| `user_id` | `UUID` NOT NULL | `users(id)` ON DELETE CASCADE |
| `role` | `VARCHAR` NOT NULL | `TenantRole`（`Owner` / `Admin` / `Member` / `Viewer`） |
| `department` | `TEXT` NULL | このテナント（会社）での部署。自由記述、100 文字以内 |
| `position` | `TEXT` NULL | このテナントでの役職。自由記述、100 文字以内 |
| `team` | `TEXT` NULL | このテナントでのチーム。自由記述、100 文字以内 |

`UNIQUE (tenant_id, user_id)` と `user_id` 単独の索引を張る。前者の索引は先頭列が `tenant_id` なので、`user_id` だけで引く経路（ログインごとに通る 2FA 強制の判定、テナント一覧）には効かない。`Owner` の行は部分 UNIQUE `idx_tenant_members_owner`（`tenant_id`、`role = 'Owner'` の行だけ）で 1 テナントに 1 行に保つ。

オーナーも `Owner` の行を持ち、所属はその行の 3 列に持つ。列の定義は [m20261210120000_initial_schema.sql](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261210120000_initial_schema.sql) と、オーナーを行へ移した [m20261210160000_tenant_owner_member.rs](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261210160000_tenant_owner_member.rs) にある。


### オーナーの行

オーナーは `tenant_members` の `Owner` の行で表す。以前は `tenants.owner_id` と `tenants` の所属 3 列に持ち、所属行は持たなかった。オーナーを 2 か所で読み分ける判定とメンバー一覧の合成をやめるために、行へ移した（TASK-702）。

`Owner` の行を作るのはテナントの作成（テナントの INSERT と同じトランザクション）だけである。メンバーの追加・更新・削除と招待は `Owner` の行を作らず、消さず、ロールを変えない。`role` に `Owner` を指定した追加・招待と、`Owner` を出入りさせる更新は 400（`owner-role-not-assignable`）、オーナーの行の削除は 403 になる。利用者を管理者が削除しても、その人の `Owner` の行は残す。オーナーが誰かは `service::access` の `tenant_role` / `tenant_owner_id` で読み、「オーナーなら無条件」の短絡は所属行があっても公開規則より先に見る。

オーナーの付け替えのエンドポイントは無い。`users` の行を DB から直に消すと、`tenant_members_user_id_fkey` の CASCADE で `Owner` の行も消え、オーナーの居ないテナントができる。アプリは `users` を物理削除しない（墓標として残す）ので、DB では防いでいない。

### ロール

各ロールの意味は次のとおりである。

| ロール | 現在の意味 |
|---|---|
| `Owner` | テナントの作成者。全プロジェクトに無条件で入れ、テナントの削除と `Admin` にできる操作のすべてができる。削除には再認証が要る。割り当ても変更もできない |
| `Admin` | `Member` と `Viewer` の追加・ロール変更・削除と招待。他の `Admin` のロール変更・除名と、人を `Admin` にすることはできない。自分の降格と離脱はできる。テナントの設定（名前・説明・アイコン・Drive 容量）の変更（TASK-731）。共有プロジェクトの全部に、継承と明示 ACE に関わらず入れる（TASK-733）。共有プロジェクトの作成・更新・削除・プロジェクトメンバー管理・Webhook 管理・GitHub 連携の管理（オーナーと同等。TASK-372、TASK-595）。入れるプロジェクトの中での、他人の成果物の整理（TASK-732）。2FA 強制の切り替えと PAT の一括失効（再認証が要る。TASK-735）。オーナーの行は変えられない |
| `Member` | テナントに入れる |
| `Viewer` | テナントに入れる（`Member` と同じ） |

プロジェクトとテナントの削除は、使用中の行を待ち続けない（TASK-784）。削除はプロジェクト行（テナントの削除ではテナント行も）を専有したまま、配下のタスク・コメント・スプリントなどの行を `CASCADE` で取る。ほかの保存はそれらの行を先に持ってから、外部キーの検査でプロジェクト行を待つので、どちらかが待てばデッドロックになる。そこで削除は、ロックの待ちに 200 ミリ秒の上限（`lock_timeout`）を付けて試し、上限を越えるかデッドロックになったら全部巻き戻して 100 ミリ秒空け、やり直す（`service::projects::delete_yielding`）。上限つきは 5 回までで、最後の 1 回は上限を付けずに待つ。監査ログ・PAT の束縛の解除も同じトランザクションなので、やり直しても二重にならない。画像の削除と Webhook の片付けは確定の後に 1 回だけ行う。削除が先に確定したときは、重なった保存は外部キーの違反で失敗する。

ロールを見るのは、上の管理系のエンドポイント（`require_tenant_admin` / `require_project_admin`）、他人の成果物の整理（`is_tenant_admin`）、「プロジェクトに入れるか」の判定（`tenant_member_can_enter`）である。判定のたびに DB から読むので、降格と除名は次の要求から効く。テナント `Admin` は、閉じた共有プロジェクトにも ACE 無しで入れて管理できる。他人の個人プロジェクト（Inbox）にはロールでは入れず、明示 ACE で入れていても管理できるのは本人とオーナーだけである。PAT の発行はロールを見ず、テナントに所属していれば許す（[個人アクセストークンの認可](/dev/design/personal-access-tokens-authz)）。

## 招待（`tenant_invitations`）

テナントに人を入れる経路は 2 つある。登録済みの利用者を UUID で足すメンバー追加 API と、メールアドレス宛ての招待である。招待はまだアカウントの無い人も呼べる。列は次のとおりである。

| カラム | 型 | 説明 |
|---|---|---|
| `id` | `UUID` PK | |
| `tenant_id` | `UUID` NOT NULL | `tenants(id)` ON DELETE CASCADE |
| `email` | `VARCHAR` NOT NULL | 宛先（`normalize_email` 済み） |
| `role` | `VARCHAR` NOT NULL | 承諾したときに付く `TenantRole` |
| `generation` | `INTEGER` NOT NULL | 世代。再送・再招待で 1 つ上げ、前のリンクを通らなくする |
| `invited_by` | `UUID` NOT NULL | `users(id)` ON DELETE CASCADE |
| `expires_at` | `TIMESTAMPTZ` NOT NULL | 発行・再送から 7 日 |
| `created_at` | `TIMESTAMPTZ` NOT NULL | |

`UNIQUE (tenant_id, email)`。承諾・辞退・取り消しで行を消すので、行があること = 保留中である。宛先で絞り込んで作成日時と ID の降順で検索するため、`(email, created_at DESC, id DESC)` の索引 `idx_tenant_invitations_email` を置く。列の定義は [m20261210120000_initial_schema.sql](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261210120000_initial_schema.sql) にある。

規則は次のとおりである。

| 項目 | 規則 |
|---|---|
| トークン | 保存しない。招待 id と世代からサーバーの鍵で導く（`{招待 id}.{HMAC}`。`service::tenant_invitations::invitation_token`）。平文は DB にも apalis.jobs にも残らない |
| 送信ジョブ（`job::tenant_invitation_email`） | ペイロードは招待の id と世代だけである。同じ世代なら何度作っても同じリンクになるので、SMTP の応答だけが失敗して再試行されても、先に届いたメールのリンクは使える。処理時に招待の世代と違えば（後から再送・再招待された）送らないので、古いメールが新しいリンクを追い越さない |
| 発行・再送とジョブの投入 | 1 トランザクションで行う（`issue_and_enqueue` / `resend_and_enqueue`）。投入に失敗したら世代も戻り、前のリンクは生きたまま残る。取った送信の枠も返す |
| 二重招待 | 同じアドレスへの招待は同じ行を作り直す。ロール・期限・招待者を更新し、前のリンクを無効にする |
| 既にメンバー | オーナーを含め、そのアドレスの利用者がテナントに居れば 409（`already-member`）。発行・再送・承諾で確かめる。招待の後にメンバー追加 API で入った人の招待は残るので、再送でも見る。送信ジョブも送る前に確かめ、既にメンバーならメールを送らない（承諾が 409 になるリンクを外へ出さない） |
| 送信の間隔 | 同じテナント・同じアドレスへは 60 秒に 1 通（発行と再送で共通。超えると 429）。書き込みに失敗して枠を返すときは、取ったときの値と一致する場合だけ消す。期限切れの後に別のリクエストが取り直した枠を消さないためである |
| 送信の上限 | テナントごと・招待者ごとに 1 時間 50 通・1 日 200 通（固定窓。発行と再送で共通。超えると 429）。テナントは誰でも作れるので、宛先を変えながら送り続けてサービスの送信ドメインの評判を落とせないようにする。件名は固定（「テナントへの招待が届きました」）で、誰でも付けられるテナント名は本文にだけエスケープして出す |
| 期限切れ | 管理者の一覧には残す。画面で「期限切れ」と見せ、再送で延ばせる。承諾は 410 |
| 招待できるロール | オーナーは `Admin`・`Member`・`Viewer`、テナント `Admin` は `Member` と `Viewer`。メンバー追加 API と同じである。`Admin` の招待の発行と再送は、オーナーでなければ 403 で、セッションと直近の本人確認（再認証）も要る。断った要求は送信の枠を使わない。取り消しと、同じアドレスへの招待し直しによる上書きは、テナント `Admin` にも許す |
| 招待者が外されたら無効 | 承諾とその前のプレビューでは、招待者が今もその招待のロールを付けられるかを確かめ、違えば 404。`Member` と `Viewer` の招待はオーナーかテナント `Admin`、`Admin` の招待はオーナーであることを求める。降格・除名は保留中の招待に手を付けないので、外される前に出しておいた招待で戻れないようにする。承諾では書き込みと同じトランザクションで、テナント行と招待者のメンバー行を `FOR SHARE` で押さえてから見直す。確かめた直後の降格・除名・オーナーの付け替えは承諾の確定まで待たされる。送信ジョブも同じく確かめ、外された招待者の招待にはメールを送らない。再送では招待者を再送した人に替えるので、残った Admin が再送すれば使える招待に戻る。`Admin` の招待はオーナーが再送すれば使える |
| 承諾できる人 | 招待先のアドレスでログインしている本人だけ（セッション必須、メール確認済み）。リンクの転送だけで別人が入らないようにするためである。違えば 403（`invitation-email-mismatch`）。未登録の受け手は、そのアドレスで登録・メール確認・ログインを済ませてから同じリンクを開く |
| 自分宛ての招待 | メール確認済みの利用者には、宛先が一致し、有効期限内で、招待者が現在もそのロールを付けられる招待（`Admin` の招待はオーナー、ほかはオーナーかテナント `Admin`）を本文上部に表示する。既に所属するテナントの招待は除く。`GET /v1/invitations` は作成日時と ID の降順で `invitations` を既定 20 件、最大 100 件返し、対象の総数を `total` に入れる。続きがあれば `next_cursor` を返し、`cursor` に渡すと次のページを取得できる。バナーには最初の 1 件を表示し、展開すると高さを制限した一覧で他の招待を閲覧できる。「もっと見る」で先の招待を保留したまま続きを取得できる。受け手向けの一覧はトークン、世代、画像 URL を含まず、画面では絵文字か頭文字を表示する |
| 画面での承諾・辞退 | メールアドレスを正規化して照合する。他人宛ての招待 ID は 404。承諾はメールリンクと同じトランザクションで処理する。辞退は招待の行を消し、古いメールリンクも無効にする。招待者は通常の送信制限に従って同じアドレスを再招待できる |

## プロジェクトの公開規則

入れる人は次のとおりである。

| プロジェクトの状態 | 入れる人 |
|---|---|
| 継承する（`inherit_tenant_members` が真。既定） | そのテナントに入れる人全員（ゲストは含まない）。`project_members` に載っている人は、載った役で入る。その人がテナントに居なければゲストとして入る |
| 継承しない（`inherit_tenant_members` が偽） | 明示 ACE を持つ人だけ（＋テナントオーナーとテナント `Admin`）。その人がテナントに居なければゲストとして入る |
| 個人プロジェクト（`personal_owner_id` のあるプロジェクト） | `personal_owner_id` の本人と、明示的に指定された人だけ（＋テナントオーナー）。継承の列は使わない |

既定で継承するのは、「参加したのにどのプロジェクトも見えない」状態と、役を付けるためにメンバーを載せただけで他の人が外れる状態を作らないためである。

個人プロジェクト（Inbox）は継承の対象外である。作成時は本人が `project_members` に入るが、その行は利用者の削除などで消えうる。行の有無にも継承の列にも頼らず、持ち主（`personal_owner_id`）の有無で明示的に閉じる。

この決まりは `service::access::tenant_member_can_enter` の一つに寄せている。オーナーとテナント `Admin` の扱いも、そのプロジェクトが属するテナントでのロールを渡してこの関数の中で決める。入る検め（`can_access_project`）、一覧（`visible_project_ids`）、担当者の候補（`assignable_user_ids`）と担当者の検め（`require_project_access`）、通知とメンションの宛先（`project_accessible_user_ids`）は、すべてこの関数を呼ぶ。通知一覧（`owned_or_member_visible_projects`）だけは同じ決まりを SQL に書いているので、決まりを変えるときは両方を直す。

テナントオーナーは他人の個人プロジェクトにも入れ（[継承と明示](#継承と明示)の表のとおり、オーナーは全プロジェクトに無条件で入れる）、その通知の宛先にも入る。テナント `Admin` には他人の個人プロジェクトを開かない。プロジェクト一覧と予定には、誰に対しても個人プロジェクトを出さない。

## 判定の実装

### 入口は 1 つ

ハンドラーは `AuthUser::ensure_tenant_access` を呼ぶか、後述の extractor の `ProjectAccess` で受ける。前者はセッション・PAT の双方を `has_tenant_access`（`extractors.rs`）に合流させる。例外は上の「ゲスト（project-only guest）の定め」に挙げたテナント全体のエンドポイント（プロジェクト一覧・My Tasks・ホーム・予定と関係・期間なしの一覧と件数）で、こちらは `ensure_tenant_access_or_guest_scope` を呼ぶ。通常判定に加えてゲストを通し、絞り込み用の project id 集合を返す。呼び方は次のとおりである。

```rust
auth.require_scope(Scope::ReadTask)?;
auth.ensure_tenant_access(&state, tenant_id, Some(project_id)).await?;
```

`has_tenant_access` の順序は次のとおりである。

1. テナントを取得する（無ければ 404）
2. `tenant_members` に行が無ければ、プロジェクトの指定があり `project_members` に明示指定がある場合（project-only のゲスト）に限りテナント配下確認の上で通す。それ以外は 403。存在探りを許さないため、明示指定の確認を実在確認より先に行う
3. プロジェクト指定があれば、そのプロジェクトがテナント配下かを確認する（違えば 404）
4. プロジェクトの公開規則で、ロールを渡して判定する。オーナーとテナント `Admin` もここで決まる

この順序と 2FA の判定の本体は `service::access::authorize_tenant` の 1 箇所にある。`has_tenant_access` と `ensure_tenant_access` はこれを呼び、通ったときに Sentry へテナントを載せる。PAT の束縛（`ensure_token_binding`）は認証情報を持つ handler が、この判定より前に見る。

プロジェクト配下のエンドポイントは、`ensure_tenant_access` を手で呼ぶ形から、extractor の `ProjectAccess`（`extractors.rs`）で受ける形へ移している途中である。移し終えたのはラベル・マイルストーン・カスタムフィールド・タスク種別で、残りは従来の呼び方のままである。`ProjectAccess` は認証、パスの `tenant_id` と `project_id` の解釈、PAT の束縛、`authorize_tenant` の順に通し、通ったときだけ検査済みの値（`service::access::ProjectAccess`）を返す。この値はほかの方法では作れない。

```rust
pub async fn list_labels(
    State(state): State<AppState>,
    access: ProjectAccess,
) -> Result<Json<Vec<LabelResponse>>, AppError> {
    access.auth.require_scope(Scope::ReadTask)?;
    let project_id = access.project_id();
```

`ProjectAccess` を取るエンドポイントでは、認可が本文の解釈と scope の検査より先になる。入れない人が壊れた本文を送ると、400 ではなく認可の 403 や 404 が返る。scope の足りない PAT でも、先に返るのは認可の応答である。入れる人への応答は変わらない。値が証明するのはリクエストの頭の時点の所属であり、ロックの中で見直す必要のある処理（`require_project_admin` など）は従来どおり自分で見直す。

ID の取り違えを防ぐため、`ProjectAccess` は `Uuid` ではなく `common::ids` の `TenantId` と `ProjectId` を返す。entity の列は `Uuid` のままなので、`Set(project_id.into())` のように境界で変換する。

同じ判定を呼び出し側で重ねない。`require_project_access`（`auth_helpers.rs`）は `ensure_tenant_access` の部分集合なので、リクエスト元自身の認可に使うと同じクエリを二重に流すだけになる。担当者の追加など、自分以外を検証するときにだけ使う。

### `service::access` の主な関数

認可（handler）と通知の宛先抽出（service）が同じ規則を見る必要があるため、実装をここに集約している。

| 関数 | 用途 |
|---|---|
| `tenant_member_can_enter` | プロジェクトの公開規則そのもの。下の関数はすべてこれを呼ぶ |
| `authorize_tenant` | 所属と 2FA の判定の本体。`ensure_tenant_access`・`has_tenant_access`・`ProjectAccess` の extractor はすべてこれを通る。PAT の束縛は見ない |
| `ProjectAccess::authorize` | `authorize_tenant` をプロジェクトの指定つきで通し、検査済みの値を作る。値を作れるのはこれだけである。PAT の束縛は呼び出し側が先に確認する |
| `tenant_role` | その人の所属行のロール。オーナーの判定（`Owner`）と管理者の判定（`can_administer`）はこれを通す |
| `tenant_owner_id` / `tenant_owner_ids` | テナントのオーナー（`Owner` の行の利用者）。応答の `owner_id` もここから求める |
| `is_tenant_member` | テナントに行があるか（オーナーも `Owner` の行を持つので含む） |
| `is_project_member` | `project_members` に明示指定があるか（公開規則は見ない）。ゲストの判定にも使う |
| `can_access_project` / `role_can_access_project` | 1 プロジェクトに入れるか。前者はテナントでのロールも引く。後者は読み込み済みのロールを受け取る。テナントに無いプロジェクトは偽になる |
| `visible_project_ids` / `visible_among_projects` | 一覧系。候補をまとめて解決する（件数分のクエリを避ける）。後者は読み込み済みのプロジェクトを受け取る |
| `guest_tenant_ids` | ゲストとして関わるテナントの id 集合。テナント一覧の `membership` に使う |
| `explicit_member_project_ids` | テナント配下で明示指定されている project の id 集合。ゲストの一覧の絞り込みに使う |
| `project_accessible_user_ids` | 通知・メンションの宛先。テナントに残っている人だけに絞る |

### Drive は単純な置き換えをしない

Drive にはファイル ID だけで引ける経路がある（`GET /v1/drive/files/{id}/content`）。プロジェクト所属だけを見るとテナント境界を越えられるため、`can_access_project` はファイル自身の `tenant_id` に対してテナント所属を先に確認してからプロジェクト判定に進む。この経路はゲストを通さない。ゲストの層はタスク系 API のプロジェクトを指定する経路だけに効く。

## API と権限

テナント系エンドポイント（テナント一覧・取得・更新・削除、メンバー管理、招待の管理、ドライブ容量の設定）は、PAT に読みなら `read:tenant`、変更なら `write:tenant` を要求する。`api` / `read_api` の包含は[個人アクセストークンの認可](/dev/design/personal-access-tokens-authz)の含意の規則に書く。project 層のスコープ（`read:project` や `write:task` など）ではこれらのエンドポイントは開かない。

| 操作 | 許可 |
|---|---|
| テナント一覧（`GET /v1/tenants`） | 所属しているテナント＋ゲストとして関わるテナントを `membership` を付けて返す。PAT は、バインド先のテナントのうち同じ判定を通るものだけを返す |
| テナントの取得（`GET /v1/tenants/{id}`） | テナントに入れる人全員（ゲストは含まない） |
| プロジェクト一覧（`GET /v1/tenants/{id}/projects`） | オーナーとテナント `Admin` は共有プロジェクトの全件。ほかのメンバーは公開規則どおり。ゲストは明示 member の分だけ |
| My Tasks（`GET /v1/tenants/{id}/users/me/tasks`） | 担当しているタスクのうち、今入れるプロジェクト（自分の Inbox を含む）の分を返す。ゲストには明示 member の project の分だけを返す |
| テナントの更新（名前・説明・アイコン）と Drive 容量の変更 | オーナー + テナント `Admin`。名前・説明・アイコンはセッション専用。Drive 容量は `write:tenant` の PAT でもできる |
| テナントの削除 | オーナーのみ。セッション専用で、[再認証](/dev/features/auth/passkeys#再認証)が要る |
| 2FA 強制の切り替え（`POST /v1/tenants/{id}/require-2fa`）・PAT の一括失効（`DELETE /v1/personal_tokens/revoke-all`） | オーナー + テナント `Admin`。セッション専用で、[再認証](/dev/features/auth/passkeys#再認証)が要る。強制下では、オーナーも 2FA を満たさなければ 403（`2fa-setup-required`） |
| 監査ログの閲覧（`GET /v1/tenants/{id}/audit-logs`） | オーナー + テナント `Admin`。セッション専用 |
| メンバー一覧の閲覧 | テナントに入れる人全員（ゲストは含まない） |
| 利用者のプロフィール（`GET /v1/tenants/{id}/users/{user_id}`） | テナントに入れる人全員（ゲストは含まない）。対象はそのテナントのオーナー・メンバー・ゲストのいずれかで、それ以外は 404。返すのは id / username / account_kind / bio / avatar_url と、このテナントでの department / position / team（未設定・ゲストでは null）、このテナントとの関わり方の `membership`（`Owner` / `Member` / `Guest`）だけ。閲覧者はテナントに入れる人に限られるので、`membership` で誰がゲストかを見られるのはテナントのオーナー・メンバーだけである。PAT は `read:tenant` |
| メンバーの追加・ロールと所属（部署・役職・チーム）の変更・削除 | オーナー + テナント `Admin`（`Admin` の付け外しは次の行） |
| `Admin` の付け外し（追加・昇格・降格・除名、`Admin` の招待の発行と再送） | オーナーのみ（ほかの人は 403）。本人の降格と離脱は除く。`Admin` を付ける側（追加・昇格・招待の発行と再送）はセッション専用で、[再認証](/dev/features/auth/passkeys#再認証)が要る。既に `Admin` の人へ `role: Admin` を送り返す更新も同じである。外す側（降格・除名）は PAT でもでき、再認証は要らない |
| オーナーの行の所属の変更 | オーナー本人のみ（ほかの人は 403）。ロールの変更と削除はオーナー本人でもできない |
| 招待の発行・一覧・再送・取り消し（`/v1/tenants/{id}/invitations`） | オーナー + テナント `Admin`。ただし `Admin` の招待の発行と再送はオーナーのみで、上の行の条件が掛かる。PAT は一覧に `read:tenant`、それ以外に `write:tenant` |
| 招待の中身を見る（`POST /v1/invitations/preview`） | トークンを持つ人（ログイン不要） |
| 招待の承諾（`POST /v1/invitations/accept`） | 招待先のアドレスでログインしている本人（セッションのみ） |
| 自分宛ての招待一覧（`GET /v1/invitations`） | メール確認済みの利用者（セッションのみ） |
| 自分宛ての招待の承諾（`POST /v1/invitations/{invitation_id}/accept`） | 招待先のアドレスでログインしているメール確認済みの本人（セッションのみ） |
| 自分宛ての招待の辞退（`DELETE /v1/invitations/{invitation_id}`） | 招待先のアドレスでログインしているメール確認済みの本人（セッションのみ） |
| プロジェクトの作成 | オーナー + テナント `Admin` |
| プロジェクトの更新・削除 | オーナー + テナント `Admin`（個人プロジェクトはオーナーのみ）。完了時に進捗を 100 にする設定（`auto_progress_on_done`）も更新に含む。削除はセッション専用 |
| プロジェクトメンバーの管理・Webhook の管理・GitHub 連携の管理 | オーナー + プロジェクト `Admin` + テナント `Admin`（個人プロジェクトはテナント `Admin` を通さない） |
| 他人の成果物の整理（タスク・コメント・作業時間の削除、共有ビューの更新・削除、添付の解除、フォルダ共有の管理、退会した人のレビュー指摘の取り下げ） | オーナー + そのプロジェクトに入れるテナント `Admin`。個人プロジェクトも、招かれて入れる `Admin` を通す。プロジェクトに属さないフォルダの共有は、テナント `Admin` なら管理できる。コメントと作業時間の編集は本人だけ。共有していないビューは、作成者とオーナーだけが更新・削除できる |
| GitHub 連携の連携先を選ぶ | GitHub 連携の管理と同じ人。ただしオーナーと入れるテナント `Admin` 以外には、GitHub 側でインストールが見える全リポジトリの admin であることの確認を求める |
| GitHub 連携の状態を見る | プロジェクトに入れる人（セッションのみ） |
| 継承の切り替え（`PUT /v1/tenants/{id}/projects/{project_id}` の `inherit_tenant_members`） | プロジェクトメンバーの管理と同じ人。メンバーの変更と同じロックの中で確かめる。個人プロジェクトは 400（`personal-project-inheritance`） |
| 担当者候補の一覧（`GET .../assignable-users`） | プロジェクトに入れる人。PAT は `write:task`。返すのは id / username / avatar_url と、このテナントでの department / team。department / team は未設定なら null で、プロフィールを読めない主体（ゲスト、`read:tenant` の無い PAT、プロジェクト限定の PAT）には全員 null で返す |
| 担当者候補の名前引き（`GET .../assignable-users?username=`） | 同上。ただし PAT は `read:task` でもよい |
| 担当者候補の複数の名前引き（`GET .../assignable-users?usernames=a,b,c`） | 名前引きと同じ（PAT は `read:task` でもよい）。一度に 20 件まで。一致した利用者だけを返し、知らない名前は応答に出ない。`username` との併用・名前が空・上限越えは 400 |
| 期間なしのタスクの一覧（`GET /v1/tenants/{id}/schedule/unscheduled`） | テナントに入れる人と、ゲスト。PAT は `read:task`（`write:task` も通る）で、プロジェクト限定の PAT は 403。見えるプロジェクトは予定（`/schedule`）と同じ決め方で、ゲストは明示 member の project の分だけ（`ensure_tenant_access_or_guest_scope` と `schedule_projects`）。担当者の絞りに `include_unassigned` を付けると、担当者のいないタスクも通す |
| 期間なしのタスクの件数（`GET /v1/tenants/{id}/schedule/unscheduled/count`） | 一覧と同じ（PAT は `read:task`、`write:task` も通る。プロジェクト限定の PAT は 403。ゲストは明示 member の project の分だけ）。見えるプロジェクトと絞りは一覧と同じ関数を通すので、件数は一覧の `total` と同じ数になる |

テナントの設定・メンバー・招待を変える操作と PAT の一括失効は、操作と同じトランザクションで監査ログに残す（[監査ログに記録するアクション](/dev/features/admin#監査ログに記録するアクション)）。

一覧と取得で条件を揃えているのは、一覧に出るのに開けないテナントを作らないためである（#572）。ゲストのテナントは一覧に出るが取得は開かない、という非対称だけは意図して許した。`membership: "Guest"` がその見分けであり、クライアントはこの値で開けるエンドポイントを判断する。

### テナント一覧の membership

`GET /v1/tenants` は `TenantListItemResponse`（`TenantResponse` の全欄 + `membership`）を返す。`owner_id` は `Owner` の行の利用者である。`membership` は自分の行が `Owner` なら `Owner`、ほかのロールの行なら `Member`、行が無ければ `Guest` になる。`membership` は `TenantMembershipKind` で、`TenantRole` と同じ流儀の PascalCase 文字列（`Owner` / `Member` / `Guest`）である。取得・作成・更新のエンドポイントは `TenantResponse` を返す。ゲストにはテナント設定の欄（`owner_id` / `drive_quota_bytes` / `require_2fa`）を返さない（null）。

frontend は `membership` と `member_role` から、権限の無い操作を出さない。テナントの一般設定の編集、2FA の強制の切り替え、PAT の一括失効と、「テナント設定」「セキュリティ」「監査ログ」への入口は `Owner` と `Admin` に出し、テナントの削除とオーナーの移譲は `Owner` にだけ出す。他人のコメントの削除と添付の解除も `Owner` と `Admin` に出す。プロジェクトの作成（サイドバーの「+」と作成画面）は `Owner` と `Admin` にだけ出す。プロジェクト設定の一般の保存と削除は、共有プロジェクトでは `Owner` と `Admin`、個人プロジェクトでは `Owner` にだけ出す。サイドバーの「設定」は残し、ワークフロー・ラベル・カスタムフィールドなど、プロジェクトに入れる人に API が許す節へは入れるようにする。それでも拒否されたときは、403 を権限不足として表示する。

### 担当者候補のスコープ

担当者候補の一覧と名前引きでスコープが違うのは、返す量が違うためである。名前を指定しない形は「そのプロジェクトで担当者にできる利用者全員」を 1 リクエストで返すので、読むだけの主体に許すと利用者を列挙されてしまう。メンバー未指定の共有プロジェクトではテナント全体が返る。`username` を指定した形は呼び出し側が既に知っている名前と完全一致した 1 人だけを返し、外れたときも候補を出さない。担当者で絞ったタスク一覧は読むだけの操作なので、こちらは `read:task` で通す。`usernames` を指定した形は、この名前引きを一度に 20 件までまとめたもので、同じく `read:task` か `write:task` で通す。返すのは指定した名前と一致した利用者だけなので、利用者の列挙にはならない。

### メンバー系のレスポンスと更新

メンバー系レスポンス（`TenantMemberResponse` / `ProjectMemberResponse`）には表示用の `user`（`UserSummary`: id / username / avatar_url）を同梱する。メンバー管理 UI（#317）が ID とは別に利用者名・アバターを引けるようにするためで、メールアドレス等は含めない。`TenantMemberResponse` はこのテナントでの `department` / `position` / `team` も返す。オーナーは `role` が `Owner` の行として一覧の先頭に返す（[オーナーの行](#オーナーの行)）。

`PUT /v1/tenants/{id}/members/{user_id}`（`UpdateTenantMemberRequest`）は全欄省略可で、省略した欄（`None`）は変更しない。`role` を省略可にしているのは、所属だけを直す保存が古い `role` を送り返して、別の管理者による降格を巻き戻さないためである。部署・役職・チームは前後の空白を除き、空文字なら NULL に戻す。オーナーの行への PUT は本人だけが通り、本人以外は 403 になる。`Owner` を出入りさせる `role`（オーナーの行へ `Owner` 以外、ほかの行へ `Owner`）は 400（`owner-role-not-assignable`）で、何も保存しない。ロールが変わる PUT では、変更後のロールと、他人の行なら今のロールも付け外しできるかを確かめ、違えば 403 で所属も保存しない。`role` を省くか今と同じ値を送る PUT では確かめないので、他の `Admin` の所属はテナント `Admin` も変えられる。今のロールは対象の行を `FOR UPDATE` で押さえて読み、同じトランザクションで書く。除名も同じで、並行する昇格とすれ違って `Admin` を外すことはない。オーナーの行について、UI では本人にだけ所属の編集を出し、ロール変更と除外は出さない。

## 守っている不変条件

不変条件とその実装は次のとおりである。

| 不変条件 | 実装 |
|---|---|
| 明示 ACE はテナント所属と独立に置ける | `project_members::add_member` はテナントに居るかを問わない（#568 の「プロジェクトメンバー ⊆ テナントメンバー」は #688 で外した）。継承だけがテナント所属に依る |
| 除名は継承を外すだけで、明示 ACE を消さない | `tenant_members::remove_member` は `project_members` の行を消さない。残る行は `list_explicit_projects` で確かめられる |
| 利用者を削除しても同じ（管理者による強制削除も明示 ACE を消さない） | `admin_users::delete_user_cascade` も `project_members` ではなく `tenant_members` の行を消す |
| テナントに居ない人の明示 ACE は、そのプロジェクトの中だけのゲストアクセスに限られる | `has_tenant_access` のゲスト分岐。テナント全体・Drive・通知には及ばない |
| 個人プロジェクトの自動生成行はゲストの入口にならない | `is_shared_project_explicit_member` / `guest_tenant_ids` / `explicit_member_project_ids` が個人プロジェクト（`personal_owner_id` のあるプロジェクト）を外す |
| テナントに居ない人に通知が飛ばない | `project_accessible_user_ids` がテナント在籍者との積集合を返す |
| テナントに居ない人がプロジェクトの Admin 枠を占有しない | `would_drop_last_admin` がテナントに残っている Admin だけを数える |
| プロジェクト側の操作が最後の在籍 Admin を落とさない | `would_drop_last_admin` が 409。ただし共有プロジェクトの最後の 1 行なら外せる（0 件になり継承へ戻る。管理はテナントオーナーが引き継ぐ）。個人プロジェクトは 0 件でも継承へ戻らないので 409。読みと書きの間に割り込まれないよう、プロジェクトメンバーの追加・更新・削除とテナントメンバーの除名が同じテナント行を `FOR UPDATE` で掴み（`project_members::lock_membership_changes`）、プロジェクトメンバーの追加・更新・削除は認可（`require_project_admin`）もロックの後に見る。ロックの外で済ませた所属の確認は古くなりうるので、テナントのロールもロックの中で読み直す。ロック待ちの間に降格・除名された人の書き込みは 403 になる |
| そのプロジェクトを管理できる人が常に居る | `require_project_admin` がテナントオーナーを無条件で通す。保証主体はオーナーだけである。テナント `Admin` も共有プロジェクトを管理できるが、オーナーに降格・除名されうる |

明示 ACE を残すのは[継承と明示](#継承と明示)の定めによる。副次的に、除名した人を戻したときに元の割り当てがそのまま復元され、その人しか指定されていなかったプロジェクトが 0 件になって継承へ戻ることも防ぐ。閉め出したい場合はプロジェクトメンバーからも外す（`list_explicit_projects` が対象を挙げる）。

「最後の Admin を残す」判定は数えてから書くので、掴まないと 2 通りの抜け方がある。同じプロジェクトで互いを降格させ合う経路と、降格が「まだ居る」と読んだ後・書く前にその相手が除名される経路である。後者はプロジェクト行を掴んでも守れない。判定が読むのは `tenant_members` でもあるので、ロックはテナント行 1 つに寄せている。最後の 1 行の削除が「他の行は無い」と読んだ後に追加が通ると、Admin の居ない明示 ACE（Viewer だけ）が残るので、追加も同じロックを取る。同じテナントの別プロジェクトのメンバー操作まで待たされるが、管理操作は頻度が低い。

### 「在籍 Admin が 1 人以上」は不変条件ではない

直列化しても「A を降格してから、別の操作として B を除名」の順は両方とも正当なので、在籍している Admin が 0 人になることはある。除名側で数え直して 409 にすれば揃うが、対象が単独 Admin のプロジェクトを全部直すまでテナントから外せなくなり、退職者のオフボーディングが止まる。`admin_users::delete_user_cascade`（管理者による強制削除）はそもそも 409 を返せないので、止めても同じ状態には到達する。

この状態は行き止まりではない。テナントオーナー（共有プロジェクトならテナント `Admin` も）がそのプロジェクトのメンバーを直せる。`would_drop_last_admin` が在籍者だけを数えるのは、この状態から復旧できるようにするためである。行数で数えると、もう操作できない人が最後の枠を占有して復旧できなくなる。

## HTTP ステータス

状況ごとのステータスは次のとおりである。

| 状況 | ステータス |
|---|---|
| 未認証 | 401 |
| テナントに入れない / プロジェクトに入れない / ロール不足 | 403 |
| 再認証の要る操作を、直近の本人確認の無いセッションで呼んだ | 403（`reauth-required`） |
| テナントが存在しない / プロジェクトがそのテナントの配下にない | 404 |
| プロフィールの対象がそのテナントに関わっていない / 存在しない | 404（`users` はテナント横断の表なので、403 にして実在を明かさない） |
| 同じ利用者を二重に追加した / 既にメンバーの人を招待・承諾した | 409 |
| 招待の期限が切れている | 410 |
| 同じアドレスへ 60 秒以内に招待を送ろうとした | 429 |
| 最後の Admin を削除・降格しようとした（共有プロジェクトの最後の 1 行を削除する場合を除く） | 409 |

## 未実装と既知の制限

項目と現状は次のとおりである。

| 項目 | 現状 |
|---|---|
| 既存データの移行 | 行わない。`tenant_members` は空の状態から始まるため、非オーナーの利用者は API でメンバー登録するまでテナントに入れない |
| ゲストの招待 UI | frontend のプロジェクト設定（MembersSection）はテナントメンバーからしか選べない。テナント外の利用者を招くのは API を直接呼ぶ |
| ゲストの招待を締めるフラグ | 無い。プロジェクト Admin とテナント `Admin` なら誰でもゲストを招ける。テナント設定で締めるのは別 Issue で扱う |
| ゲストへの通知 | 飛ばない。`project_accessible_user_ids` がテナント在籍者に絞るため、プロジェクトには入れるのに通知が来ない非対称は既知である |
| `Viewer` ロール | 「所属している」以上の意味を持たない。読み取り専用の制限は未実装である。書き込みの制限は全ハンドラーに波及するため未着手である |
| テナント `Admin` の権限 | テナントの設定、共有プロジェクトの作成と管理、入れるプロジェクトの中の他人の成果物の整理、2FA 強制の切り替えと PAT の一括失効まで（[API と権限](#api-と権限)の表）。他人の個人プロジェクトには入れず、招かれて入れるときも成果物の整理だけができて、管理はできない。他人の `Admin` を付ける・外すことはできず、オーナーに頼む。降格の即時失効は保証しない（認可時点で許されていた進行中の要求は完了しうる） |
| フォルダ共有 | テナントから外しても `drive_folder_shares` は失効しない。共有は所属とは独立した明示的な付与として扱っている |
| 管理 UI | プロジェクトメンバーは frontend 実装済み（#317。プロジェクト設定のメンバー節）。テナントメンバーはテナント設定のメンバーページ（ロール変更・所属の編集・除外・メールでの招待）。2FA 強制の切り替えと PAT の一括失効は、テナント設定のセキュリティのページ（オーナーと `Admin` にだけ操作を出す）。監査ログの閲覧は、テナント設定の監査ログのページ（オーナーと `Admin` にだけ出す）。CLI は未実装である |
| ゲストからのプロフィール閲覧 | できない（403）。同じプロジェクトの人に絞って開く規則は持っていない |
| 招待と登録の停止 | 管理者が新規登録を止めている（`user_registration_enabled = false`）と、未登録の受け手は招待を承諾できない |

## 決定の記録

| 日付 | 決定 | 理由 |
|---|---|---|
| 2026-11-28 | テナントへの招待を本文上部に表示し、承諾・辞退できるようにする（TASK-594） | メールを開かずに参加できるようにする。招待の行から一覧を作れば、期限切れ・取り消し・招待者の権限変更が表示に反映される |
| 2026-09-06 | 旧版で除名された人の残存行を migration で消さず、明示 ACE として扱う（#688 レビューの P1 に対する裁定） | 残存行は管理者が明示的に置いた ACE であり、継承の消滅を理由に無効にする根拠が無い |
| 2026-09-05 | ゲストへのプロジェクト一覧と My Tasks は 403 をやめ、自分が明示 member の project に絞って返す（#688 レビュー） | frontend の project 解決（URL の projectKey から UUID）とテナント選択直後の着地（My Tasks）がこの 2 つの一覧に依存しており、UI 用のエンドポイントを新設するより一覧を絞る方が判定を一箇所に保てる。当初は 403 を採っていた |
| 2026-10-21 | 共有プロジェクトの最後のメンバーは Admin でも外せる（TASK-217）。他の行が残る削除・単独 Admin の降格・個人プロジェクトは 409 のまま | 0 件にして継承へ戻す手段として |
| 2026-10-21 | 会社での情報（部署・役職・チーム）は `users` ではなく `tenant_members` に持ち、テナント `Admin` / オーナーが編集する。本人による編集は未対応（TASK-334） | 記録なし |
| 2026-10-25 | テナント `Admin` に共有プロジェクトの作成と、入れる共有プロジェクトの更新・削除・メンバー管理・Webhook 管理を許す（TASK-372）。見える範囲は変えず、個人プロジェクトは対象外 | 作成者を ACE に入れる案と継承フラグを足す案は退けた。退けた理由は記録なし |
| 2026-11-02 | 担当者候補に部署・チームを載せ、担当者欄でまとめて選べるようにする（TASK-396）。担当者の API とデータモデルは変えず、フロントが利用者 ID に開いて送る | 候補の一覧はプロフィールより広い主体が通るので、部署・チームはプロフィールを読める主体にだけ返し、候補そのものは従来どおり返す |
| 2026-11-04 | オーナー本人が自分の部署・役職・チームを設定できるようにし、`tenants` の列に保存する（TASK-443）。他の人によるオーナーの所属の編集は開かない | `tenant_members` に行を足す案は、通知の宛先と在籍 Admin の数え方が変わるので退けた |
| 2026-11-11 | プロジェクトにテナントのメンバーを継承するかの真偽（`inherit_tenant_members`）を持たせ、既定で継承する。明示 ACE を置いても継承は止まらず、載せた人は載せた役で入る。既存のプロジェクトはすべて継承する形に移す（TASK-501）。TASK-217 の「最後の 1 行は Admin でも外せる」は、継承するプロジェクトに限って残す | 役を付けるためにメンバーを載せただけで、他のテナントのメンバーと BOT（TASK-407）が外れていた。載せると他が外れる否定の形をやめ、NTFS の継承属性と同じく継承の停止を明示の操作にする。今までの絞りは役を付けるために生まれた物で意図した物ではないと見て、移しでは継承に寄せる |
| 2026-11-25 | GitHub 連携の管理を、プロジェクトメンバーと Webhook の管理と同じ人に許す。連携の状態はプロジェクトに入れる人がセッションで読める（TASK-595） | テナントオーナーだけが連携でき、テナント `Admin` とプロジェクト `Admin` は状態を読むこともできなかった。詳細は [GitHub App 連携](/dev/features/tasks/github-app#認可) に置く |
| 2026-12-01 | プロジェクトのアイコン画像のアップロードを、名前・説明・アイコンの更新と同じ人に許す（TASK-613） | テナントのアイコン画像はテナントの設定を変えられるオーナーに許している。プロジェクトでも、画像は名前・絵文字と同じ設定の一部として扱う |
| 2026-11-25 | GitHub 連携の連携先の選択は、オーナーと入れるテナント `Admin` 以外には GitHub 側の全リポジトリ admin の確認を求める（TASK-595） | プロジェクト `Admin` の ACE はプロジェクトの中の権限で、インストールが見える GitHub 側の組織のリポジトリを任せる根拠にならない。詳細は [GitHub App 連携](/dev/features/tasks/github-app#連携先を選ぶ根拠) に置く |
| 2026-12-10 | 担当者候補の口に、複数の名前を一度に引く `usernames`（カンマ区切り、20 件まで）を足す。権限は名前引きと同じ `read:task` でもよい（TASK-627） | CLI の一括作成が、異なる担当者名の数だけ往復していた。返すのは指定した名前に一致した利用者だけなので、候補の列挙にはならない（名前引きと同じ）。上限は、名前が 255 文字まで持てることから、20 件で URL が約 5 KB に収まる数にした（多くの proxy や server が受ける 8 KB 前後に収める） |
| 2026-12-10 | 期間なしのタスクの件数を返す `schedule/unscheduled/count` を足す。権限は一覧と同じ（`read:task`、ゲストは明示 member の project の分だけ、プロジェクト限定の PAT は 403）（TASK-633） | 件数は一覧の `total` と同じ数を返すだけで、一覧より多くを見せない。見えるプロジェクトと絞りを一覧と同じ関数で決め、二つのエンドポイントで範囲がずれないようにした |
| 2026-12-11 | オーナーを `tenant_members` の `Owner` の行で表し、`tenants.owner_id` と所属 3 列を消す。API の `owner_id` は行から求めて返し続ける。オーナーの譲渡は作らない（TASK-702） | オーナーを `tenants` の列と所属行の 2 か所で読み分ける判定と、メンバー一覧の合成行をやめる。`owner_id` を残す案は、列と行が同じ人を指す条件が増えるので退けた。1 テナントに 1 人は部分 UNIQUE で守る |
| 2026-12-12 | 個人プロジェクトかどうかは `personal_owner_id` の有無だけで決め、`projects.is_personal` を消す。API の `is_personal` は持ち主の有無から求めて返し続ける（TASK-705） | 2 列の組み合わせを縛る制約が無く、食い違うと判定する場所ごとに答えが変わる。持ち主の無い個人プロジェクトは継承で全員に開くので、判定を 1 列に寄せた |
| 2026-12-09 | `Admin` を付ける・外すのはオーナーだけにする。自分の降格と離脱は除く（TASK-738） | `Admin` が 1 人乗っ取られると、他の `Admin` を全員外して別のアカウントを `Admin` にできた |
| 2026-12-16 | 2FA 強制の切り替え・PAT の一括失効・テナントの削除・`Admin` を付ける操作（招待を含む）に再認証を求め、セッション専用にする（TASK-734） | 盗まれたセッションや漏れた PAT だけで、2FA の強制を切ることも `Admin` を作ることもできた。招待を外すと、自分のアドレスへ `Admin` の招待を送って再認証を避けられる |
| 2026-12-16 | 2FA 強制の切り替えと PAT の一括失効をテナント `Admin` に開け、強制下ではオーナーにも 2FA を求める（TASK-735） | `Admin` の権限をオーナーに近づける（TASK-730）。2FA の判定を省くと、2FA の無いアカウントで強制そのものを切れる |
| 2026-12-09 | テナントの設定（名前・説明・アイコン・Drive 容量）をテナント `Admin` に開ける。テナントの削除はオーナーだけのままにする（TASK-731） | オーナーが居ないと日常の管理が止まる（TASK-730） |
| 2026-12-09 | 他人の成果物の整理を、そのプロジェクトに入れるテナント `Admin` に開ける。見える範囲は変えない。作業時間の編集は本人だけのままにする（TASK-732） | オーナーが居ないと、荒らされたコメントも消せない。作業時間は、書き換えた人が記録に残らない |
| 2026-12-09 | 閉じた共有プロジェクトをテナント `Admin` にも開く（TASK-733）。2026-10-25 の「見える範囲は変えない」を改める。担当者の候補と通知の宛先にも入る。個人プロジェクトは開かない | オーナーが居ないと、閉じたプロジェクトの管理が止まる。Inbox は本人の下書き置き場で、テナントの管理と関係が無い |
| 2026-12-16 | My Tasks を、今入れるプロジェクトのタスクだけに絞る（TASK-733） | 担当の行は降格やプロジェクトから外された後も残るので、入れなくなったプロジェクトのタスクの題とプロジェクト名が見え続けていた |
| 2026-12-16 | メンバーのロール変更と招待の作成・再送・取り消しは、所属・招待の行より先にテナント行をロックする（TASK-736） | 監査ログの外部キーがテナント行を取る。所属・招待の行を先に取ると、テナントの削除と逆順に待ち合ってデッドロックする |
| 2026-12-16 | テナントの監査ログの閲覧を、オーナーとテナント `Admin` にセッション専用で開ける（TASK-737） | システム管理者しか読めず、テナントの中で誰が何を変えたかを、テナントを管理する人が確かめられなかった |
