// ドキュメントの共同編集（`/drive/files/{id}/collab…`）の統合テスト。
// 規則は docs/dev/design/document-collab.md。
//
// Drive の行を作るので、backfill のテストと同じ鍵（`serial(drive)`）で直列化する。

use std::time::Duration;

use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use reqwest::Response;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter,
    TransactionTrait,
};
use serde_json::{Value, json};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::{
    Doc, GetString, ReadTxn, StateVector, Text, Transact, Update, XmlElementPrelim, XmlFragment,
    XmlTextPrelim,
};

use crate::common::{TestApp, TestUser, file_id_of, upload_drive_file};
use entity::{
    drive_file_collab, drive_file_collab_updates, drive_folder_shares, drive_folders,
    project_members, scopes::Scope, tenant_members, tenants,
};

pub(crate) const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const RW: [Scope; 2] = [Scope::ReadDrive, Scope::WriteDrive];

// ---- Yjs の更新を作る ----

/// 段落 1 つの文書（y-tiptap と同じく `XmlFragment` の名前は `default`）
pub(crate) fn base_doc() -> Doc {
    let doc = Doc::with_client_id(1);
    let frag = doc.get_or_insert_xml_fragment("default");
    let mut txn = doc.transact_mut();
    let p = frag.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
    p.push_back(&mut txn, XmlTextPrelim::new("base"));
    drop(txn);
    doc
}

pub(crate) fn full_state(doc: &Doc) -> Vec<u8> {
    doc.transact()
        .encode_state_as_update_v1(&StateVector::default())
}

/// `base` を当てたクライアント `client` が段落を 1 つ足した差分
pub(crate) fn paragraph_update(base: &[u8], client: u64, text: &str) -> Vec<u8> {
    let doc = Doc::with_client_id(client);
    let frag = doc.get_or_insert_xml_fragment("default");
    doc.transact_mut()
        .apply_update(Update::decode_v1(base).unwrap())
        .unwrap();
    let sv = doc.transact().state_vector();
    {
        let mut txn = doc.transact_mut();
        let p = frag.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
        p.push_back(&mut txn, XmlTextPrelim::new(text));
    }
    doc.transact().encode_diff_v1(&sv)
}

/// 更新を順に当てた文書の XML
pub(crate) fn xml_of(updates: &[&[u8]]) -> String {
    let doc = Doc::new();
    let frag = doc.get_or_insert_xml_fragment("default");
    {
        let mut txn = doc.transact_mut();
        for update in updates {
            txn.apply_update(Update::decode_v1(update).unwrap())
                .unwrap();
        }
    }
    let txn = doc.transact();
    frag.get_string(&txn)
}

/// ちょうど `target` バイトになる更新（`pad` という Text へ字を入れる）
pub(crate) fn update_of_size(target: usize) -> Vec<u8> {
    update_of_size_by(7, target)
}

/// `update_of_size` を Yjs のクライアント `client` で作る（別のクライアントの分は畳んでも消えない）
pub(crate) fn update_of_size_by(client: u64, target: usize) -> Vec<u8> {
    let make = |n: usize| {
        let doc = Doc::with_client_id(client);
        let text = doc.get_or_insert_text("pad");
        text.insert(&mut doc.transact_mut(), 0, &"a".repeat(n));
        full_state(&doc)
    };
    let mut n = target.saturating_sub(16);
    for _ in 0..8 {
        let update = make(n);
        if update.len() == target {
            return update;
        }
        n = (n as i64 + target as i64 - update.len() as i64) as usize;
    }
    panic!("could not build an update of {target} bytes");
}

pub(crate) fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

// ---- 利用者と API ----

/// PAT で呼ぶ利用者。セッションの cookie を使わないので、何人でも並べられる
pub(crate) struct Client {
    pub http: reqwest::Client,
    pub base: String,
    pub token: Option<String>,
    pub file: String,
    /// `X-Collab-User` に付ける値（フロントエンドの共同編集のセッションを作った利用者）
    pub collab_user: Option<String>,
}

impl Client {
    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let req = self
            .http
            .request(method, format!("{}{}{path}", self.base, self.file));
        let req = match &self.collab_user {
            Some(user) => req.header("X-Collab-User", user),
            None => req,
        };
        match &self.token {
            Some(token) => req.bearer_auth(token),
            None => req,
        }
    }

    /// 同じ認証のまま、`X-Collab-User` を付けて呼ぶ
    pub fn claiming(&self, user: impl ToString) -> Client {
        Client {
            http: self.http.clone(),
            base: self.base.clone(),
            token: self.token.clone(),
            file: self.file.clone(),
            collab_user: Some(user.to_string()),
        }
    }

    pub async fn get(&self, path: &str) -> Response {
        self.req(reqwest::Method::GET, path)
            .send()
            .await
            .expect("get")
    }

    pub async fn post(&self, path: &str, body: Value) -> Response {
        self.req(reqwest::Method::POST, path)
            .json(&body)
            .send()
            .await
            .expect("post")
    }

    pub async fn put_content(&self, content: &str) -> Response {
        self.req(reqwest::Method::PUT, "/content")
            .json(&json!({ "content": content }))
            .send()
            .await
            .expect("put")
    }

    pub async fn content(&self) -> String {
        let id = self.file.rsplit('/').next().unwrap();
        let res = self
            .http
            .get(format!("{}/v1/drive/files/{id}/content", self.base))
            .bearer_auth(self.token.as_deref().unwrap())
            .send()
            .await
            .expect("content");
        assert_eq!(res.status(), StatusCode::OK);
        res.text().await.unwrap()
    }

    pub async fn collab(&self) -> Value {
        let res = self.get("/collab").await;
        assert_eq!(res.status(), StatusCode::OK);
        res.json().await.unwrap()
    }

    pub async fn init(&self, state: &[u8], schema: i32, etag: &str) -> Response {
        self.post(
            "/collab",
            json!({ "state": b64(state), "schema": schema, "etag": etag }),
        )
        .await
    }

    /// 本文から状態を出して、その epoch を返す
    pub async fn open(&self, state: &[u8]) -> String {
        let etag = self.collab().await["file"]["etag"]
            .as_str()
            .unwrap()
            .to_string();
        let res = self.init(state, 1, &etag).await;
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        body["epoch"].as_str().unwrap().to_string()
    }

    pub async fn update(&self, epoch: &str, schema: i32, update: &[u8]) -> Response {
        self.post(
            "/collab/updates",
            json!({ "epoch": epoch, "schema": schema, "update": b64(update) }),
        )
        .await
    }

    /// 要求 ID とセッションの ID を付けて更新を送る
    pub async fn update_with(
        &self,
        epoch: &str,
        update: &[u8],
        request_id: Uuid,
        client_id: Uuid,
    ) -> Response {
        self.post(
            "/collab/updates",
            json!({
                "epoch": epoch,
                "schema": 1,
                "update": b64(update),
                "request_id": request_id,
                "client_id": client_id,
            }),
        )
        .await
    }

    pub async fn update_with_ok(
        &self,
        epoch: &str,
        update: &[u8],
        request_id: Uuid,
        client_id: Uuid,
    ) -> i64 {
        let res = self.update_with(epoch, update, request_id, client_id).await;
        assert_eq!(res.status(), StatusCode::OK);
        res.json::<Value>().await.unwrap()["seq"].as_i64().unwrap()
    }

    pub async fn update_ok(&self, epoch: &str, update: &[u8]) -> i64 {
        let res = self.update(epoch, 1, update).await;
        assert_eq!(res.status(), StatusCode::OK);
        res.json::<Value>().await.unwrap()["seq"].as_i64().unwrap()
    }

    pub async fn flush(&self, epoch: &str, schema: i32, seq: i64, markdown: &str) -> Response {
        self.post(
            "/collab/flush",
            json!({ "epoch": epoch, "schema": schema, "seq": seq, "markdown": markdown }),
        )
        .await
    }

    pub async fn flush_ok(&self, epoch: &str, seq: i64, markdown: &str) -> Value {
        let res = self.flush(epoch, 1, seq, markdown).await;
        assert_eq!(res.status(), StatusCode::OK);
        res.json().await.unwrap()
    }

    pub async fn revisions(&self) -> Vec<Value> {
        let res = self.get("/revisions").await;
        assert_eq!(res.status(), StatusCode::OK);
        res.json::<Value>().await.unwrap()["revisions"]
            .as_array()
            .unwrap()
            .clone()
    }
}

