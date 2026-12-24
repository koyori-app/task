---
title: ドキュメントの共同編集
description: Yjs の状態の保存と中継、flush でのファイル本文への書き出し、版の残し方
updated: 2026-12-10
sidebar:
  order: 9
---

## 概要

[ドキュメント](/dev/features/drive/documents)を複数の人が同時に編集する仕組みである。編集の状態は Yjs の文書で持ち、サーバーは中身を読まずに更新を番号付きで保存して中継する。ファイル本文（Markdown）は、クライアントが自分の文書を Markdown にして送る flush で書く。

共同編集の状態がある間、本文の定義元は DB の Yjs の状態である。ファイル本文はその写しで、書くのは flush と外部の本文更新（`PUT .../content`）だけである。状態が無い間の定義元はファイル本文である。

## エンドポイント

すべて `/v1/tenants/{tenant_id}/drive/files/{id}` の下にある。

| メソッドとパス | 本文 | 応答 |
|---|---|---|
| `GET /collab` | | `{ collab: 状態 \| null, file }`。状態が無ければ `null` |
| `POST /collab` | `{ state, schema, etag }` | 状態。既にあれば出されたものを捨てて既存を返す。`etag` は `GET /collab` の `file.etag`（中継が書き換える `ETag` ヘッダーは使わない）。今の本文と違えば 409 |
| `POST /collab/updates` | `{ epoch, schema, update }` | `{ seq }` |
| `POST /collab/awareness` | `{ update }` | 204。保存せず中継だけする |
| `POST /collab/flush` | `{ epoch, schema, seq, markdown }` | `{ file, flushed_seq }` |
| `GET /collab/events` | | `text/event-stream` |
| `GET /revisions` | | 版の一覧。新しい順に 100 件まで |
| `GET /revisions/{revision_id}` | | 版の本文と編集者 |

状態は `{ epoch, schema, state, seq, flushed_seq }` で、`state` と `update` は Yjs の更新（v1）の base64 である。

SSE のイベントは次のとおりである。5 秒ごとにキープアライブのコメントを流す。

| `event` | `data` | いつ |
|---|---|---|
| `update` | `{"kind":"update","epoch":"<UUID>","seq":N,"data":"<base64>"}` | 更新を DB に入れてコミットした後 |
| `awareness` | `{"kind":"awareness","data":"<base64>"}` | awareness を受けたとき |
| `reset` | `{"kind":"reset"}` | 外部の本文更新で状態を消したとき |

## データ

