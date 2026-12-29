---
title: メール認証のフロー
description: 登録からメール確認・ログインまでのシーケンスと、Apalis ワーカーの監督と復帰
updated: 2026-12-22
sidebar:
  order: 4
---

登録からメール確認・ログインまでのシーケンスを記述する（Apalis + PostgreSQL ジョブキュー）。

運用 UI として [Apalis Board](https://github.com/apalis-dev/apalis-board) を `http://localhost:3400/` で提供する（キュー `verification_email` の監視・再試行状況）。ジョブペイロードにメールアドレスが含まれるため、board の UI/API は管理者セッション必須である。認証トークンはペイロードに載せず、ワーカーが生成して Redis のみに保持する。

## シーケンス図

流れは次のとおりである。

```mermaid
sequenceDiagram
    autonumber
    actor U as 利用者
    participant F as フロント(Web)
    participant B as API(バックエンド)
    participant A as Apalisワーカー<br/>(同一プロセス)
    participant Q as PostgreSQL<br/>(Apalis ジョブキュー)
    participant DB as PostgreSQL<br/>(アプリ DB)
    participant R as Redis
    participant S as SMTPサーバ
    participant M as メール

    rect rgb(240, 248, 255)
    Note over U,F: アカウント作成
    U->>F: 登録情報を入力
    F->>B: POST /v1/auth/register
    B->>DB: トランザクション<br/>利用者作成（未認証）
    B->>Q: Apalis にジョブ投入<br/>(user_id, email)
    alt エンキュー成功
        B->>F: 201 Created
    else エンキュー失敗
        Note over B,F: 利用者は未認証のまま残す
        B->>F: 503（認証メール再送の案内）
    end
    F->>U: メール確認の案内を表示
    par バックグラウンド送信（Apalis）
        A->>Q: ジョブ取得（NOTIFY + ポーリング）
        A->>R: トークンを生成して保存（世代はジョブを積んだ時刻・Lua で原子的に比較）
        A->>S: 認証メール送信
        S->>M: 配信
        A->>Q: ジョブ完了（成功）
    and 送信失敗時
        A->>Q: 間隔を空けて再試行（試行は最大 5 回・job::RetryDelayLayer）
        Note over A,Q: 失敗が続くとジョブは failed 相当で打ち切り<br/>新しい世代が保存された後の古いジョブの試行は Redis 更新・送信をスキップ
    end
    end

    rect rgb(245, 255, 245)
    Note over U,F: メールのリンクからフロントへ
    U->>M: メール受信・リンクをクリック
    M-->>U: ブラウザでフロントを開く<br/>（token は URL エンコード済み）
    U->>F: /verify-email?token=... でアクセス
    F->>F: URL から token を取得（デコード）
    end

    rect rgb(255, 250, 240)
    Note over F,B: 認証完了（副作用は API が担当）
    F->>B: POST /v1/auth/verify-email（JSON: token）
    B->>R: トークン検証・消費（GETDEL + Lua）
    alt トークン有効
        B->>DB: email_verified = true に更新
        B->>F: 200 OK
        F->>U: 認証完了の表示
    else 無効・期限切れ
        B->>F: 400
        F->>U: エラー／再送案内
    end
    end

    rect rgb(255, 245, 245)
    Note over U,F: 認証メールの再送（任意）
    U->>F: 再送を依頼
    F->>B: POST /v1/auth/resend-verification-email
    B->>R: 再送間隔チェック（SET NX・60秒）
    alt 60 秒以内の再送
        B->>F: 429
        F->>U: 時間をおいて再度案内
    else 枠を取得
        B->>DB: 利用者の状態を確認
        alt 送信可能な未認証の利用者
            B->>Q: Apalis にジョブ投入
            B->>F: 200 OK
            F->>U: 「送信しました」等
            A->>Q: ジョブ取得
            A->>R: 新トークン保存（より新しい世代のみ・旧トークン無効化）
            A->>S: メール再送
            S->>M: 配信
            A->>Q: ジョブ完了
        else 未登録・既認証・BOT・停止中
            B->>F: 200 OK（送信可能なときと同一の本文。ジョブは積まない）
            F->>U: 「送信しました」等
        end
    end
    end

    rect rgb(248, 248, 255)
    Note over U,F: ログイン（認証後）
    U->>F: メール・PWでログイン
    F->>B: POST /v1/auth/login
    alt 未メール確認
        B->>F: 403（message: email-not-verified）
        F->>U: メール確認の案内
    else メール確認済み
        B->>F: 204 No Content（セッション Cookie）
        F->>U: ログイン後画面へ
    end
    end
```

登録済みのアドレスで登録を受けたときは、メールアドレスの列挙を防ぐため同じ 201 を返し、認証メールの代わりに `already_registered_email` のジョブで通知メールを送る。

## 旧 Outbox 方式からの変更点

変更点は次のとおりである。

| 項目 | 以前 | 現在 |
|---|---|---|
| キュー | `verification_email_outbox` テーブル + ポーリング | Apalis `PostgresStorage`（`verification_email` キュー） |
| 登録後 | 同一 TX で outbox 行 + `wake_worker` | TX は利用者の INSERT のみで、コミット後に `enqueue`（失敗時は 503・再送で回復） |
| ワーカー | 自前 supervisor・SKIP LOCKED | Apalis ワーカー（NOTIFY・リトライ・グレースフルシャットダウン） |
| 失敗処理 | `attempts` / `failed` 列を手動更新 | `job::RetryDelayLayer`（試行は最大 5 回。間隔は[保証](#保証)） |
| 運用 UI | なし | Apalis Board（`/`） |
| ワーカーの生存回復 | 自前 supervisor | `job::supervise` が終了した世代を別 ID で作り直す（[ワーカーの監督と復帰](#ワーカーの監督と復帰)） |

## ワーカーの監督と復帰

全キュー（7 本）の apalis ワーカーは `job::supervise` の監督ループの下で動く。apalis のワーカーは heartbeat が失敗すると終了し、プロセスも HTTP も生きたままジョブが Pending で滞留する。本番では DB の IO 停滞でプールの取得が 30 秒を超え、7 本すべてが終了して 19 時間滞留した。

### 世代別 ID

`apalis.workers.id` は `{queue}-worker-{プロセス起動時の UUID}-{世代番号}` である。同じ ID で登録し直すと 2 つの問題が起きる。

- `register.sql` の更新はセッション単位の advisory lock 付きなので、別のプール接続からだと `WORKER_ALREADY_EXISTS` で即死する
- `last_seen` が更新され続けるので、死んだ世代が掴んでいた Running / Queued のジョブが孤児回収（`last_seen` から 5 分）の対象にならない

ID を変えれば旧行の `last_seen` が止まり、5 分後に新世代の heartbeat がそのジョブを Pending に戻す。旧行は `jobs.lock_by` から参照されるので消さない。

### 監督ループ

shutdown の前に世代が終わったら、Ok・Err・panic を問わず待ってから作り直す。待ちは 1 秒から倍々で最大 60 秒である。5 分以上動いた世代の後は 1 秒に戻す。shutdown の後は結果を問わず作り直さない。

世代は `run_until` ではなく ctx の `stop()` で止める。`run_until` は起動前に signal が来ると停止が捨てられ、ワーカーが止まらなくなる。

### ジョブの panic

ジョブの panic は世代を落とさない。7 本のワーカーは `job::worker::with_job_layers` で同じ層を組み、いちばん内側の層（`CatchJobPanicLayer`）が panic をその試行の失敗に変える。失敗は通常の `Err` と同じ道を通るので、`job::RetryDelayLayer` が間隔を空けて取り直させ、試行は `max_attempts`（5 回）で止まり、行は Failed で残る。最終的な失敗は Sentry へ 1 件だけ届く。同じワーカーで動いていたほかのジョブは最後まで走る。

`last_result` には、panic の文言ではなく固定の文（`job panicked`）を残す。panic の文言には宛先などが混ざりうる。

実行時に組み立てられた panic の文言は、`last_result`・標準エラー・ログ・Sentry のどれにも出ない。backend のプロセスの panic は、ジョブに限らず `observability::report_panic`（`main` の先頭で置く唯一の panic フック）が報告する。報告に載るのは場所・スレッド名・スタックトレースと、コンパイル時に決まる文言だけで、ほかの文言は `<panic message withheld>` に置き換わる。Sentry の panic 連携は入れていない。ジョブの panic は試行ごとにこの報告が Sentry へ届き（最大 5 件）、最終的な失敗の報告は別に 1 件である。`JoinError` は panic の文言を含むので書式化せず、`service::join_error::join_error_cause` の固定の文を使う。

apalis の状態を書く層はこの層より内側にあり、panic では通らない。そのため、この層が状態を Failed に書く。書かなければ行は Running のまま残り、掃除の対象にならず、再起動のたびに走り直す。

プロセスの強制終了で世代が落ちた場合は、孤児回収が `attempts` を 1 増やして Pending に戻す。`apalis.get_jobs` は Pending の行の回数を見ないので、取り出した時点で `attempts` が `max_attempts` に達している行は、失敗の報告の層（`job::failure_report`）がハンドラーを呼ばずに Failed で終える（`last_result` は `job attempts exhausted`）。

ワーカーは 7 本とも行を 1 行ずつ取り、取った行はすぐ実行に入る（`job::storage_config` の `batch_size`）。実行の枠が埋まっている間は取らないので、待っている行は Pending のままで `attempts` も変わらない。孤児回収は、掴まれたまま待っていた行の `attempts` も増やす。まとめて取ると、1 度も走っていない行が上限で打ち切られる。

apalis は `batch_size` の 4 倍を、ロックと完了を運ぶチャネルの大きさにも使う。停止中のワーカーは、実行中のジョブが終わるまでチャネルを空にしない。チャネルが実行中の件数より小さいと、完了の送信が待ったままになり、ワーカーが終わらない。そこで `job::WideEvents` が、取得の件数は 1 行のまま、チャネルだけを実行中の件数が届かない大きさにする。同時実行数に上限の無い招待メールのワーカーも同じ経路を通る。

実行されずに `attempts` が増える行は、取得の確定からハンドラーの開始までの間に世代が終わる場合にだけ残る。その行は Queued のまま残り、孤児回収（約 5 分後）で `attempts` が 1 増える。当てはまるのは次の 3 つである。

- 正常停止の合図が、取得のクエリを確定してから結果を受け取るまでの間に重なった
- プロセスが強制終了された（SIGKILL・メモリー不足など）
- 確定した取得の結果を、接続が切れて受け取れないまま世代が終わった

範囲は、世代の終了 1 回につき 1 キュー 1 行・1 回分である。残りの試行が 1 回だった行は、実行されずに Failed になりうる。apalis を変えないと塞げないので残す。

定期の掃き出し（通知メール・Webhook の配信・期限の通知・書き戻しの拾い直し・各種の掃除）は監督ループの外で動く。1 周の処理が panic したら `job::supervise::catch_tick` が受け止めて ERROR を出し、次の周へ進む。

### 保証

再試行はされるが exactly-once ではない。ACK の前に世代が終わったジョブは孤児回収の後に再実行されるので、メールが重複して届くことがある。メール以外のジョブ（GitHub 連携・レビュー要約など）も同じである。中断した試行も回数に数え、5 回を使い切っていれば、回収の後に処理を始めず失敗にして Sentry に報告する。ワーカーが受け取っただけで始めていなかったジョブも、回収で 1 回と数える。

失敗した試行の後は、行の `run_at` を先へずらし、5 秒・30 秒・2 分・10 分（それぞれ 0〜20% の揺らぎを足す）空けて取り直す。待つ間はワーカーの枠を占めず、待ちは再起動をまたいで残る。

メールのトークンの世代は、ジョブを積んだ時刻（タスク ID の ULID の時刻）で、試行をまたいで変わらない。再送のジョブなどで新しい世代が保存された後は、古いジョブの試行は保存も送信もせずに成功で終える。同じ時刻に積まれた別のジョブも、先に保存された方を置き換えない。同じジョブの再試行は、自分が保存したトークンを置き換える。

トークンは送信の前に保存するので、送信に失敗すると前のリンクは無効のままになる。SMTP が失敗を返したのに配信されていたときは、次の試行がそのリンクを無効にする。再送のジョブが送信に失敗し続けたときは、先に届いていたリンクも無効のまま残り、利用者はもう一度再送する。

### プール

`backend::server::setup_pool` は 16 本である。ワーカーごとに LISTEN 用の接続が 1 本ずつ常時占有される（7 本）ので、残りの 9 本を heartbeat・poll・孤児回収・ハンドラーからのジョブ投入が共有する。これは通常時の予算で、世代交代中は旧世代のリスナーの接続が UNLISTEN まで一時的に残る。

### Board の表示

ワーカー一覧には古い世代の行も残る。ctx を監督側で作るので、`layers` 列はサービスの型名ではなく `()` になる。

## 未実装と既知の制限

- heartbeat の更新が 0 件になる事象（`WORKER_DOES_NOT_EXIST`）が本番で 1 回観測されたが、原因は分かっていない。起きても監督が作り直すので復帰はする

## 決定の記録

| 日付 | 決定 | 理由 |
|---|---|---|
| 2026-05-24 | 自前の Outbox をやめて Apalis のキューに移す | 記録なし |
| 2026-10-24 | 全キューのワーカーを `job::supervise` の監督ループの下で動かし、世代別 ID で作り直す | DB の IO 停滞で 7 本すべてが終了し、ジョブが 19 時間滞留した |
| 2026-12-28 | ジョブの panic を層で受け止めて試行の失敗にし、取り出した時点で `max_attempts` に達している行は実行せずに Failed で終える。定期の掃き出しも 1 周ごとに panic を受け止める（TASK-945） | panic がワーカーの世代ごと落とし、行は孤児回収のたびに回数を見ずに走り直した。同じワーカーのほかのジョブも毎回途中で切れた |
| 2026-12-28 | ワーカーの取得を 1 行ずつにする（TASK-945） | 既定は 1 回の取得で 10 行を掴む。すぐに走らない行も孤児回収で回数が増え、プロセスを落とし続けるジョブと同じ取得に入った正常なジョブが、実行されないまま Failed になりえた |
| 2026-12-28 | 取得の件数を同時実行数から決める（TASK-945） | 1 行に固定すると、完了を運ぶチャネルが 4 件になり、実行中のジョブが 5 件以上あるときの停止でワーカーが終わらなかった |
| 2026-12-28 | 取得は 1 行に固定し、チャネルの大きさを取得の件数から切り離す（`job::WideEvents`、TASK-945） | 同時実行数から決める式は、同時実行数 10 以上で停止が終わらず、4 以上で未実行の行の回数を増やした。招待メールは 10 行の取得のままで、実行中が 41 件以上のときに停止が終わらなかった |
| 2026-12-28 | 取得の確定からハンドラーの開始までに世代が終わった 1 行の `attempts` が増えることは残す（正常停止との重なり・強制終了・取得の結果の取りこぼし、TASK-945） | 取得の確定と実行の開始は apalis の中で分かれていて、apalis を変えないと塞げない。範囲は世代の終了 1 回につき 1 キュー 1 行・1 回分である |
| 2026-12-28 | panic の報告を自前のフック 1 つにまとめ、実行時に組み立てられた文言を backend のプロセスの全部の panic で伏せる。Sentry の panic 連携は外す（TASK-945） | 既定のフックと panic 連携は、panic の文言を試行ごとに標準エラーと Sentry へ出した。ジョブの中だけ伏せる形は、ジョブから起こした別スレッドの panic を塞げない |