pub(crate) struct Fixture {
    pub app: TestApp,
    pub owner: TestUser,
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub folder_id: Uuid,
    pub file_id: Uuid,
}

impl Fixture {
    pub async fn new(body: &str) -> Self {
        Self::with_app(TestApp::new().await, body).await
    }

    /// オーナー・テナント・プロジェクトとそのルートフォルダを作り、`spec.md` を置く
    pub async fn with_app(mut app: TestApp, body: &str) -> Self {
        let owner = app.insert_user(false, false).await;
        let tp = app.insert_tenant_project(owner.id).await;
        app.reset_session_client();
        app.login_session_no_content(&owner.email, &owner.password)
            .await;
        let folder_id = Uuid::new_v4();
        drive_folders::ActiveModel {
            id: Set(folder_id),
            name: Set(format!("folder-{folder_id}")),
            parent_id: Set(None),
            tenant_id: Set(tp.tenant_id),
            project_id: Set(Some(tp.project_id)),
            created_by: Set(owner.id),
            created_at: Set(Utc::now().into()),
        }
        .insert(&app.state.db)
        .await
        .expect("insert folder");
        let file_id = file_id_of(
            &upload_drive_file(
                &app,
                tp.tenant_id,
                Some(folder_id),
                "spec.md",
                "text/markdown",
                body.as_bytes(),
            )
            .await,
        );
        Self {
            app,
            owner,
            tenant_id: tp.tenant_id,
            project_id: tp.project_id,
            folder_id,
            file_id,
        }
    }

    pub fn client(&self, token: Option<String>) -> Client {
        self.client_for(token, self.tenant_id, self.file_id)
    }

    pub fn client_for(&self, token: Option<String>, tenant_id: Uuid, file_id: Uuid) -> Client {
        Client {
            http: reqwest::Client::new(),
            base: self.app.base_url().to_string(),
            token,
            file: format!("/v1/tenants/{tenant_id}/drive/files/{file_id}"),
            collab_user: None,
        }
    }

    pub async fn pat(&self, user: Uuid, scopes: &[Scope]) -> Client {
        let token = self
            .app
            .insert_pat(user, self.tenant_id, scopes.to_vec(), None)
            .await;
        self.client(Some(token))
    }

    pub async fn owner(&self) -> Client {
        self.pat(self.owner.id, &RW).await
    }

    /// プロジェクトに入れる（書き込める）利用者
    pub async fn member(&self) -> (TestUser, Client) {
        let user = self.app.insert_user(false, false).await;
        crate::common::ensure_tenant_member_for_project(
            &self.app.state.db,
            self.project_id,
            user.id,
        )
        .await;
        let client = self.pat(user.id, &RW).await;
        (user, client)
    }

    pub async fn cleanup(self, others: &[&TestUser]) {
        for user in others {
            self.app.cleanup_user(user.id).await;
        }
        self.app.cleanup_user(self.owner.id).await;
    }
}

/// 次の `name` のイベントの data を読む。キープアライブと他のイベントは読み飛ばす
pub(crate) async fn next_event(stream: &mut Response, buf: &mut String, name: &str) -> Value {
    tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            while let Some(end) = buf.find("\n\n") {
                let frame: String = buf.drain(..end + 2).collect();
                let mut event = None;
                let mut data = None;
                for line in frame.lines() {
                    if let Some(v) = line.strip_prefix("event: ") {
                        event = Some(v.to_string());
                    } else if let Some(v) = line.strip_prefix("data: ") {
                        data = Some(v.to_string());
                    }
                }
                if event.as_deref() == Some(name) {
                    return serde_json::from_str(&data.unwrap()).unwrap();
                }
            }
            let chunk = stream
                .chunk()
                .await
                .expect("read stream")
                .expect("stream ended before an event");
            buf.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no `{name}` event within {EVENT_TIMEOUT:?}"))
}

async fn connect(client: &Client) -> Response {
    let res = client.get("/collab/events").await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()["content-type"].to_str().unwrap(),
        "text/event-stream"
    );
    res
}

async fn update_rows(app: &TestApp, file_id: Uuid) -> u64 {
    drive_file_collab_updates::Entity::find()
        .filter(drive_file_collab_updates::Column::FileId.eq(file_id))
        .count(&app.state.db)
        .await
        .unwrap()
}

// ---- 機能の中心 ----