表は次の 3 つである。定義は [m20261210120000_initial_schema.sql](https://github.com/koyori-app/task/blob/main/apps/backend/migration/src/m20261210120000_initial_schema.sql) にある。

| 表 | 持つもの |
|---|---|
| `drive_file_collab` | ファイルごとに 1 行。`epoch`、`schema`、畳んだ状態 `state`、最後に振った `seq`、ファイルに書いた `flushed_seq`、畳んでいない更新のバイト数、版に移す前の編集者 `editor_ids`、今の版 `revision_id` |
| `drive_file_collab_updates` | まだ畳んでいない更新。主キーは `(file_id, seq)` |
| `drive_file_revisions` | 版。本文、編集者、作成と更新の日時 |

どの表もファイルを消すと外部キーの CASCADE で消える。

## 世代と番号

- `epoch` は状態を作るたびに変わる UUID である。古い `epoch` の更新と flush は 409 を返し、DB にもファイルにも書かない
- 更新は 1 つずつ `seq` を振り、DB に入れてコミットしてから中継する。クライアントは欠番を見つけたら `GET /collab` で状態を取り直す。中継はコミットの後でロックの外なので、`reset` の後に古い `epoch` の更新が届き得る。クライアントは手元と `epoch` の違う更新を当てず、状態を取り直す
- `schema` はエディタのノードの定義の版（`SCHEMA_VERSION`）である。行より低い版の初期化・更新・flush は 409 で、高い版の更新が来たら行の版を上げる。y-tiptap が知らないノードを文書から消すためである
- 状態の作成はファイル行のロックの内側で行う。ロックの順は `tenants` → `drive_files` → `drive_file_collab` で、ロックを持ったままストレージと Redis に触れない

## flush の契約

flush はクライアントが自分の文書を Markdown にして、手元の最大の `seq` と一緒に送る。

- クライアントは送信待ちが空で、`seq` に欠番が無いときだけ送る。自分の更新が受理されて 2 秒後、入力が続いても 10 秒に 1 回送る
- サーバーは `flushed_seq` より新しい `seq` の Markdown だけを書く。古い `seq` の flush は書かずに成功を返すので、ファイルは逆戻りしない。行の `seq` より大きい `seq` は 400 を返す
- Markdown が今の本文と同じなら、ファイルを書かずに `flushed_seq` だけを進める
- flush のたびに畳んでいない更新を状態に畳む
- 書かずに終わるとき（409、認可、クォータ、追い越し）は、上げた新しいストレージキーを消す
- サーバーは Markdown が状態と合っているかを確かめない。flush できるのは `PUT .../content` で同じファイルを書ける人だけなので、権限は広がらない。食い違った Markdown は次の編集の flush で直る

状態を作っただけ（`seq = 0`）では flush しない。開いただけで増えるのは `drive_file_collab` の 1 行だけである。

## 外部の本文更新

`PUT .../content` は共同編集の状態を消し、コミットの後に `reset` を流す。開いている人の古い `epoch` の更新と flush は 409 になり、クライアントは状態を取り直して作り直す。外部の更新が共同編集より優先される。

## 版

版はファイルへの書き込みと同じトランザクションで、ファイル行のロックの内側で残す。

- flush は、その `epoch` で最後に作った版が 10 分以内ならその版を上書きし、過ぎていれば新しく作る
- 外部の本文更新は毎回新しい版を作る
- 版が 1 つも無いファイルへ初めて書くときは、書く前の本文も版にする。日時はファイルの元の `updated_at` である
- 1 ファイル 100 版までで、越えたら古い順に消す。1 MiB を超える本文と NUL を含む本文は版にしない。NUL は DB の文字列に入らず、除くと戻したときに本文が変わるためである
- 編集者は更新を送った人を `drive_file_collab.editor_ids` に貯め、版を作る・上書きするときに版へ移して空にする。flush した人だけを書かないのは、他の人の入力もまとめて flush するためである

版へ戻す操作は、エディタの文書をその版の内容に置き換える 1 つの更新として送る。新しい API は無く、取り消せる。

## 認可

共同編集のエンドポイントは、どれも `PUT .../content` と同じ検査をする。`write:drive` のスコープ、テナントへの所属、テナントのファイルであること、ファイルを書けること、編集できる MIME であることを見る。ファイルへ書く経路と状態へ更新を入れる経路は、ファイル行のロックの内側で認可をやり直す。更新は共有ロックで、更新どうしは待たず、ファイルの移動とだけ順番がつく。

SSE は接続時に加えて 30 秒ごとに検査し直し、通らなければ切る。間隔は `DRIVE_COLLAB_REAUTH_SECS` で変えられる。

版の一覧と本文は、本文を読める人（`read:drive` とファイルの閲覧）が読める。読むだけの人は共同編集に触れず、`GET /collab` の 403 で保存済みの本文の描画に留まる。

## 上限

越えたら 413 を返し、何も保存しない。

| 対象 | 上限 |
|---|---|
| 1 回の更新 | 512 KiB |
| 状態と畳んでいない更新の合計 | 8 MiB |
| 共同編集できる本文、flush の Markdown | 1 MiB |
| awareness 1 回 | 16 KiB |

共同編集のエンドポイントのリクエスト本文は 12 MiB まで受ける。

版と共同編集の状態は DB に置き、テナントのドライブの使用量（クォータ）には数えない。1 ファイルあたりの上限は、版が 100 × 1 MiB、状態が 8 MiB で、合わせて約 108 MiB である。数えると、版は個別に消せないので、使用量を減らす手段がファイルの削除だけになる。ファイルを消せば版と状態も消える。ファイルの数には上限が無いので、テナント全体で DB に置ける量は抑えていない。

## Redis

チャンネルは `drive-collab:{file_id}` で、`update`・`awareness`・`reset` を流す。pub/sub なので保存されず、切断中の更新はクライアントが状態を取り直して埋める。購読は process で共有する 1 本の Redis の接続から配り、利用者ごとの同時接続の上限で数える。規則は[プロジェクトのイベント](/dev/design/project-events)の Redis と同時接続の上限の節に書く。

## フロントエンド

`useDocumentCollab` が手順を持ち、エディタ（`DocumentEditor.vue`）は渡された Yjs の文書に結ぶだけである。

- SSE を開くのは書き込める人の、見えているタブだけである。タブが隠れて 60 秒たち、送信待ちと未 flush が無ければ SSE を閉じて awareness を消す。見えたら状態を取り直してつなぎ直す
- 画面を離れるときは、送信待ちの写しを送る（本文が 60 KiB 以下なら keepalive を付ける）。送信待ちは、通常の送信が受理の応答を見るまで残す。ページが残れば同じ更新をもう一度送るが、重ねて当てても同じ文書になる
- 届かずにページが消えた分は失う。送信待ちか未 flush がある間は、離れる前に確認を出す
- 送信が失敗したら、間隔を空けて送り直す。予約は失敗した経路ごとに足し、ある失敗が別の失敗の予約を消さない。bfcache から戻ったら SSE を開き直す
- awareness（カーソル・選択・マウスポインター・名前・色）は 250 ms に 1 回まで送る。名前と色は送り手の申告で、表示にだけ使う
- Markdown と Yjs の文書の変換はクライアントが行う。変換と Tiptap は `GET /collab` が 200 のときにだけ読む
