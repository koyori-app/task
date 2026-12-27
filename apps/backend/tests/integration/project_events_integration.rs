use std::time::Duration;

use axum::http::StatusCode;
use reqwest::Response;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::{TestApp, TestTenantProject, TestUser, insert_extra_project, json_body};

// タスクの変更を購読者へ合図する `/events` の統合テスト。
// 規則は docs/dev/design/project-events.md。

const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
/// 「合図が来ない」を確かめる待ち時間。Redis の配信は同じ機械の中で数ミリ秒で済む。
const SILENCE: Duration = Duration::from_millis(500);

fn project_path(tp: &TestTenantProject) -> String {
    format!("/v1/tenants/{}/projects/{}", tp.tenant_id, tp.project_id)
}

/// 所有者としてログインした状態のアプリとプロジェクトを作る。
async fn setup() -> (TestApp, TestUser, TestTenantProject) {
    let mut app = TestApp::new().await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    (app, owner, tp)
}

async fn create_status(app: &TestApp, project_path: &str) -> Value {
    let response = app
        .post_json_with_session(
            &format!("{project_path}/statuses"),
            json!({ "name": "Backlog", "color": "#336699", "position": 0, "is_default": true }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    json_body(response).await
}

async fn create_task(app: &TestApp, project_path: &str, status: &Value) -> Uuid {
    let response = app
        .post_json_with_session(
            &format!("{project_path}/tasks"),
            json!({ "title": "t", "status_id": status["id"] }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    json_body(response).await["id"]
        .as_str()
        .expect("task id")
        .parse()
        .expect("task uuid")
}

async fn connect(app: &TestApp, project_path: &str) -> Response {
    let stream = app
        .get_with_session(&format!("{project_path}/events"))
        .await;
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(
        stream.headers()["content-type"].to_str().unwrap(),
        "text/event-stream"
    );
    stream
}

/// 次の合図を読み、その本文を返す。キープアライブのコメントは読み飛ばす。
async fn next_event(stream: &mut Response) -> String {
    tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            let chunk = stream
                .chunk()
                .await
                .expect("read stream")
                .expect("stream ended before an event");
            let text = String::from_utf8(chunk.to_vec()).expect("utf-8 event");
            if text.contains("event: tasks") {
                return text;
            }
        }
    })
    .await
    .expect("event did not arrive in time")
}

async fn assert_silent(stream: &mut Response) {
    if let Ok(chunk) = tokio::time::timeout(SILENCE, stream.chunk()).await {
        panic!("unexpected event: {chunk:?}");
    }
}

#[tokio::test]
async fn every_kind_of_task_change_notifies_without_task_contents() {
    let (app, owner, tp) = setup().await;
    let path = project_path(&tp);
    let status = create_status(&app, &path).await;
    let mut stream = connect(&app, &path).await;

    let response = app
        .post_json_with_session(
            &format!("{path}/tasks"),
            json!({ "title": "secret-title", "status_id": status["id"] }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let task_id = json_body(response).await["id"]
        .as_str()
        .expect("task id")
        .to_string();
    let event = next_event(&mut stream).await;
    assert_eq!(
        event,
        "event: tasks\ndata: {\"kind\":\"tasks_changed\"}\n\n"
    );

    let task_path = format!("{path}/tasks/{task_id}");
    let response = app
        .put_json_with_session(&task_path, json!({ "title": "renamed" }))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    next_event(&mut stream).await;

    let response = app
        .post_json_with_session(
            &format!("{task_path}/assignees"),
            json!({ "user_id": owner.id, "role": "assignee" }),
        )
        .await;
    assert!(response.status().is_success(), "{}", response.status());
    next_event(&mut stream).await;

    let response = app
        .post_json_with_session(
            &format!("{path}/tasks/bulk"),
            json!({ "task_ids": [task_id], "update": { "priority": "high" } }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    next_event(&mut stream).await;

    let response = app
        .post_json_with_session(&format!("{task_path}/archive"), json!({}))
        .await;
    assert!(response.status().is_success(), "{}", response.status());
    next_event(&mut stream).await;

    let response = app.delete_with_session(&task_path).await;
    assert!(response.status().is_success(), "{}", response.status());
    next_event(&mut stream).await;
}

#[tokio::test]
async fn reads_failures_and_other_projects_do_not_notify() {
    let (app, _owner, tp) = setup().await;
    let path = project_path(&tp);
    let status = create_status(&app, &path).await;
    let mut stream = connect(&app, &path).await;

    // 読み取り
    let response = app.get_with_session(&format!("{path}/tasks")).await;
    assert_eq!(response.status(), StatusCode::OK);
    // 失敗した更新
    let response = app
        .put_json_with_session(
            &format!("{path}/tasks/{}", Uuid::new_v4()),
            json!({ "title": "x" }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // 別プロジェクトの更新
    let other_id = insert_extra_project(&app, tp.tenant_id).await;
    let other_path = format!("/v1/tenants/{}/projects/{other_id}", tp.tenant_id);
    let other_status = create_status(&app, &other_path).await;
    create_task(&app, &other_path, &other_status).await;
    assert_silent(&mut stream).await;

    // 対照: 同じ接続が生きていて、このプロジェクトの更新なら届く
    create_task(&app, &path, &status).await;
    next_event(&mut stream).await;
}

#[tokio::test]
async fn non_member_is_rejected() {
    let (mut app, _owner, tp) = setup().await;
    let path = project_path(&tp);
    // 対照: 所有者は通る
    connect(&app, &path).await;

    let outsider = app.insert_user_default().await;
    let other = app.insert_tenant_project(outsider.id).await;
    app.reset_session_client();
    app.login_session_no_content(&outsider.email, &outsider.password)
        .await;
    let response = app.get_with_session(&format!("{path}/events")).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // 自分のテナントの URL に他テナントのプロジェクトを入れても通らない
    let response = app
        .get_with_session(&format!(
            "/v1/tenants/{}/projects/{}/events",
            other.tenant_id, tp.project_id
        ))
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // 未ログインは 401
    app.reset_session_client();
    let response = app.get_with_session(&format!("{path}/events")).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn server_shutdown_closes_the_stream() {
    let (app, _owner, tp) = setup().await;
    let mut stream = connect(&app, &project_path(&tp)).await;

    app.shutdown_tx.send(true).expect("send shutdown");

    let closed = tokio::time::timeout(EVENT_TIMEOUT, async {
        while stream.chunk().await.expect("read stream").is_some() {}
    })
    .await;
    assert!(closed.is_ok(), "stream stayed open after shutdown");
}

/// TASK-651: 要求が `X-Task-Mutation-Id` で名乗った UUID を合図の `mutation_id` に引き継ぐ。
/// UUID でない値は捨てて従来の形で送る（ヘッダーの無い要求も従来どおり）。
#[tokio::test]
async fn mutation_id_header_is_carried_into_the_event() {
    let (app, _owner, tp) = setup().await;
    let path = project_path(&tp);
    let status = create_status(&app, &path).await;
    let task_id = create_task(&app, &path, &status).await;
    let mut stream = connect(&app, &path).await;
    let task_path = format!("{}{path}/tasks/{task_id}", app.base_url());

    let mutation_id = Uuid::new_v4();
    let response = app
        .session_client()
        .put(&task_path)
        .header("X-Task-Mutation-Id", mutation_id.to_string())
        .json(&json!({ "title": "renamed" }))
        .send()
        .await
        .expect("put");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        next_event(&mut stream).await,
        format!(
            "event: tasks\ndata: {{\"kind\":\"tasks_changed\",\"mutation_id\":\"{mutation_id}\"}}\n\n"
        )
    );

    let response = app
        .session_client()
        .put(&task_path)
        .header("X-Task-Mutation-Id", "not-a-uuid")
        .json(&json!({ "title": "again" }))
        .send()
        .await
        .expect("put");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        next_event(&mut stream).await,
        "event: tasks\ndata: {\"kind\":\"tasks_changed\"}\n\n"
    );
}

// ---- SSE の同時接続の上限と、Redis の購読の共有（TASK-863） ----

/// 試験の DB 番号の Redis にいる pub/sub の接続の数（`CLIENT LIST TYPE pubsub` の `db=`）。
async fn pubsub_clients_in_test_db(app: &TestApp) -> usize {
    let db = app
        .state
        .settings
        .redis_url
        .rsplit('/')
        .next()
        .and_then(|tail| tail.parse::<u32>().ok())
        .unwrap_or(0);
    let mut conn = app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis acquire");
    let list: String = redis::cmd("CLIENT")
        .arg("LIST")
        .arg("TYPE")
        .arg("pubsub")
        .query_async(&mut conn)
        .await
        .expect("client list");
    let needle = format!(" db={db} ");
    list.lines().filter(|line| line.contains(&needle)).count()
}

/// 上限まで開けて、超えた新しい接続は 429。閉じると数が戻り、また開ける。
#[tokio::test]
async fn sse_connections_past_the_per_user_limit_are_refused_and_freed_on_close() {
    let mut app = TestApp::new_with_sse_limit(2).await;
    let owner = app.insert_user_default().await;
    let tp = app.insert_tenant_project(owner.id).await;
    app.login_session_no_content(&owner.email, &owner.password)
        .await;
    let path = project_path(&tp);
    let events = format!("{path}/events");

    let first = connect(&app, &path).await;
    let second = connect(&app, &path).await;
    assert_eq!(app.state.sse_limiter.active(owner.id), 2);
    let refused = app.get_with_session(&events).await;
    assert_eq!(
        refused.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "上限を超えた新しい接続は断る"
    );
    assert_eq!(
        app.state.sse_limiter.active(owner.id),
        2,
        "断った分は数えない"
    );

    // 閉じた接続は、サーバーが次に書く時（キープアライブ）に落ちて数が戻る
    drop(first);
    tokio::time::timeout(Duration::from_secs(20), async {
        while app.state.sse_limiter.active(owner.id) != 1 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("切断の後に数が戻る");
    let reopened = connect(&app, &path).await;
    assert_eq!(app.state.sse_limiter.active(owner.id), 2);

    drop(second);
    drop(reopened);
    tokio::time::timeout(Duration::from_secs(20), async {
        while app.state.sse_limiter.active(owner.id) != 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("全て閉じれば 0 に戻る");

    app.cleanup_user(owner.id).await;
}

/// SSE をいくつ開いても、Redis の pub/sub の接続は process で 1 本に留まり、
/// 合図はどの SSE にも届く。
#[tokio::test]
async fn many_sse_connections_share_one_redis_subscription() {
    let (app, owner, tp) = setup().await;
    let path = project_path(&tp);
    let status = create_status(&app, &path).await;
    let other = insert_extra_project(&app, tp.tenant_id).await;
    let other_path = format!("/v1/tenants/{}/projects/{}", tp.tenant_id, other);

    let before = pubsub_clients_in_test_db(&app).await;
    let mut streams = Vec::new();
    for _ in 0..6 {
        streams.push(connect(&app, &path).await);
    }
    let mut other_streams = Vec::new();
    for _ in 0..2 {
        other_streams.push(connect(&app, &other_path).await);
    }
    let after = pubsub_clients_in_test_db(&app).await;
    assert!(
        after <= before + 1,
        "8 本の SSE で Redis の pub/sub の接続が {before} から {after} に増えた"
    );
    assert_eq!(
        app.state.sse_hub.connection_generation(),
        1,
        "接続は 1 回だけ張る"
    );

    create_task(&app, &path, &status).await;
    for stream in &mut streams {
        let event = next_event(stream).await;
        assert!(event.contains("tasks_changed"), "{event}");
    }
    // 別のプロジェクトの購読には届かない
    for stream in &mut other_streams {
        assert_silent(stream).await;
    }

    app.cleanup_user(owner.id).await;
}

// ---- hub の接続の死活とつなぎ直し ----

/// 試験の DB の Redis にいる pub/sub の接続の ID。
async fn pubsub_client_ids_in_test_db(app: &TestApp) -> Vec<String> {
    let db = app
        .state
        .settings
        .redis_url
        .rsplit('/')
        .next()
        .and_then(|tail| tail.parse::<u32>().ok())
        .unwrap_or(0);
    let mut conn = app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis acquire");
    let list: String = redis::cmd("CLIENT")
        .arg("LIST")
        .arg("TYPE")
        .arg("pubsub")
        .query_async(&mut conn)
        .await
        .expect("client list");
    let needle = format!(" db={db} ");
    list.lines()
        .filter(|line| line.contains(&needle))
        .filter_map(|line| {
            line.split(' ')
                .find_map(|field| field.strip_prefix("id="))
                .map(str::to_string)
        })
        .collect()
}

/// hub の Redis の接続が切れると、その時の SSE は終わる。次の SSE で張り直し、合図も届く。
#[tokio::test]
async fn hub_reconnects_after_its_redis_connection_is_killed() {
    let (app, owner, tp) = setup().await;
    let path = project_path(&tp);
    let status = create_status(&app, &path).await;

    let mut first = connect(&app, &path).await;
    let ids = pubsub_client_ids_in_test_db(&app).await;
    assert_eq!(ids.len(), 1, "hub の接続は 1 本: {ids:?}");
    assert_eq!(app.state.sse_hub.connection_generation(), 1);
    let mut conn = app
        .state
        .redis_client
        .conn
        .acquire()
        .await
        .expect("redis acquire");
    let _: i64 = redis::cmd("CLIENT")
        .arg("KILL")
        .arg("ID")
        .arg(&ids[0])
        .query_async(&mut conn)
        .await
        .expect("client kill");

    // 切れた世代の SSE は終わる（キープアライブのコメントは読み飛ばす）
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Ok(Some(_)) = first.chunk().await {}
    })
    .await
    .expect("接続が切れた後に SSE が終わる");

    let mut second = connect(&app, &path).await;
    assert_eq!(
        app.state.sse_hub.connection_generation(),
        2,
        "次の SSE でつなぎ直す"
    );
    create_task(&app, &path, &status).await;
    let event = next_event(&mut second).await;
    assert!(event.contains("tasks_changed"), "{event}");

    app.cleanup_user(owner.id).await;
}

/// 読み遅れて溜めておける数を超えた購読は終わる（落としたまま続けない）。
#[tokio::test]
async fn lagging_subscriber_is_ended() {
    use futures::StreamExt as _;

    let app = TestApp::new().await;
    let project_id = Uuid::new_v4();
    let mut stream = Box::pin(
        service::project_events::subscribe(&app.state.sse_hub, project_id)
            .await
            .expect("subscribe"),
    );
    // 読まずに、溜めておける数（256）を超えて発行する
    for _ in 0..300 {
        service::project_events::publish_tasks_changed(&app.state.redis_client, project_id, None)
            .await
            .expect("publish");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let next = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("読み遅れた購読は待たずに答える");
    assert!(next.is_none(), "読み遅れた購読は終わる: {next:?}");
}

/// 半開きの接続（Redis からの応答が届かない）は PING の応答の待ちで見つけ、購読を終わらせる。
/// Redis との間に中継を置き、途中から Redis → hub の向きだけを止めて起こす。
#[tokio::test]
async fn hub_ends_subscriptions_when_ping_goes_unanswered() {
    use futures::StreamExt as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let app = TestApp::new().await;
    let mut redis_url = reqwest::Url::parse(&app.state.settings.redis_url).expect("redis url");
    let upstream = format!(
        "{}:{}",
        redis_url.host_str().expect("redis host"),
        redis_url.port().unwrap_or(6379)
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind proxy");
    let proxy = listener.local_addr().expect("proxy addr");
    let stall = Arc::new(AtomicBool::new(false));
    let stall_in_proxy = stall.clone();
    // 中継はこの試験の runtime の task で、試験が終われば消える
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let server = tokio::net::TcpStream::connect(&upstream)
                .await
                .expect("connect redis");
            let (mut client_read, mut client_write) = client.into_split();
            let (mut server_read, mut server_write) = server.into_split();
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut client_read, &mut server_write).await;
            });
            let stall = stall_in_proxy.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    let Ok(n) = server_read.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    if stall.load(Ordering::SeqCst) {
                        // 半開き: 受けた応答を hub へ渡さない
                        std::future::pending::<()>().await;
                    }
                    if client_write.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    redis_url.set_ip_host(proxy.ip()).expect("set host");
    redis_url.set_port(Some(proxy.port())).expect("set port");
    let hub = service::sse::SseHub::new(
        common::cache::redis::RedisConnection::new(redis_url.as_str()),
        service::sse::SseHubConfig {
            ping_interval: Duration::from_millis(200),
            ping_timeout: Duration::from_millis(300),
        },
    );

    let project_id = Uuid::new_v4();
    let mut stream = Box::pin(
        service::project_events::subscribe(&hub, project_id)
            .await
            .expect("subscribe through the proxy"),
    );
    // 対照: 中継越しでも、止める前は発行が届き、PING にも応えて続く
    service::project_events::publish_tasks_changed(&app.state.redis_client, project_id, None)
        .await
        .expect("publish");
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("止める前は届く");
    assert!(first.is_some());
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(hub.connection_generation(), 1, "応えている間は張り直さない");

    stall.store(true, Ordering::SeqCst);
    let ended = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("PING に応えない接続の購読は終わる");
    assert!(ended.is_none(), "{ended:?}");
}

/// 最初の接続で Redis が PSUBSCRIBE の確認を返さなくても、その SSE は期限で誤りになり、
/// 待っていた SSE も期限 1 回分で終わる。後から来た SSE は改めてつなぎ、発行も届く。
/// 確認を返さない Redis は、試験の内に立てる中継で作る（最初の接続だけ、PSUBSCRIBE を
/// 送った後の応答を hub へ渡さない）。
#[tokio::test]
async fn hub_gives_up_when_psubscribe_is_not_confirmed_and_retries_later() {
    use futures::StreamExt as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let app = TestApp::new().await;
    let mut redis_url = reqwest::Url::parse(&app.state.settings.redis_url).expect("redis url");
    let upstream = format!(
        "{}:{}",
        redis_url.host_str().expect("redis host"),
        redis_url.port().unwrap_or(6379)
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind proxy");
    let proxy = listener.local_addr().expect("proxy addr");
    let accepted = Arc::new(AtomicUsize::new(0));
    let accepted_in_proxy = accepted.clone();
    // 中継はこの試験の runtime の task で、試験が終われば消える
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let first = accepted_in_proxy.fetch_add(1, Ordering::SeqCst) == 0;
            let server = tokio::net::TcpStream::connect(&upstream)
                .await
                .expect("connect redis");
            let (mut client_read, mut client_write) = client.into_split();
            let (mut server_read, mut server_write) = server.into_split();
            let subscribed = Arc::new(AtomicBool::new(false));
            let subscribed_up = subscribed.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    let Ok(n) = client_read.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    if first
                        && String::from_utf8_lossy(&buf[..n])
                            .to_ascii_uppercase()
                            .contains("PSUBSCRIBE")
                    {
                        subscribed_up.store(true, Ordering::SeqCst);
                    }
                    if server_write.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                }
            });
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                loop {
                    let Ok(n) = server_read.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    if subscribed.load(Ordering::SeqCst) {
                        // 購読の確認を返さず、ソケットは保ったまま
                        std::future::pending::<()>().await;
                    }
                    if client_write.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    redis_url.set_ip_host(proxy.ip()).expect("set host");
    redis_url.set_port(Some(proxy.port())).expect("set port");
    let hub = service::sse::SseHub::new(
        common::cache::redis::RedisConnection::new(redis_url.as_str()),
        service::sse::SseHubConfig {
            ping_interval: Duration::from_secs(30),
            ping_timeout: Duration::from_millis(500),
        },
    );
    let project_id = Uuid::new_v4();

    // 最初の SSE は確認を待ち、その間に 2 本目が錠を待つ
    let started = std::time::Instant::now();
    let first = {
        let hub = hub.clone();
        tokio::spawn(async move {
            service::project_events::subscribe(&hub, project_id)
                .await
                .map(|_| ())
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = {
        let hub = hub.clone();
        tokio::spawn(async move {
            service::project_events::subscribe(&hub, project_id)
                .await
                .map(|_| ())
        })
    };
    let first = tokio::time::timeout(Duration::from_secs(3), first)
        .await
        .expect("確認を返さない Redis でも、期限で終わる")
        .expect("join");
    assert!(first.is_err(), "確認が返らなければ誤り");
    let second = tokio::time::timeout(Duration::from_secs(3), second)
        .await
        .expect("錠を待っていた SSE も、期限 1 回分で終わる")
        .expect("join");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "期限（500 ms）を重ねて待たない: {:?}",
        started.elapsed()
    );
    // 錠を待っていた間に試みが失敗したので、試み直さずに誤りで終わる
    assert!(second.is_err());
    assert_eq!(hub.connection_generation(), 0, "まだ購読はつながっていない");

    // 後から来た SSE は改めてつなぎ（中継は 2 本目の接続から素通し）、発行が届く
    let mut stream = Box::pin(
        tokio::time::timeout(
            Duration::from_secs(3),
            service::project_events::subscribe(&hub, project_id),
        )
        .await
        .expect("つなぎ直しも期限の内")
        .expect("正しい Redis へはつながる"),
    );
    assert_eq!(hub.connection_generation(), 1);
    assert!(
        accepted.load(Ordering::SeqCst) >= 2,
        "新しい接続でつなぎ直した"
    );
    service::project_events::publish_tasks_changed(&app.state.redis_client, project_id, None)
        .await
        .expect("publish");
    let event = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("発行が届く");
    assert!(event.is_some());
}