/// 2 人が別々に送った更新が状態に両方入り、flush した Markdown が本文になる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn two_editors_merge_and_flush_writes_markdown() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;

    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let ua = paragraph_update(&base, 2, "from A");
    let ub = paragraph_update(&base, 3, "from B");
    assert_eq!(a.update_ok(&epoch, &ua).await, 1);
    assert_eq!(b.update_ok(&epoch, &ub).await, 2);

    let flushed = b.flush_ok(&epoch, 2, "base\n\nfrom A\n\nfrom B\n").await;
    assert_eq!(flushed["flushed_seq"], 2);
    assert_eq!(a.content().await, "base\n\nfrom A\n\nfrom B\n");

    let collab = a.collab().await["collab"].clone();
    assert_eq!(collab["seq"], 2);
    assert_eq!(collab["flushed_seq"], 2);
    let state = STANDARD.decode(collab["state"].as_str().unwrap()).unwrap();
    let xml = xml_of(&[&state]);
    assert_eq!(xml, xml_of(&[&base, &ua, &ub]));
    assert!(xml.contains("from A") && xml.contains("from B"), "{xml}");

    fx.cleanup(&[&user_b]).await;
}

/// 最初の状態は先着の 1 つ。古い ETag の初期化は 409。
#[tokio::test]
#[serial_test::serial(drive)]
async fn first_initial_state_wins() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let first = full_state(&base_doc());
    let epoch = a.open(&first).await;

    // 後から別の状態を出すと、先の epoch と状態が返る
    let other = paragraph_update(&[0, 0], 9, "other");
    let etag = a.collab().await["file"]["etag"]
        .as_str()
        .unwrap()
        .to_string();
    let res = a.init(&other, 1, &etag).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["epoch"], epoch);
    let state = STANDARD.decode(body["state"].as_str().unwrap()).unwrap();
    assert_eq!(xml_of(&[&state]), xml_of(&[&first]));

    // 状態が無いときの古い ETag は 409（外部の更新で状態を消してから試す）
    assert_eq!(a.put_content("changed\n").await.status(), StatusCode::OK);
    let res = a.init(&first, 1, &etag).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(a.collab().await["collab"].is_null());

    fx.cleanup(&[]).await;
}

/// 中継が弱めた ETag（`W/"..."`）でも初期化できる。違う本文の弱い ETag・`*`・空文字は 409。
#[tokio::test]
#[serial_test::serial(drive)]
async fn init_accepts_weak_etag() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let etag = a.collab().await["file"]["etag"]
        .as_str()
        .unwrap()
        .to_string();
    let state = full_state(&base_doc());

    // `*` と空文字（ヘッダーが消された古いフロント）は本文を確かめられないので通さない
    for bad in ["W/\"sha256:0\"", "*", ""] {
        let res = a.init(&state, 1, bad).await;
        assert_eq!(res.status(), StatusCode::CONFLICT, "{bad}");
    }
    assert!(a.collab().await["collab"].is_null());

    let res = a.init(&state, 1, &format!("W/{etag}")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(!a.collab().await["collab"].is_null());

    fx.cleanup(&[]).await;
}

/// 更新を重複・逆順で送っても同じ文書になる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn duplicate_and_reordered_updates_converge() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let ua = paragraph_update(&base, 2, "A");
    // B は A の更新を見てから足す（A に依る更新）
    let after_a = xml_doc_state(&[&base, &ua]);
    let ub = paragraph_update(&after_a, 3, "B");

    a.update_ok(&epoch, &ub).await;
    a.update_ok(&epoch, &ua).await;
    a.update_ok(&epoch, &ub).await;
    let state = STANDARD
        .decode(a.collab().await["collab"]["state"].as_str().unwrap())
        .unwrap();
    assert_eq!(xml_of(&[&state]), xml_of(&[&base, &ua, &ub]));

    // 畳んだ後も同じ
    let res = a.flush(&epoch, 1, 3, "base\n\nA\n\nB\n").await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 0);
    let state = STANDARD
        .decode(a.collab().await["collab"]["state"].as_str().unwrap())
        .unwrap();
    assert_eq!(xml_of(&[&state]), xml_of(&[&base, &ua, &ub]));

    fx.cleanup(&[]).await;
}

fn xml_doc_state(updates: &[&[u8]]) -> Vec<u8> {
    let doc = Doc::new();
    {
        let mut txn = doc.transact_mut();
        for update in updates {
            txn.apply_update(Update::decode_v1(update).unwrap())
                .unwrap();
        }
    }
    full_state(&doc)
}

/// y-tiptap（yjs）が作った状態と更新を畳んだ結果が、yjs だけで合成したものと同じ文書になる。
///
/// 固定値は apps/frontend で次のように作った（yjs 13.6.33・@tiptap/y-tiptap 3.3.1）。
/// `prosemirrorJSONToYDoc(schema, {type:'doc',content:[{type:'paragraph',content:[{type:'text',text:'base'}]}]}, 'default')`
/// を `Y.encodeStateAsUpdate` したものが `STATE`。それを当てた 2 つの `Y.Doc`（clientID 101・102）で
/// 段落を 1 つずつ足した差分が `UPDATE_A`・`UPDATE_B`。3 つを当てた文書の `toString()` が `EXPECTED`。
#[tokio::test]
#[serial_test::serial(drive)]
async fn ytiptap_state_and_updates_fold_like_yjs() {
    const STATE: &str = include_str!("fixtures/ytiptap_state.b64");
    const UPDATE_A: &str = include_str!("fixtures/ytiptap_update_a.b64");
    const UPDATE_B: &str = include_str!("fixtures/ytiptap_update_b.b64");
    const EXPECTED: &str = include_str!("fixtures/ytiptap_expected.xml");

    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let state = STANDARD.decode(STATE.trim()).unwrap();
    let epoch = a.open(&state).await;
    // 逆順・重複つきで送る
    for update in [UPDATE_B, UPDATE_A, UPDATE_B] {
        let res = a
            .post(
                "/collab/updates",
                json!({ "epoch": epoch, "schema": 1, "update": update.trim() }),
            )
            .await;
        assert_eq!(res.status(), StatusCode::OK);
    }
    let res = a.flush(&epoch, 1, 3, "base\n").await;
    assert_eq!(res.status(), StatusCode::OK);
    let folded = STANDARD
        .decode(a.collab().await["collab"]["state"].as_str().unwrap())
        .unwrap();
    assert_eq!(xml_of(&[&folded]), EXPECTED.trim());

    fx.cleanup(&[]).await;
}

// ---- SSE ----

/// `update`（seq つき）・`awareness`・外部の更新での `reset` が届く。
#[tokio::test]
#[serial_test::serial(drive)]
async fn events_stream_updates_awareness_and_reset() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;

    let mut stream = connect(&b).await;
    let mut buf = String::new();
    let ua = paragraph_update(&base, 2, "A");
    a.update_ok(&epoch, &ua).await;
    let event = next_event(&mut stream, &mut buf, "update").await;
    assert_eq!(event["epoch"], epoch.as_str());
    assert_eq!(event["seq"], 1);
    assert_eq!(event["data"], b64(&ua));

    let res = a
        .post("/collab/awareness", json!({ "update": b64(b"cursor") }))
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let event = next_event(&mut stream, &mut buf, "awareness").await;
    assert_eq!(event["data"], b64(b"cursor"));

    assert_eq!(a.put_content("external\n").await.status(), StatusCode::OK);
    let event = next_event(&mut stream, &mut buf, "reset").await;
    assert_eq!(event["kind"], "reset");

    fx.cleanup(&[&user_b]).await;
}

/// つないだらすぐに最初のバイトを流す。キープアライブ（5 秒）まで何も流れないと、
/// 最初のバイトまで応答を溜める中継の先でブラウザの接続が開かない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn events_send_first_bytes_immediately() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let mut stream = connect(&a).await;
    let chunk = tokio::time::timeout(Duration::from_secs(1), stream.chunk())
        .await
        .expect("first bytes within 1s")
        .expect("read stream")
        .expect("stream ended");
    assert!(std::str::from_utf8(&chunk).unwrap().starts_with(':'));

    fx.cleanup(&[]).await;
}

/// 接続中にメンバーから外すと、次の認可のやり直しで流れが閉じる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn events_close_when_access_is_revoked() {
    let app = TestApp::new_with_drive_config(|config| {
        config.collab_reauth_interval = Duration::from_millis(500);
    })
    .await;
    let fx = Fixture::with_app(app, "base\n").await;
    let (user_b, b) = fx.member().await;
    let mut stream = connect(&b).await;

    tenant_members::Entity::delete_many()
        .filter(tenant_members::Column::UserId.eq(user_b.id))
        .exec(&fx.app.state.db)
        .await
        .unwrap();
    let ended = tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            match stream.chunk().await {
                Ok(Some(_)) => continue,
                _ => return,
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "SSE should close after access is revoked");

    fx.cleanup(&[&user_b]).await;
}

// ---- 外部の更新・flush の順 ----

/// 外部の `PUT /content` の後、古い epoch の更新と flush は 409 で、本文は外部のまま。
#[tokio::test]
#[serial_test::serial(drive)]
async fn external_update_discards_collab_state() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let seq = a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;

    assert_eq!(a.put_content("external\n").await.status(), StatusCode::OK);
    assert!(a.collab().await["collab"].is_null());
    let res = a.update(&epoch, 1, &paragraph_update(&base, 3, "B")).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let res = a.flush(&epoch, 1, seq, "base\n\nA\n").await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(a.content().await, "external\n");

    fx.cleanup(&[]).await;
}

/// 古い seq の flush は本文を戻さない。受け付けた seq より先の flush は 400。
/// 同じ Markdown の flush はファイルを書き換えない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn flush_is_ordered_and_skips_unchanged_markdown() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;
    a.update_ok(&epoch, &paragraph_update(&base, 3, "B")).await;

    a.flush_ok(&epoch, 2, "new\n").await;
    let stale = a.flush_ok(&epoch, 1, "old\n").await;
    assert_eq!(stale["flushed_seq"], 2);
    assert_eq!(a.content().await, "new\n");

    let res = a.flush(&epoch, 1, 3, "ahead\n").await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    // 同じ Markdown: etag も updated_at も変わらない
    a.update_ok(&epoch, &paragraph_update(&base, 4, "C")).await;
    let before = a.collab().await["file"].clone();
    let same = a.flush_ok(&epoch, 3, "new\n").await;
    assert_eq!(same["flushed_seq"], 3);
    assert_eq!(same["file"]["etag"], before["etag"]);
    assert_eq!(same["file"]["updated_at"], before["updated_at"]);

    fx.cleanup(&[]).await;
}

/// 状態を出しただけ（開いただけ）では、本文も版も変わらない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn opening_does_not_write_file_or_revisions() {
    let fx = Fixture::new("* item\n").await;
    let a = fx.owner().await;
    let before = a.collab().await["file"].clone();
    a.open(&full_state(&base_doc())).await;
    let after = a.collab().await;
    assert_eq!(after["file"]["etag"], before["etag"]);
    assert_eq!(after["file"]["updated_at"], before["updated_at"]);
    assert_eq!(a.content().await, "* item\n");
    assert!(a.revisions().await.is_empty());

    fx.cleanup(&[]).await;
}

/// 行より低い版の初期化・更新・flush は 409。高い版の更新で行の版が上がる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn schema_version_rejects_older_editors() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let etag = a.collab().await["file"]["etag"]
        .as_str()
        .unwrap()
        .to_string();
    let res = a.init(&base, 2, &etag).await;
    assert_eq!(res.status(), StatusCode::OK);
    let epoch = res.json::<Value>().await.unwrap()["epoch"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(a.init(&base, 1, &etag).await.status(), StatusCode::CONFLICT);
    let ua = paragraph_update(&base, 2, "A");
    assert_eq!(
        a.update(&epoch, 1, &ua).await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(a.update(&epoch, 2, &ua).await.status(), StatusCode::OK);
    assert_eq!(
        a.flush(&epoch, 1, 1, "x\n").await.status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        a.update(&epoch, 3, &paragraph_update(&base, 3, "B"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(a.collab().await["collab"]["schema"], 3);
    assert_eq!(
        a.update(&epoch, 2, &paragraph_update(&base, 4, "C"))
            .await
            .status(),
        StatusCode::CONFLICT
    );

    fx.cleanup(&[]).await;
}

// ---- 認可 ----

/// 未ログイン 401・非メンバー 403・他テナント 404・`write:drive` の無い PAT 403。
/// 書き込める人は 200。共有を受けただけの人は共同編集の入口がどれも 403 で、本文と履歴は読める。
#[tokio::test]
#[serial_test::serial(drive)]
async fn collab_requires_write_access() {
    let fx = Fixture::new("base\n").await;
    let base = full_state(&base_doc());
    let owner = fx.owner().await;
    let epoch = owner.open(&base).await;
    let (member_user, member) = fx.member().await;

    let anonymous = fx.client(None);
    assert_eq!(
        anonymous.get("/collab").await.status(),
        StatusCode::UNAUTHORIZED
    );

    // 他テナント: 自分のテナントのパスでは見つからない
    let other = fx.app.insert_tenant_project(fx.owner.id).await;
    let token = fx
        .app
        .insert_pat_in_tenants(
            fx.owner.id,
            &[fx.tenant_id, other.tenant_id],
            RW.to_vec(),
            None,
        )
        .await;
    let cross = fx.client_for(Some(token), other.tenant_id, fx.file_id);
    assert_eq!(cross.get("/collab").await.status(), StatusCode::NOT_FOUND);

    let read_only_pat = fx.pat(fx.owner.id, &[Scope::ReadDrive]).await;
    assert_eq!(
        read_only_pat.get("/collab").await.status(),
        StatusCode::FORBIDDEN
    );

    // 非メンバー: プロジェクトを閉じ、テナントのメンバーだけにする
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(fx.project_id),
        user_id: Set(member_user.id),
        role: Set(project_members::ProjectRole::Member),
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();
    crate::common::stop_inheriting(&fx.app.state.db, fx.project_id).await;
    let outsider_user = fx.app.insert_user(false, false).await;
    crate::common::ensure_tenant_member_for_project(
        &fx.app.state.db,
        fx.project_id,
        outsider_user.id,
    )
    .await;
    let outsider = fx.pat(outsider_user.id, &RW).await;
    assert_eq!(
        outsider.get("/collab").await.status(),
        StatusCode::FORBIDDEN
    );
    // 対照: 入れる人は 200
    assert_eq!(member.get("/collab").await.status(), StatusCode::OK);

    // 共有を受けただけの人（読むだけ）
    drive_folder_shares::ActiveModel {
        id: Set(Uuid::new_v4()),
        folder_id: Set(fx.folder_id),
        shared_with_user_id: Set(Some(outsider_user.id)),
        share_token: Set(None),
        permission: Set(drive_folder_shares::SharePermission::Viewer),
        created_by: Set(fx.owner.id),
        expires_at: Set(None),
        created_at: Set(Utc::now().into()),
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();
    let ua = paragraph_update(&base, 2, "A");
    let statuses = [
        outsider.get("/collab").await.status(),
        outsider.init(&base, 1, "\"x\"").await.status(),
        outsider.update(&epoch, 1, &ua).await.status(),
        outsider
            .post("/collab/awareness", json!({ "update": b64(b"x") }))
            .await
            .status(),
        outsider.flush(&epoch, 1, 0, "x\n").await.status(),
        outsider.get("/collab/events").await.status(),
    ];
    assert_eq!(statuses, [StatusCode::FORBIDDEN; 6]);
    assert_eq!(outsider.content().await, "base\n");
    assert_eq!(outsider.get("/revisions").await.status(), StatusCode::OK);

    fx.cleanup(&[&member_user, &outsider_user]).await;
}

/// 共同編集の 5 つの入口を呼び、状態と `message` を返す
async fn collab_calls(client: &Client, epoch: &str, base: &[u8]) -> Vec<(StatusCode, String)> {
    let update = paragraph_update(base, 9, "from another account");
    let responses = [
        client.get("/collab").await,
        client.init(base, 1, "\"x\"").await,
        client.update(epoch, 1, &update).await,
        client
            .post("/collab/awareness", json!({ "update": b64(b"x") }))
            .await,
        client.flush(epoch, 1, 1, "another account\n").await,
    ];
    let mut out = Vec::new();
    for res in responses {
        let status = res.status();
        let body: Value = res.json().await.unwrap_or(Value::Null);
        out.push((status, body["message"].as_str().unwrap_or("").to_string()));
    }
    out
}

fn mismatch() -> (StatusCode, String) {
    (StatusCode::FORBIDDEN, "collab-user-mismatch".to_string())
}

/// サインインし直して利用者が替わった後に、前の利用者のセッションの要求が届いても受けない。
/// どちらも書ける文書でも、更新・flush・最初の状態・awareness が別人の編集として入らない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn collab_request_as_another_user_is_rejected() {
    let fx = Fixture::new("base\n").await;
    let base = full_state(&base_doc());
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;
    let epoch = a.open(&base).await;
    assert_eq!(
        a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await,
        1
    );

    // A のセッションの要求が B の認証で届く
    let stale = b.claiming(fx.owner.id);
    assert_eq!(
        collab_calls(&stale, &epoch, &base).await,
        vec![mismatch(); 5]
    );
    // UUID として読めない値も通さない
    assert_eq!(
        collab_calls(&b.claiming("me"), &epoch, &base).await,
        vec![mismatch(); 5]
    );
    let collab = a.collab().await["collab"].clone();
    assert_eq!(collab["seq"], 1);
    assert_eq!(collab["flushed_seq"], 0);
    assert_eq!(a.content().await, "base\n");
    let editors = serde_json::to_string(&a.revisions().await).unwrap();
    assert!(!editors.contains(&user_b.id.to_string()), "{editors}");

    // 対照: 自分の ID を付けた要求と、ヘッダーの無い要求（トークン・古いフロントエンド）は通る
    let own = b.claiming(user_b.id);
    assert_eq!(own.get("/collab").await.status(), StatusCode::OK);
    assert_eq!(
        own.update_ok(&epoch, &paragraph_update(&base, 3, "B"))
            .await,
        2
    );
    assert_eq!(
        own.post("/collab/awareness", json!({ "update": b64(b"x") }))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        own.flush_ok(&epoch, 2, "base\n\nA\n\nB\n").await["flushed_seq"],
        2
    );
    assert_eq!(
        b.update_ok(&epoch, &paragraph_update(&base, 4, "B2")).await,
        3
    );

    fx.cleanup(&[&user_b]).await;
}

/// 利用者の照合はファイルの認可より先。替わった先の利用者がその文書を書けなくても、
/// 権限の喪失（`forbidden`）と同じ応答にしない（フロントエンドが送信待ちを捨てないため）。
#[tokio::test]
#[serial_test::serial(drive)]
async fn collab_user_mismatch_precedes_file_authorization() {
    let fx = Fixture::new("base\n").await;
    let base = full_state(&base_doc());
    let epoch = fx.owner().await.open(&base).await;

    // プロジェクトを閉じ、テナントのメンバーなだけの人にする
    let (outsider_user, outsider) = fx.member().await;
    crate::common::stop_inheriting(&fx.app.state.db, fx.project_id).await;

    assert_eq!(
        collab_calls(&outsider.claiming(fx.owner.id), &epoch, &base).await,
        vec![mismatch(); 5]
    );
    // 対照: ヘッダーが無ければ、今までどおり認可で断る
    assert_eq!(
        collab_calls(&outsider, &epoch, &base).await,
        vec![(StatusCode::FORBIDDEN, "forbidden".to_string()); 5]
    );

    fx.cleanup(&[&outsider_user]).await;
}

/// 更新の保存を待っているあいだにファイルが入れないプロジェクトへ移ったら、更新は拒む。
/// 入口の認可だけだと、古い認可のまま状態（本文の定義元）へ入り、移動先の人の flush で本文に出る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn update_re_authorizes_after_waiting_for_the_file_row() {
    let fx = Fixture::new("base\n").await;
    let base = full_state(&base_doc());
    let epoch = fx.owner().await.open(&base).await;
    let (member_user, member) = fx.member().await;
    // 対照: 移していなければ送れる
    member
        .update_ok(&epoch, &paragraph_update(&base, 2, "A"))
        .await;

    // 移動先は、別の人だけが入る閉じたプロジェクト
    let project_b = crate::common::insert_extra_project(&fx.app, fx.tenant_id).await;
    let stranger = fx.app.insert_user(false, false).await;
    project_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_b),
        user_id: Set(stranger.id),
        role: Set(project_members::ProjectRole::Member),
    }
    .insert(&fx.app.state.db)
    .await
    .unwrap();
    crate::common::stop_inheriting(&fx.app.state.db, project_b).await;

    let blocker = fx.app.state.db.begin().await.unwrap();
    crate::common::execute_sql(
        &blocker,
        "SELECT id FROM drive_files WHERE id = $1 FOR UPDATE",
        vec![fx.file_id.into()],
    )
    .await;
    let waiting = Client {
        http: member.http.clone(),
        base: member.base.clone(),
        token: member.token.clone(),
        file: member.file.clone(),
        collab_user: None,
    };
    let update = paragraph_update(&base, 3, "B");
    let pending = tokio::spawn({
        let epoch = epoch.clone();
        async move { waiting.update(&epoch, 1, &update).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !pending.is_finished(),
        "ファイル行のロックを待たずに更新が通っている"
    );

    crate::common::execute_sql(
        &blocker,
        "UPDATE drive_files SET project_id = $1 WHERE id = $2",
        vec![project_b.into(), fx.file_id.into()],
    )
    .await;
    blocker.commit().await.unwrap();

    let res = tokio::time::timeout(EVENT_TIMEOUT, pending)
        .await
        .expect("ロックが解けたら終わる")
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 1);

    fx.cleanup(&[&member_user, &stranger]).await;
}

/// 編集できない MIME は 400。
#[tokio::test]
#[serial_test::serial(drive)]
async fn collab_rejects_non_text_files() {
    let fx = Fixture::new("base\n").await;
    let png = file_id_of(
        &upload_drive_file(
            &fx.app,
            fx.tenant_id,
            Some(fx.folder_id),
            "a.png",
            "image/png",
            b"\x89PNG\r\n\x1a\n",
        )
        .await,
    );
    let token = fx
        .app
        .insert_pat(fx.owner.id, fx.tenant_id, RW.to_vec(), None)
        .await;
    let client = fx.client_for(Some(token), fx.tenant_id, png);
    assert_eq!(
        client.get("/collab").await.status(),
        StatusCode::BAD_REQUEST
    );

    fx.cleanup(&[]).await;
}

// ---- 上限・壊れた入力 ----

/// 上限は境界を越える値で 413、ちょうどは通る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn limits_reject_oversized_payloads() {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;

    // 状態の合計（8 MiB）: ちょうどは通り、そこへ何を足しても 413
    let etag = a.collab().await["file"]["etag"]
        .as_str()
        .unwrap()
        .to_string();
    let res = a.init(&update_of_size(8 * MIB + 1), 1, &etag).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let epoch = a.open(&update_of_size(8 * MIB)).await;
    let res = a.update(&epoch, 1, &update_of_size(100)).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 0);

    // 状態を小さく作り直す
    assert_eq!(a.put_content("base\n").await.status(), StatusCode::OK);
    let epoch = a.open(&full_state(&base_doc())).await;

    // 1 回の更新（512 KiB）
    let res = a.update(&epoch, 1, &update_of_size(512 * KIB + 1)).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["message"], "content-too-large");
    let seq = a.update_ok(&epoch, &update_of_size(512 * KIB)).await;

    // flush の Markdown（1 MiB）。クォータの超過と分けられる message を返す
    let res = a.flush(&epoch, 1, seq, &"a".repeat(MIB + 1)).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["message"], "document-too-large");
    a.flush_ok(&epoch, seq, &"a".repeat(MIB)).await;

    // awareness（16 KiB）
    let res = a
        .post(
            "/collab/awareness",
            json!({ "update": b64(&vec![1; 16 * KIB + 1]) }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let res = a
        .post(
            "/collab/awareness",
            json!({ "update": b64(&vec![1; 16 * KIB]) }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);

    // 共同編集できる本文（1 MiB）: 越えたファイルは初期化できない
    assert_eq!(
        a.put_content(&"b".repeat(MIB + 1)).await.status(),
        StatusCode::OK
    );
    let etag = a.collab().await["file"]["etag"]
        .as_str()
        .unwrap()
        .to_string();
    let res = a.init(&full_state(&base_doc()), 1, &etag).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        a.put_content(&"b".repeat(MIB)).await.status(),
        StatusCode::OK
    );
    a.open(&full_state(&base_doc())).await;

    fx.cleanup(&[]).await;
}

/// 壊れた base64・壊れた更新は 400 で、行が増えない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn broken_payloads_are_rejected() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let etag = a.collab().await["file"]["etag"]
        .as_str()
        .unwrap()
        .to_string();
    let res = a
        .post(
            "/collab",
            json!({ "state": "not base64!", "schema": 1, "etag": etag }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let res = a.init(&[0xff, 0xff, 0xff], 1, &etag).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(a.collab().await["collab"].is_null());

    let epoch = a.open(&full_state(&base_doc())).await;
    let res = a
        .post(
            "/collab/updates",
            json!({ "epoch": epoch, "schema": 1, "update": "%%%" }),
        )
        .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let res = a.update(&epoch, 1, &[0xff, 0xff, 0xff]).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 0);
    assert_eq!(a.collab().await["collab"]["seq"], 0);

    fx.cleanup(&[]).await;
}

/// クォータを越える flush は 413 で、その後の小さい Markdown の flush は通る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn flush_over_quota_is_rejected_then_recovers() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let seq = a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;

    let tenant = tenants::Entity::find_by_id(fx.tenant_id)
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut active: tenants::ActiveModel = tenant.into();
    active.drive_quota_bytes = Set(Some(64));
    active.update(&fx.app.state.db).await.unwrap();

    let res = a.flush(&epoch, 1, seq, &"x".repeat(1000)).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["message"], "content-too-large");
    assert_eq!(a.content().await, "base\n");
    a.flush_ok(&epoch, seq, "base\n\nA\n").await;
    assert_eq!(a.content().await, "base\n\nA\n");

    fx.cleanup(&[]).await;
}

/// ファイルを消すと共同編集の行も消える。
#[tokio::test]
#[serial_test::serial(drive)]
async fn deleting_file_removes_collab_rows() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    a.update_ok(&epoch, &paragraph_update(&base, 2, "A")).await;

    let res = a
        .http
        .delete(format!("{}{}", a.base, a.file))
        .bearer_auth(a.token.as_deref().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert!(
        drive_file_collab::Entity::find_by_id(fx.file_id)
            .one(&fx.app.state.db)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 0);
    assert_eq!(a.get("/collab").await.status(), StatusCode::NOT_FOUND);

    fx.cleanup(&[]).await;
}

// ---- 更新の畳み（大きな文書・flush しない口・上限より前に溜まった行） ----

/// 更新を順に当てた文書の状態ベクトル
fn state_vector_of(updates: &[&[u8]]) -> StateVector {
    let doc = Doc::new();
    {
        let mut txn = doc.transact_mut();
        for update in updates {
            txn.apply_update(Update::decode_v1(update).unwrap())
                .unwrap();
        }
    }
    doc.transact().state_vector()
}

async fn collab_state(client: &Client) -> (Vec<u8>, Value) {
    let collab = client.collab().await["collab"].clone();
    let state = STANDARD.decode(collab["state"].as_str().unwrap()).unwrap();
    (state, collab)
}

/// 1 MiB を超えるまで書き足しても、flush せずに更新は畳まれ、畳まない行は上限に収まる。
/// 畳んだ後の状態は、全ての更新をそのまま当てた文書と同じ。
/// 1 MiB を超える Markdown の flush は 413 でも、その前に状態を畳む。
#[tokio::test]
#[serial_test::serial(drive)]
async fn large_document_is_compacted_without_flush_and_keeps_its_content() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let limit = service::drive_collab::MAX_PENDING_UPDATES;

    let text = "あ".repeat(700);
    let mut updates = vec![base.clone()];
    let mut seq = 0;
    for client in 0..600u64 {
        let update = paragraph_update(&base, 1000 + client, &format!("{client} {text}"));
        seq = a.update_ok(&epoch, &update).await;
        updates.push(update);
        // 状態の取得が読む行も、この数までになる
        let rows = update_rows(&fx.app, fx.file_id).await;
        assert!(rows <= limit, "{client} 件目で畳まない行が {rows} 件");
    }
    let total: usize = updates.iter().map(Vec::len).sum();
    assert!(total > 1 << 20, "書き足した更新は 1 MiB を超える: {total}");

    let all: Vec<&[u8]> = updates.iter().map(Vec::as_slice).collect();
    let expected_xml = xml_of(&all);
    let expected_sv = state_vector_of(&all);
    let (state, collab) = collab_state(&a).await;
    assert_eq!(collab["seq"], 600);
    assert_eq!(xml_of(&[&state]), expected_xml, "畳んでも中身は変わらない");
    assert_eq!(
        state_vector_of(&[&state]),
        expected_sv,
        "状態ベクトルも同じ"
    );

    // 本文に書き出せない大きさの flush でも、状態は畳む
    assert!(
        update_rows(&fx.app, fx.file_id).await > 0,
        "対照: flush の前は畳んでいない行がある"
    );
    let big = "x".repeat((1 << 20) + 1);
    let res = a.flush(&epoch, 1, seq, &big).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        update_rows(&fx.app, fx.file_id).await,
        0,
        "413 の flush の前に畳む"
    );
    let (state, _) = collab_state(&a).await;
    assert_eq!(xml_of(&[&state]), expected_xml);
    assert_eq!(state_vector_of(&[&state]), expected_sv);

    fx.cleanup(&[]).await;
}

/// 上限を設ける前に溜まった行は、状態の取得で畳まれ、中身は変わらない。
#[tokio::test]
#[serial_test::serial(drive)]
async fn updates_piled_up_before_the_limit_are_compacted_on_read() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let file_id = fx.file_id;

    // 上限を設ける前の形: 畳まれない行が上限を超えて並ぶ
    let mut updates = vec![base.clone()];
    let mut pending = 0i64;
    for seq in 1..=600i64 {
        let update = paragraph_update(&base, 5000 + seq as u64, &format!("old {seq}"));
        pending += update.len() as i64;
        drive_file_collab_updates::ActiveModel {
            file_id: Set(file_id),
            seq: Set(seq),
            update: Set(update.clone()),
        }
        .insert(&fx.app.state.db)
        .await
        .unwrap();
        updates.push(update);
    }
    let row = drive_file_collab::Entity::find_by_id(file_id)
        .one(&fx.app.state.db)
        .await
        .unwrap()
        .unwrap();
    let mut active: drive_file_collab::ActiveModel = row.into();
    active.seq = Set(600);
    active.pending_bytes = Set(pending);
    active.update(&fx.app.state.db).await.unwrap();
    assert_eq!(update_rows(&fx.app, file_id).await, 600);

    let all: Vec<&[u8]> = updates.iter().map(Vec::as_slice).collect();
    let (state, collab) = collab_state(&a).await;
    assert_eq!(collab["seq"], 600);
    assert_eq!(update_rows(&fx.app, file_id).await, 0, "取得の前に畳む");
    assert_eq!(xml_of(&[&state]), xml_of(&all));
    assert_eq!(state_vector_of(&[&state]), state_vector_of(&all));

    // 畳んだ後も、同じ世代のまま続けて更新できる
    let next = paragraph_update(&state, 9000, "after");
    assert_eq!(a.update_ok(&epoch, &next).await, 601);

    fx.cleanup(&[]).await;
}

// ---- 要求 ID による冪等（TASK-886） ----

/// 受理済みの更新を同じ要求 ID で送り直すと、状態の上限に近くても、預からずに最初の seq を返す。
/// 別の要求 ID の同じ大きさの更新は、上限に触れて 413 になる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn resent_request_returns_the_first_seq_near_the_state_limit() {
    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let epoch = a.open(&update_of_size(8 * MIB - 300 * KIB)).await;
    let (request, client) = (Uuid::new_v4(), Uuid::new_v4());
    let ua = update_of_size_by(8, 200 * KIB);

    assert_eq!(a.update_with_ok(&epoch, &ua, request, client).await, 1);
    let res = a.update_with(&epoch, &ua, request, client).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.json::<Value>().await.unwrap()["seq"], 1);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 1);
    assert_eq!(a.collab().await["collab"]["seq"], 1);

    let other = update_of_size_by(9, 200 * KIB);
    let res = a.update_with(&epoch, &other, Uuid::new_v4(), client).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(a.collab().await["collab"]["seq"], 1);

    fx.cleanup(&[]).await;
}

/// 畳んで更新の行が消えた後も、再送には最初の seq を返す。
#[tokio::test]
#[serial_test::serial(drive)]
async fn resent_request_survives_compaction() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let (request, client) = (Uuid::new_v4(), Uuid::new_v4());
    let ua = paragraph_update(&base, 2, "A");

    let seq = a.update_with_ok(&epoch, &ua, request, client).await;
    a.flush_ok(&epoch, seq, "base\n\nA\n").await;
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 0);

    assert_eq!(a.update_with_ok(&epoch, &ua, request, client).await, seq);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 0);
    assert_eq!(a.collab().await["collab"]["seq"], seq);

    fx.cleanup(&[]).await;
}

/// 記録に当たった再送も、同じ seq と本文で中継する。最初の受理がコミットの後・中継の前に
/// 打ち切られていても、受け手に届く。受け手は見た seq を当て直さないので、重なっても害は無い。
#[tokio::test]
#[serial_test::serial(drive)]
async fn resent_request_is_relayed_again() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let (user_b, b) = fx.member().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let (request, client) = (Uuid::new_v4(), Uuid::new_v4());
    let ua = paragraph_update(&base, 2, "A");
    let ub = paragraph_update(&base, 3, "B");

    let mut stream = connect(&b).await;
    let mut buf = String::new();
    assert_eq!(a.update_with_ok(&epoch, &ua, request, client).await, 1);
    assert_eq!(a.update_with_ok(&epoch, &ua, request, client).await, 1);
    assert_eq!(a.update_ok(&epoch, &ub).await, 2);

    for _ in 0..2 {
        let event = next_event(&mut stream, &mut buf, "update").await;
        assert_eq!(event["seq"], 1);
        assert_eq!(event["data"], b64(&ua));
    }
    let event = next_event(&mut stream, &mut buf, "update").await;
    assert_eq!(event["seq"], 2);
    assert_eq!(event["data"], b64(&ub));

    fx.cleanup(&[&user_b]).await;
}

/// 記録はクライアントごとに新しい 16 個を残す。17 個目で最初の記録だけが消え、別のクライアントの記録は残る。
#[tokio::test]
#[serial_test::serial(drive)]
async fn request_records_keep_the_newest_sixteen_per_client() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let ua = paragraph_update(&base, 2, "A");

    let (other_request, other_client) = (Uuid::new_v4(), Uuid::new_v4());
    let other_seq = a
        .update_with_ok(&epoch, &ua, other_request, other_client)
        .await;

    let client = Uuid::new_v4();
    let mut sent = Vec::new();
    for _ in 0..17 {
        let request = Uuid::new_v4();
        sent.push((
            request,
            a.update_with_ok(&epoch, &ua, request, client).await,
        ));
    }
    for (request, seq) in &sent[1..] {
        assert_eq!(a.update_with_ok(&epoch, &ua, *request, client).await, *seq);
    }
    let (first, first_seq) = sent[0];
    let again = a.update_with_ok(&epoch, &ua, first, client).await;
    assert_eq!(again, sent[16].1 + 1, "最初の記録は消えていて、預かり直す");
    assert_ne!(again, first_seq);
    assert_eq!(
        a.update_with_ok(&epoch, &ua, other_request, other_client)
            .await,
        other_seq
    );

    fx.cleanup(&[]).await;
}

/// 後から封をした要求が先に受理されても、応答を待っている要求の記録は消えない。
/// クライアントの送信待ちは 8 個までで、`leave()` は並べて送る。最後の B が先に届き（seq 1）、
/// 先に並ぶ 7 個が受理され、その応答の後に溜まった 7 個も受理されると、B より新しい記録は 14 個になる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn request_record_survives_reordered_arrival() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let ua = paragraph_update(&base, 2, "A");
    let client = Uuid::new_v4();

    let waiting = Uuid::new_v4();
    assert_eq!(a.update_with_ok(&epoch, &ua, waiting, client).await, 1);
    for _ in 0..14 {
        a.update_with_ok(&epoch, &ua, Uuid::new_v4(), client).await;
    }
    assert_eq!(a.update_with_ok(&epoch, &ua, waiting, client).await, 1);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 15);

    fx.cleanup(&[]).await;
}

/// 記録は epoch と寿命を共にする。古い epoch の再送は 409、新しい epoch では同じ要求 ID も預かる。
#[tokio::test]
#[serial_test::serial(drive)]
async fn request_records_die_with_the_epoch() {
    let fx = Fixture::new("base\n").await;
    let a = fx.owner().await;
    let base = full_state(&base_doc());
    let epoch = a.open(&base).await;
    let (request, client) = (Uuid::new_v4(), Uuid::new_v4());
    let ua = paragraph_update(&base, 2, "A");
    assert_eq!(a.update_with_ok(&epoch, &ua, request, client).await, 1);

    assert_eq!(a.put_content("base\n").await.status(), StatusCode::OK);
    let res = a.update_with(&epoch, &ua, request, client).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);

    let epoch = a.open(&base).await;
    assert_eq!(a.update_with_ok(&epoch, &ua, request, client).await, 1);
    assert_eq!(update_rows(&fx.app, fx.file_id).await, 1);

    fx.cleanup(&[]).await;
}
