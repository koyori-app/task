//! HTTP 統合テスト用の Axum アプリ構築ヘルパー（admin / GitHub App 共通）。

// 一部のテストで未使用のヘルパーが dead_code 誤検知になるのを抑止する。
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Query, State},
    http::{Request, StatusCode, header},
    response::{IntoResponse, Redirect},
    routing::{get, post},
};
use axum_session::{SameSite, SessionConfig, SessionLayer, SessionMode, SessionStore};
use axum_session_redispool::SessionRedisPool;
use entity::{
    forge_integrations, oauth_connections, passkeys, personal_tokens, project_statuses, projects,
    scopes::{Scope, ScopeList},
    tenant_members, tenants, users,
};

use backend::{
    AppState,
    jobs::{
        setup_already_registered_email_storage, setup_github_issue_sync_storage,
        setup_github_webhook_storage, setup_password_reset_email_storage,
        setup_review_summary_storage, setup_tenant_invitation_email_storage,
        setup_verification_email_storage,
    },
    routes,
    server::setup_pool,
    settings,
    utils::{
        auth::create_password_hash,
        drive::DriveConfig,
        http::create_http_client,
        oauth::{OAuthSettings, ProviderConfig, parse_gitlab_selfhosted_instances},
        smtp::{SentMail, SmtpClient},
        storage::setup_storage,
        totp::build_totp,
        webauthn::build_webauthn,
    },
};
use common::cache::redis::RedisConnection;
use cookie::Key;
use http_body_util::BodyExt;
use reqwest::{Client, Response, redirect::Policy};
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ActiveValue::Set, ColumnTrait, ConnectionTrait,
    DatabaseConnection, EntityTrait, QueryFilter, sea_query::Expr,
};
use serde::{Deserialize, Serialize};
use testcontainers_modules::{
    postgres::Postgres,
    testcontainers::{
        Container, GenericImage, ImageExt,
        core::{IntoContainerPort, WaitFor},
        runners::SyncRunner,
    },
};
use tokio::{
    net::TcpListener,
    sync::{OnceCell, watch},
};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

pub mod forgejo;
pub mod gitlab;

static SCHEMA_READY: OnceCell<()> = OnceCell::const_new();

fn init_tracing() {
    static TRACING: OnceLock<()> = OnceLock::new();
    TRACING.get_or_init(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter("backend=debug")
            .with_test_writer()
            .try_init();
    });
}

pub fn is_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

pub const TEST_OAUTH_CLIENT_ID: &str = "test-gitlab-selfhosted-client";
pub const TEST_OAUTH_CLIENT_SECRET: &str = "test-gitlab-selfhosted-secret";
pub const TEST_OAUTH_ENCRYPTION_KEY: &str = "01234567890123456789012345678901";

/// 試験が繋ぐ Postgres の行き先を渡す env の名。
pub const TEST_DATABASE_URL_ENV: &str = "TEST_DATABASE_URL";
/// 試験が繋ぐ redis（valkey）の行き先を渡す env の名。
pub const TEST_REDIS_URL_ENV: &str = "TEST_REDIS_URL";
/// loopback でない行き先を許す旗。試験専用と分かっている行き先（CI のサービスコンテナ
/// など）の時だけ `1` にする。
pub const TEST_ALLOW_NON_LOOPBACK_ENV: &str = "TEST_ALLOW_NON_LOOPBACK";

/// 試験が実際に繋ぐ行き先。
pub struct TestEndpoints {
    pub database_url: String,
    pub redis_url: String,
    /// 行き先が、スキーマを作り終えた雛形から複製した DB か（`ensure_schema` を省く）
    pub schema_ready: bool,
}

static TEST_ENDPOINTS: OnceLock<TestEndpoints> = OnceLock::new();

/// 統合テストに必要な環境変数を整える（テストバイナリごとに1回だけ実行）。
///
/// DB と redis の行き先は、試験用と明示した名からだけ取る:
/// - `TEST_DATABASE_URL` / `TEST_REDIS_URL` があればそれを使う（CI と、docker の無い手元の経路）
/// - 無ければ testcontainers で CI と同一イメージ（`postgres:17` / `valkey/valkey:8.1`）を
///   ランダムポートで起動し、その行き先を使う
///
/// 一般の名（`DATABASE_URL` / `database_url` / `REDIS_URL` / `redis_url`）は、環境にあっても
/// `.env` にあっても読まない。開発用の値は試験用でない DB を指していることがある。しかも
/// `.env` の小文字の名は環境の大文字の名に勝つ: dotenvy は環境に無い名だけを足し、settings
/// （config の `Environment`）は名を小文字にして後に読んだ物を採るため。
/// 決めた行き先は一般の名へ大文字・小文字とも書き込む。後で `load_settings` が `.env` を
/// 読んでも、既にある名は上書きされない（`TestApp` は settings にも行き先を据え直す）。
///
/// 行き先が loopback（または Unix socket）でなければ、`TEST_ALLOW_NON_LOOPBACK=1` が無い限り
/// 繋ぐ前に止まる。
///
/// nextest に `TEST_DATABASE_URL` が渡されたときは、その DB `<db>` をそのまま使わず、雛形
/// `<db>_tmpl` から枠ごとの `<db>_slot_<N>` を作り直して使う（[`prepare_slot_database`]）。
/// 試験ごとに空の DB から始まるので、並列に回せる。`TEST_REDIS_URL` は、渡された DB 番号を
/// 起点にして枠ごとの番号に分ける（[`slot_redis_url`]）。nextest の下で枠が読めなければ止まる。
fn ensure_test_env() -> &'static TestEndpoints {
    TEST_ENDPOINTS.get_or_init(|| {
        let explicit_pg = non_empty_env(TEST_DATABASE_URL_ENV);
        let explicit_redis = non_empty_env(TEST_REDIS_URL_ENV);
        let need_pg = explicit_pg.is_none();
        let need_redis = explicit_redis.is_none();
        let (container_pg, container_redis) = if need_pg || need_redis {
            // SyncRunner は内部で tokio ランタイムを使うため、テストのランタイム上から
            // 直接呼ぶとパニックする。専用スレッドで起動して結果だけ受け取る。
            std::thread::spawn(move || start_test_containers(need_pg, need_redis))
                .join()
                .expect("start test containers")
        } else {
            (None, None)
        };
        let explicit_redis_given = explicit_redis.is_some();
        let mut endpoints = TestEndpoints {
            database_url: explicit_pg
                .or(container_pg)
                .expect("postgres url for tests"),
            redis_url: explicit_redis
                .or(container_redis)
                .expect("redis url for tests"),
            schema_ready: false,
        };

        let allow_non_loopback = std::env::var(TEST_ALLOW_NON_LOOPBACK_ENV).is_ok_and(|v| v == "1");
        for (name, url) in [
            (TEST_DATABASE_URL_ENV, &endpoints.database_url),
            (TEST_REDIS_URL_ENV, &endpoints.redis_url),
        ] {
            if let Err(reason) = check_test_endpoint(url, allow_non_loopback) {
                panic!("{name}: {reason}");
            }
        }

        // nextest（1 プロセス = 1 試験）に行き先が渡されたら、枠ごとの DB を雛形から作り直して使う。
        // 自前のコンテナ（プロセスごとに専用）と `cargo test`（枠が無い）は今までどおり。
        // 枠が要るのは行き先が渡されたときだけ。そのとき枠が読めなければ、共有のまま進まず止まる
        let slot = if !need_pg || explicit_redis_given {
            nextest_slot().unwrap_or_else(|reason| panic!("{reason}"))
        } else {
            None
        };
        // redis は DB 番号で分ける。渡された行き先のデータは消さない（FLUSHDB しない）。
        // Postgres が自前のコンテナでも、渡された redis は並列の試験が共有するので分ける
        if explicit_redis_given && let Some((slot, _)) = &slot {
            endpoints.redis_url = slot_redis_url(&endpoints.redis_url, *slot)
                .unwrap_or_else(|reason| panic!("{TEST_REDIS_URL_ENV}: {reason}"));
        }
        if !need_pg && let Some((slot, run_id)) = slot {
            let names = slot_database(&endpoints.database_url, slot)
                .unwrap_or_else(|reason| panic!("{TEST_DATABASE_URL_ENV}: {reason}"));
            let admin_url = endpoints.database_url.clone();
            // 試験のランタイム上では block_on できないので、専用スレッドのランタイムで最後まで回す
            let names = std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime to prepare per-test database")
                    .block_on(prepare_slot_database(&admin_url, &names, &run_id));
                names
            })
            .join()
            .expect("prepare per-test database");
            endpoints.database_url = names.url;
            endpoints.schema_ready = true;
        }

        // SAFETY: test process is single-threaded before Tokio workers spawn.
        unsafe {
            for key in ["DATABASE_URL", "database_url"] {
                std::env::set_var(key, &endpoints.database_url);
            }
            for key in ["REDIS_URL", "redis_url"] {
                std::env::set_var(key, &endpoints.redis_url);
            }
        }

        // `.env` なしでも動くよう、CI (`backend-test.yml`) と同じテスト用デフォルトを補完する。
        set_default_env("SMTP_HOST", "localhost");
        set_default_env("SMTP_PORT", "587");
        set_default_env("SMTP_USERNAME", "test");
        set_default_env("SMTP_PASSWORD", "test");
        set_default_env("SMTP_FROM", "test@example.com");
        set_default_env("EMAIL_VERIFICATION_APP_URL", "http://localhost:3000");
        set_default_env("PERSONAL_TOKEN_SECRET", "00000000000000000000000000000000");
        set_default_env("RECOVERY_CODE_SECRET", "00000000000000000000000000000000");
        set_default_env("TOTP_ENCRYPTION_KEY", "01234567890123456789012345678901");
        set_default_env("ARGON2_TEST_MODE", "true");

        endpoints
    })
}

/// nextest の枠番号と run の ID。枠番号は 0 始まりで、試験が動いている間だけ一意
/// （終われば次の試験が再利用する）。run の ID は SQL の文字列に入れるので、字種を縛る。
///
/// nextest の下でない（`cargo test`）なら `None`。nextest の下なのに枠が読めないときは `Err`
/// にする。黙って 1 つの DB を共有すると、並列の試験がスキーマの DDL でぶつかって落ち、
/// 原因が nextest の版だと分からない。
pub fn nextest_slot_from(
    under_nextest: bool,
    slot: Option<&str>,
    run_id: Option<&str>,
) -> Result<Option<(u32, String)>, String> {
    if !under_nextest {
        return Ok(None);
    }
    const NEEDS: &str = "行き先を渡して nextest で回すには nextest 0.9.90 以上が要る\
                         （試験ごとの DB を枠番号で分ける）";
    let slot = slot
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| format!("NEXTEST_TEST_GLOBAL_SLOT が読めない。{NEEDS}"))?;
    let run_id = run_id
        .filter(|id| !id.is_empty())
        .filter(|id| id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .ok_or_else(|| format!("NEXTEST_RUN_ID が読めない。{NEEDS}"))?;
    Ok(Some((slot, run_id.to_string())))
}

fn nextest_slot() -> Result<Option<(u32, String)>, String> {
    nextest_slot_from(
        std::env::var("NEXTEST").is_ok_and(|v| v == "1"),
        std::env::var("NEXTEST_TEST_GLOBAL_SLOT").ok().as_deref(),
        std::env::var("NEXTEST_RUN_ID").ok().as_deref(),
    )
}

/// この試験が、雛形から作り直した自分専用の DB で動いているか。
pub fn per_test_database() -> bool {
    ensure_test_env().schema_ready
}

/// nextest の枠（`NEXTEST_TEST_GLOBAL_SLOT`）ごとの DB の名と行き先。
#[derive(Debug, PartialEq, Eq)]
pub struct SlotDatabase {
    /// スキーマを作り終えた雛形の DB の名
    pub template: String,
    /// 枠の DB の名。試験ごとに雛形から作り直す
    pub database: String,
    /// 枠の DB の行き先
    pub url: String,
}

/// Postgres の識別子の上限（バイト）。超えた分は黙って切り詰められ、別の枠と同じ名になる。
const PG_IDENTIFIER_MAX: usize = 63;

/// 渡された行き先の DB 名 `<db>` から、雛形 `<db>_tmpl` と枠 `<db>_slot_<slot>` を作る。
pub fn slot_database(raw: &str, slot: u32) -> Result<SlotDatabase, String> {
    let url = Url::parse(raw).map_err(|e| format!("not a URL ({e})"))?;
    let base = url.path().trim_start_matches('/');
    if base.is_empty() || !base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(format!(
            "database name {base:?} must be non-empty and consist of [A-Za-z0-9_] \
             to derive per-test databases"
        ));
    }
    let template = format!("{base}_tmpl");
    let database = format!("{base}_slot_{slot}");
    for name in [&template, &database] {
        if name.len() > PG_IDENTIFIER_MAX {
            return Err(format!(
                "database name {name:?} exceeds {PG_IDENTIFIER_MAX} bytes"
            ));
        }
    }
    Ok(SlotDatabase {
        url: with_database(&url, &database),
        template,
        database,
    })
}

/// パス（DB 名）だけを差し替える。クエリは保つ。
fn with_database(url: &Url, database: &str) -> String {
    let mut url = url.clone();
    url.set_path(&format!("/{database}"));
    url.into()
}

/// Valkey の DB の数（既定）。
const REDIS_DATABASES: u32 = 16;

/// redis の行き先を、枠ごとの DB 番号に差し替える。
///
/// 渡された DB 番号を起点にして、枠 `slot` は `起点 + slot` 番を使う（番号が無ければ起点は 0）。
/// 同じ Valkey へ 2 つの run を向けるときは、起点を変えて範囲が重ならないようにできる
/// （`/0` を 8 並列、`/8` を 8 並列）。Unix socket の行き先（`redis+unix://` / `unix://`）は
/// パスが socket の場所なので、DB 番号はクエリの `db` に置く。
pub fn slot_redis_url(raw: &str, slot: u32) -> Result<String, String> {
    let mut url = Url::parse(raw).map_err(|e| format!("not a URL ({e})"))?;
    let unix_socket = matches!(url.scheme(), "redis+unix" | "valkey+unix" | "unix");
    let given = if unix_socket {
        url.query_pairs()
            .find(|(key, _)| key == "db")
            .map(|(_, value)| value.into_owned())
    } else {
        Some(url.path().trim_start_matches('/').to_string())
    };
    let base: u32 = match given.as_deref() {
        None | Some("") => 0,
        Some(db) => db
            .parse()
            .map_err(|_| format!("redis database {db:?} is not a number"))?,
    };
    // 起点そのものが範囲の外なら、並列数を下げても直らない。別の文で止める
    if base >= REDIS_DATABASES {
        return Err(format!(
            "redis database {base} does not exist: DB 番号は 0〜{} で渡す",
            REDIS_DATABASES - 1
        ));
    }
    let db = base
        .checked_add(slot)
        .filter(|db| *db < REDIS_DATABASES)
        .ok_or_else(|| {
            format!(
                "slot {slot} from database {base} has no redis database: Valkey の DB は \
                 {REDIS_DATABASES} 個。`--test-threads` を {} 以下にする",
                REDIS_DATABASES - base
            )
        })?;
    if unix_socket {
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(key, _)| key != "db")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(kept)
            .append_pair("db", &db.to_string());
    } else {
        url.set_path(&format!("/{db}"));
    }
    Ok(url.into())
}

/// 雛形の作り直しを直列にする advisory lock の鍵（"tasktmpl"）。
/// advisory lock は DB ごとなので、行き先の DB 名が違う run とは干渉しない。
const SLOT_TEMPLATE_LOCK: i64 = 0x7461_736b_746d_706c;

async fn slot_admin_bool(db: &DatabaseConnection, sql: &str) -> bool {
    db.query_one_raw(sea_orm::Statement::from_string(
        sea_orm::DbBackend::Postgres,
        sql.to_owned(),
    ))
    .await
    .unwrap_or_else(|e| panic!("{sql}: {e}"))
    .and_then(|row| row.try_get_by_index::<bool>(0).ok())
    .unwrap_or_else(|| panic!("{sql}: no boolean row"))
}

async fn slot_admin_exec(db: &DatabaseConnection, sql: &str) {
    db.execute_unprepared(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// 雛形の印（`COMMENT ON DATABASE`）がこの run の物か。
async fn slot_template_is_current(db: &DatabaseConnection, template: &str, run_id: &str) -> bool {
    slot_admin_bool(
        db,
        &format!(
            "SELECT COALESCE((SELECT shobj_description(oid, 'pg_database') = '{run_id}' \
             FROM pg_database WHERE datname = '{template}'), false)"
        ),
    )
    .await
}

/// 雛形から、この試験だけが使う枠の DB を作り直す。
///
/// 雛形は run（`run_id`）ごとに 1 回だけ作る。最初に来たプロセスが排他ロックの下でスキーマを
/// 作り、印を置く。他のプロセスは共有ロックの下で印を読み、雛形を複製する。途中で落ちた雛形は
/// 印が無いので、次のプロセスが作り直す。
async fn prepare_slot_database(admin_url: &str, names: &SlotDatabase, run_id: &str) {
    let SlotDatabase {
        template, database, ..
    } = names;
    // advisory lock はセッション単位。取る・放すを同じ接続で行うため、接続は 1 本に限る
    let mut options = sea_orm::ConnectOptions::new(admin_url);
    options
        .max_connections(1)
        .min_connections(1)
        .sqlx_logging(false);
    let admin = sea_orm::Database::connect(options)
        .await
        .expect("connect to prepare per-test database");

    loop {
        slot_admin_exec(
            &admin,
            &format!("SELECT pg_advisory_lock_shared({SLOT_TEMPLATE_LOCK})"),
        )
        .await;
        if slot_template_is_current(&admin, template, run_id).await {
            break;
        }
        assert!(
            slot_admin_bool(
                &admin,
                &format!("SELECT pg_advisory_unlock_shared({SLOT_TEMPLATE_LOCK})"),
            )
            .await,
            "release shared template lock"
        );
        slot_admin_exec(
            &admin,
            &format!("SELECT pg_advisory_lock({SLOT_TEMPLATE_LOCK})"),
        )
        .await;
        // 待つ間に別のプロセスが作り終えていれば、作り直さない
        if !slot_template_is_current(&admin, template, run_id).await {
            build_slot_template(&admin, admin_url, template, run_id).await;
        }
        assert!(
            slot_admin_bool(
                &admin,
                &format!("SELECT pg_advisory_unlock({SLOT_TEMPLATE_LOCK})"),
            )
            .await,
            "release exclusive template lock"
        );
    }

    // CREATE / DROP DATABASE はトランザクションの中で流せないので、1 文ずつ流す
    slot_admin_exec(
        &admin,
        &format!(r#"DROP DATABASE IF EXISTS "{database}" WITH (FORCE)"#),
    )
    .await;
    slot_admin_exec(
        &admin,
        &format!(r#"CREATE DATABASE "{database}" TEMPLATE "{template}""#),
    )
    .await;
    assert!(
        slot_admin_bool(
            &admin,
            &format!("SELECT pg_advisory_unlock_shared({SLOT_TEMPLATE_LOCK})"),
        )
        .await,
        "release shared template lock"
    );
    admin.close().await.expect("close admin connection");
}

/// 雛形を作り直す。呼ぶ側が排他ロックを持つ。
async fn build_slot_template(
    admin: &DatabaseConnection,
    admin_url: &str,
    template: &str,
    run_id: &str,
) {
    slot_admin_exec(
        admin,
        &format!(r#"DROP DATABASE IF EXISTS "{template}" WITH (FORCE)"#),
    )
    .await;
    slot_admin_exec(admin, &format!(r#"CREATE DATABASE "{template}""#)).await;

    let template_url = with_database(
        &Url::parse(admin_url).expect("admin url was parsed before"),
        template,
    );
    let mut options = sea_orm::ConnectOptions::new(&template_url);
    options.sqlx_logging(false);
    let db = sea_orm::Database::connect(options)
        .await
        .expect("connect template database");
    apply_schema(&db).await;
    // apalis の表。`TestApp` の `setup_*_storage` が呼ぶ物と同じで、複製後は適用済みの確認だけになる
    let pool = setup_pool(&template_url).await.expect("template pg pool");
    apalis_postgres::PostgresStorage::setup(&pool)
        .await
        .expect("setup apalis schema in template");
    pool.close().await;
    slot_admin_exec(&db, "ANALYZE").await;
    // 接続が残ると複製（CREATE DATABASE … TEMPLATE）が失敗する
    db.close().await.expect("close template connection");

    // 印は最後に置く。ここまでに落ちた雛形は、次のプロセスが作り直す
    slot_admin_exec(
        admin,
        &format!(r#"COMMENT ON DATABASE "{template}" IS '{run_id}'"#),
    )
    .await;
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// 行き先が loopback か Unix socket かを見る。そうでなければ、許しの旗が無い限り拒む。
///
/// 理由の文には host だけを載せ、URL（資格を含みうる）は載せない。
pub fn check_test_endpoint(raw: &str, allow_non_loopback: bool) -> Result<(), String> {
    let url = url::Url::parse(raw).map_err(|e| format!("not a URL ({e})"))?;
    let mut hosts: Vec<String> = Vec::new();
    if let Some(host) = url.host_str().filter(|h| !h.is_empty()) {
        hosts.push(host.trim_matches(['[', ']']).to_string());
    }
    // libpq の形の `?host=` / `?hostaddr=` も行き先になる（`/` で始まる物は Unix socket の dir）。
    for (key, value) in url.query_pairs() {
        if (key == "host" || key == "hostaddr") && !value.starts_with('/') {
            hosts.extend(value.split(',').map(str::to_string));
        }
    }
    let remote: Vec<&String> = hosts.iter().filter(|h| !is_loopback_host(h)).collect();
    if remote.is_empty() || allow_non_loopback {
        return Ok(());
    }
    Err(format!(
        "refusing to run integration tests against non-loopback host(s) {remote:?}. \
         Point it at a throwaway local database, or set {TEST_ALLOW_NON_LOOPBACK_ENV}=1 \
         if the host is a test-only service"
    ))
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// settings の行き先を、試験の行き先に据え直す。`load_settings` は `.env` を読むので、
/// 環境に無い綴りの名（大文字と小文字の混ざった物など）が `.env` から入っても効かせない。
fn pin_test_endpoints(settings: &mut settings::Settings, endpoints: &TestEndpoints) {
    settings.database_url = endpoints.database_url.clone();
    settings.redis_url = endpoints.redis_url.clone();
    // MCP の OAuth で受けるクライアントも、環境や `.env` の値に左右させない
    settings.oauth_allowed_client_ids = TEST_OAUTH_CLIENT.to_string();
    // 本番の compose と同じく、手前のプロキシ 1 段を信用する（試験は X-Forwarded-For で接続元を分ける）
    settings.trusted_proxy_hops = 1;
}

/// 試験ごとに別の接続元にするための IP（`10.x.y.z`）。
pub fn random_test_ip() -> String {
    let [a, b, c, ..] = Uuid::new_v4().into_bytes();
    format!("10.{a}.{b}.{c}")
}

/// 試験用の OAuth のクライアント（`client_id`）。既定の許可リストはこの 1 件。
/// メタデータは `TestApp::seed_oauth_client` が Redis のキャッシュに置く（外へ取りに行かない）。
pub const TEST_OAUTH_CLIENT: &str = "https://client.test/oauth/metadata.json";

fn set_default_env(key: &str, value: &str) {
    if std::env::var(key).is_err() {
        // SAFETY: test process is single-threaded before Tokio workers spawn.
        unsafe { std::env::set_var(key, value) };
    }
}

/// テストバイナリのプロセス生存期間中コンテナを保持する static。
/// testcontainers-rs 0.27 に ryuk（外部リーパー）は無く、削除は `Container` の
/// Drop が担うため、`drop_test_containers`（atexit）で明示的に drop する。
static PG_CONTAINER: Mutex<Option<Container<Postgres>>> = Mutex::new(None);
static VALKEY_CONTAINER: Mutex<Option<Container<GenericImage>>> = Mutex::new(None);

/// テストプロセス終了時（テストハーネスの `process::exit` 時）にコンテナを削除する。
extern "C" fn drop_test_containers() {
    if let Ok(mut guard) = PG_CONTAINER.lock() {
        guard.take();
    }
    if let Ok(mut guard) = VALKEY_CONTAINER.lock() {
        guard.take();
    }
}

/// CI (`backend-test.yml`) と同一イメージのコンテナをランダムポートで起動する。
///
/// 戻り値は (`DATABASE_URL`, `REDIS_URL`)。コンテナはプロセス終了まで保持し、
/// atexit ハンドラが自動削除する（SIGKILL 等の異常終了時のみ手動削除が必要）。
fn start_test_containers(need_pg: bool, need_redis: bool) -> (Option<String>, Option<String>) {
    // SAFETY: 登録するのはキャプチャ無しの extern "C" 関数で、libc の規約どおり。
    unsafe {
        libc::atexit(drop_test_containers);
    }
    let pg_url = need_pg.then(|| {
        let container = Postgres::default()
            .with_tag("17")
            .start()
            .expect("start postgres testcontainer");
        let port = container
            .get_host_port_ipv4(5432)
            .expect("postgres host port");
        *PG_CONTAINER.lock().expect("pg container slot") = Some(container);
        format!("postgresql://postgres:postgres@127.0.0.1:{port}/postgres")
    });
    let redis_url = need_redis.then(|| {
        let container = GenericImage::new("valkey/valkey", "8.1")
            .with_exposed_port(6379.tcp())
            .with_wait_for(WaitFor::message_on_stdout("Ready to accept connections"))
            .start()
            .expect("start valkey testcontainer");
        let port = container
            .get_host_port_ipv4(6379)
            .expect("valkey host port");
        *VALKEY_CONTAINER.lock().expect("valkey container slot") = Some(container);
        format!("redis://127.0.0.1:{port}")
    });
    (pg_url, redis_url)
}

/// GitHub App HTTP 統合テスト用: 必須の GitHub 環境変数を設定する。
pub fn load_github_test_env() {
    ensure_test_env();
    // SAFETY: test process is single-threaded before Tokio workers spawn.
    unsafe {
        std::env::set_var("GITHUB_APP_ID", "1");
        std::env::set_var("GITHUB_APP_WEBHOOK_SECRET", "webhook-secret");
        std::env::set_var("GITHUB_APP_NAME", "task-app");
        std::env::set_var("GITHUB_APP_CLIENT_ID", "Iv1.testclientid");
        std::env::set_var("GITHUB_APP_CLIENT_SECRET", "test-client-secret");
        std::env::set_var(
            "GITHUB_TOKEN_ENCRYPTION_KEY",
            "01234567890123456789012345678901",
        );
        let pem = include_str!("../fixtures/github_test_rsa.pem").replace('\n', "\\n");
        std::env::set_var("GITHUB_APP_PRIVATE_KEY", pem);
    }
}

fn test_session_config() -> SessionConfig {
    SessionConfig::default()
        .with_secure(false)
        .with_cookie_same_site(SameSite::Lax)
        .with_ip_and_user_agent(false)
        .with_prefix_with_host(false)
        .with_mode(SessionMode::Persistent)
        .with_key(Key::from(&[7u8; 64]))
        .with_database_key(Key::from(&[8u8; 64]))
}

async fn ensure_schema(db: &DatabaseConnection, endpoints: &TestEndpoints) {
    // 雛形から複製した DB はスキーマを持っている
    if endpoints.schema_ready {
        return;
    }
    SCHEMA_READY.get_or_init(|| apply_schema(db)).await;
}

async fn apply_schema(db: &DatabaseConnection) {
    use migration::MigratorTrait;
    // 使い回す DB に前の版のスキーマが残っていても、今のマイグレーションの形に作り直す
    migration::Migrator::fresh(db)
        .await
        .expect("apply migrations");
}

#[derive(Clone, Debug)]
pub struct MockGitLabUser {
    pub id: i64,
    pub username: String,
    pub email: Option<String>,
}

#[derive(Clone)]
struct MockOAuthState {
    user: Arc<Mutex<MockGitLabUser>>,
    hits: Arc<MockOAuthHits>,
    redirect: MockRedirect,
}

/// 307 で転送する口（path）と転送先の base URL。
type MockRedirect = Arc<Mutex<Option<(&'static str, String)>>>;

impl MockOAuthState {
    fn redirect_for(&self, path: &str) -> Option<axum::response::Response> {
        let redirect = self.redirect.lock().expect("mock oauth redirect lock");
        let (from, base) = redirect.as_ref()?;
        (*from == path).then(|| Redirect::temporary(&format!("{base}{path}")).into_response())
    }
}

/// mock の各口が叩かれた回数。許可していない instance に要求が届かぬことを数えて確かめる。
#[derive(Debug, Default)]
pub struct MockOAuthHits {
    pub authorize: std::sync::atomic::AtomicUsize,
    pub token: std::sync::atomic::AtomicUsize,
    pub userinfo: std::sync::atomic::AtomicUsize,
}

impl MockOAuthHits {
    /// token と userinfo の口が叩かれた回数の和（client secret を送る口と利用者情報の口）。
    pub fn backchannel(&self) -> usize {
        self.token.load(std::sync::atomic::Ordering::SeqCst)
            + self.userinfo.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[derive(Debug, Deserialize)]
struct AuthorizeQuery {
    redirect_uri: String,
    state: String,
}

#[derive(Debug, Serialize)]
struct TokenResponseBody {
    access_token: String,
    token_type: &'static str,
}

#[derive(Debug, Serialize)]
struct GitLabUserResponse {
    id: i64,
    username: String,
    email: Option<String>,
    confirmed_at: Option<String>,
    avatar_url: Option<String>,
}

pub struct MockOAuthHandle {
    pub base_url: String,
    pub hits: Arc<MockOAuthHits>,
    user: Arc<Mutex<MockGitLabUser>>,
    redirect: MockRedirect,
}

impl MockOAuthHandle {
    pub async fn start(initial_user: MockGitLabUser) -> Self {
        let user = Arc::new(Mutex::new(initial_user));
        let hits = Arc::new(MockOAuthHits::default());
        let state = MockOAuthState {
            user: user.clone(),
            hits: hits.clone(),
            redirect: MockRedirect::default(),
        };
        let redirect = state.redirect.clone();

        let router = Router::new()
            .route("/oauth/authorize", get(authorize))
            .route("/oauth/token", post(token))
            .route("/api/v4/user", get(userinfo))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock oauth listener");
        let addr = listener.local_addr().expect("mock oauth addr");
        tokio::spawn(async move {
            axum::serve(listener, router)
                .await
                .expect("serve mock oauth");
        });

        Self {
            base_url: format!("http://{addr}"),
            hits,
            user,
            redirect,
        }
    }

    /// `path` の口を、`base_url` の同じ path へ 307 で転送させる（`None` で元の応答に戻す）。
    pub fn set_redirect(&self, redirect: Option<(&'static str, &str)>) {
        *self.redirect.lock().expect("mock oauth redirect lock") =
            redirect.map(|(path, base_url)| (path, base_url.to_string()));
    }

    pub fn set_user(&self, user: MockGitLabUser) {
        *self.user.lock().expect("mock oauth user lock") = user;
    }
}

async fn authorize(
    State(state): State<MockOAuthState>,
    Query(query): Query<AuthorizeQuery>,
) -> Redirect {
    state
        .hits
        .authorize
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut url =
        url::Url::parse(&query.redirect_uri).expect("mock oauth redirect_uri must be valid");
    url.query_pairs_mut()
        .append_pair("code", "mock-auth-code")
        .append_pair("state", &query.state);
    Redirect::temporary(url.as_str())
}

async fn token(State(state): State<MockOAuthState>) -> impl IntoResponse {
    state
        .hits
        .token
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Some(redirect) = state.redirect_for("/oauth/token") {
        return redirect;
    }
    (
        StatusCode::OK,
        Json(TokenResponseBody {
            access_token: "mock-access-token".to_string(),
            token_type: "Bearer",
        }),
    )
        .into_response()
}

async fn userinfo(State(state): State<MockOAuthState>) -> impl IntoResponse {
    state
        .hits
        .userinfo
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Some(redirect) = state.redirect_for("/api/v4/user") {
        return redirect;
    }
    let user = state.user.lock().expect("mock oauth user lock").clone();
    let confirmed_at = user
        .email
        .as_ref()
        .map(|_| "2024-01-01T00:00:00Z".to_string());
    Json(GitLabUserResponse {
        id: user.id,
        username: user.username,
        email: user.email,
        confirmed_at,
        avatar_url: None,
    })
    .into_response()
}

/// 試験が読む `AppState`。`db` だけは生の接続を見せる（試験は SeaORM を直に呼ぶ）。
/// ほかのフィールドは `Deref` で `AppState` のものを読む。
pub struct TestState {
    /// `AppState.db` が包んでいるのと同じ接続
    pub db: DatabaseConnection,
    app: AppState,
}

impl std::ops::Deref for TestState {
    type Target = AppState;

    fn deref(&self) -> &AppState {
        &self.app
    }
}

impl std::ops::DerefMut for TestState {
    fn deref_mut(&mut self) -> &mut AppState {
        &mut self.app
    }
}

pub struct TestApp {
    pub state: TestState,
    /// `state.pg_pool` が包んでいるのと同じプール。独自の `PostgresStorage` を組む試験が使う
    pub pg_pool: apalis_postgres::PgPool,
    pub base_url: String,
    pub mock: MockOAuthHandle,
    /// Discord の token / userinfo の宛先（`/token`・`/users/@me`）
    pub discord: wiremock::MockServer,
    /// サーバーの停止を真似る。`true` を送ると SSE の応答が閉じる。
    pub shutdown_tx: watch::Sender<bool>,
    sent_mails: Arc<Mutex<Vec<SentMail>>>,
    /// `state.db` が発行した SQL（古い順）。クエリ数の回帰試験が読む
    sql_log: Arc<Mutex<Vec<String>>>,
    client: Client,
    router: Router,
}

#[derive(Clone)]
pub struct TestUser {
    pub id: Uuid,
    pub email: String,
    pub password: String,
}

pub struct TestTenantProject {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
}

pub struct Enabled2fa {
    pub recovery_codes: Vec<String>,
    pub totp_secret: String,
}

fn gitlab_test_settings(instance_url: &str) -> common::settings::GitlabIntegrationSettings {
    common::settings::GitlabIntegrationSettings {
        instances: vec![common::settings::GitlabInstanceSettings {
            url: common::settings::canonical_instance_url(instance_url)
                .expect("gitlab instance url"),
            client_id: gitlab::GITLAB_CLIENT_ID.to_string(),
            client_secret: gitlab::GITLAB_CLIENT_SECRET.to_string(),
            bot_token: gitlab::GITLAB_BOT_TOKEN.to_string(),
        }],
        token_encryption_key: TEST_OAUTH_ENCRYPTION_KEY.to_string(),
        frontend_base_url: "http://localhost:3000".to_string(),
        webhook_base_url: gitlab::GITLAB_WEBHOOK_BASE_URL.to_string(),
    }
}

impl TestApp {
    pub async fn new() -> Self {
        Self::new_with_webhook_loopback(false).await
    }

    pub async fn new_with_webhook_loopback(allow: bool) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.webhook_allow_loopback = allow;
        Self::build(settings).await
    }

    /// 利用者ごとの SSE の同時接続の上限（`SSE_MAX_CONNECTIONS_PER_USER`）を差し替えて起こす。
    pub async fn new_with_sse_limit(per_user: usize) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.sse_max_connections_per_user = per_user;
        Self::build(settings).await
    }

    /// 信用するプロキシの段数（`TRUSTED_PROXY_HOPS`）を差し替えて起こす。
    pub async fn new_with_trusted_proxy_hops(hops: u8) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.trusted_proxy_hops = hops;
        Self::build(settings).await
    }

    /// 再認証の有効期間（秒）を縮めて起こす。期限切れを短い待ちで試すため。
    pub async fn new_with_reauth_window(secs: u64) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.reauth_window_secs = secs;
        Self::build(settings).await
    }

    /// MCP の OAuth の許可リスト（`OAUTH_ALLOWED_CLIENT_IDS` の生の値）を差し替えて起こす。
    pub async fn new_with_oauth_clients(allowed_client_ids: &str) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.oauth_allowed_client_ids = allowed_client_ids.to_string();
        Self::build(settings).await
    }

    /// OAuth のクライアントのメタデータを Redis のキャッシュに置く。
    pub async fn seed_oauth_client_metadata(
        &self,
        metadata: &service::oauth_server::client::ClientMetadata,
    ) {
        service::oauth_server::client::cache_client(&self.state.redis_client, metadata, 300)
            .await
            .expect("seed oauth client");
    }

    /// `refresh_token` の grant を宣言するクライアントを Redis のキャッシュに置く。
    pub async fn seed_oauth_client(&self, client_id: &str, redirect_uris: &[&str]) {
        self.seed_oauth_client_metadata(&service::oauth_server::client::ClientMetadata {
            client_id: client_id.to_string(),
            client_name: "Test Client".to_string(),
            client_uri: None,
            redirect_uris: redirect_uris.iter().map(|uri| (*uri).to_string()).collect(),
            allow_refresh: true,
        })
        .await;
    }

    pub async fn new_with_github() -> Self {
        init_tracing();
        load_github_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, ensure_test_env());
        assert!(
            settings.github_app.is_some(),
            "GITHUB_APP_ID must enable github_app in tests"
        );
        Self::build(settings).await
    }

    pub async fn new_without_github() -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.github_app = None;
        Self::build(settings).await
    }

    /// Forgejo の instance を `instance_url` だけ許可して起こす（`forgejo::ForgejoMock` と組で使う）。
    pub async fn new_with_forgejo(instance_url: &str) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.forgejo = Some(common::settings::ForgejoSettings {
            instances: vec![common::settings::ForgejoInstanceSettings {
                url: common::settings::canonical_instance_url(instance_url)
                    .expect("forgejo instance url"),
                name: "Test Forgejo".to_string(),
                client_id: forgejo::FORGEJO_CLIENT_ID.to_string(),
                client_secret: forgejo::FORGEJO_CLIENT_SECRET.to_string(),
                bot_token: forgejo::FORGEJO_BOT_TOKEN.to_string(),
            }],
            token_encryption_key: TEST_OAUTH_ENCRYPTION_KEY.to_string(),
            frontend_base_url: "http://localhost:3000".to_string(),
            webhook_url: forgejo::FORGEJO_WEBHOOK_URL.to_string(),
        });
        Self::build(settings).await
    }

    /// GitLab に加えて GitHub App と Forgejo も設定した、混在の構成で起こす。
    pub async fn new_with_every_forge(gitlab_url: &str, forgejo_url: &str) -> Self {
        init_tracing();
        load_github_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, ensure_test_env());
        assert!(
            settings.github_app.is_some(),
            "GITHUB_APP_ID must enable github_app in tests"
        );
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.gitlab = Some(gitlab_test_settings(gitlab_url));
        settings.forgejo = Some(common::settings::ForgejoSettings {
            instances: vec![common::settings::ForgejoInstanceSettings {
                url: common::settings::canonical_instance_url(forgejo_url)
                    .expect("forgejo instance url"),
                name: "Test Forgejo".to_string(),
                client_id: forgejo::FORGEJO_CLIENT_ID.to_string(),
                client_secret: forgejo::FORGEJO_CLIENT_SECRET.to_string(),
                bot_token: forgejo::FORGEJO_BOT_TOKEN.to_string(),
            }],
            token_encryption_key: TEST_OAUTH_ENCRYPTION_KEY.to_string(),
            frontend_base_url: "http://localhost:3000".to_string(),
            webhook_url: forgejo::FORGEJO_WEBHOOK_URL.to_string(),
        });
        Self::build(settings).await
    }

    /// GitLab の instance を `instance_url` だけ許可して起こす（`gitlab::GitlabMock` と組で使う）。
    /// 実際の設定は https だけを通すが、試験の mock は http なので設定の構造体を直に組む。
    pub async fn new_with_gitlab(instance_url: &str) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        settings.gitlab = Some(gitlab_test_settings(instance_url));
        // GitLab だけの構成にする。同じプロセスで先に走った GitHub の試験が環境変数を残していることがある
        settings.github_app = None;
        Self::build(settings).await
    }

    /// 本番と同じセッションの設定（`backend::server::session_config`）で起こす。署名も暗号も無い、
    /// 素の cookie と素の Redis の値になる。ログイン中のセッションの持ち越しを縛る試験が使う。
    pub async fn new_with_session_config(config: SessionConfig) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        Box::pin(Self::build_with_session_config(
            settings,
            config,
            DriveConfig::from_env(),
        ))
        .await
    }

    /// Drive の設定（共同編集の認可のやり直しの間隔・版の窓など）を差し替えて起こす。
    pub async fn new_with_drive_config(configure: impl FnOnce(&mut DriveConfig)) -> Self {
        init_tracing();
        let endpoints = ensure_test_env();
        let mut settings = settings::load_settings().expect("load settings");
        pin_test_endpoints(&mut settings, endpoints);
        settings.email_verification_app_url = "http://localhost:3000".to_string();
        let mut drive_config = DriveConfig::from_env();
        configure(&mut drive_config);
        Box::pin(Self::build_with_session_config(
            settings,
            test_session_config(),
            drive_config,
        ))
        .await
    }

    // 起動の future は大きいのでヒープに置く。大きな試験の future と合わさると、
    // テストのスレッドの既定のスタック（2 MiB）を越える（github_issue_sync_suite で実発生）
    async fn build(settings: settings::Settings) -> Self {
        Box::pin(Self::build_with_session_config(
            settings,
            test_session_config(),
            DriveConfig::from_env(),
        ))
        .await
    }

    async fn build_with_session_config(
        settings: settings::Settings,
        session_config: SessionConfig,
        drive_config: DriveConfig,
    ) -> Self {
        // Each #[tokio::test] owns a separate runtime. Keep runtime-bound
        // connection pools scoped to the TestApp created on that runtime.
        let mut db = sea_orm::Database::connect(&settings.database_url)
            .await
            .expect("connect database");
        ensure_schema(&db, ensure_test_env()).await;
        let sql_log = Arc::new(Mutex::new(Vec::new()));
        let log = sql_log.clone();
        db.set_metric_callback(move |info| {
            log.lock()
                .expect("sql log lock")
                .push(info.statement.sql.clone());
        });

        // 実 SMTP へは繋がない。送信済みメールは `sent_mails()` で読む
        let (smtp_client, sent_mails) = SmtpClient::capture();
        let redis_client = RedisConnection::new(&settings.redis_url);
        redis_client.ping().await.expect("redis ping");

        let pg_pool = setup_pool(&settings.database_url).await.expect("pg pool");
        let verification_email_storage = setup_verification_email_storage(&pg_pool, &settings)
            .await
            .expect("verification email storage");
        let github_webhook_storage = setup_github_webhook_storage(&pg_pool, &settings)
            .await
            .expect("github webhook storage");
        let github_issue_sync_storage = setup_github_issue_sync_storage(&pg_pool, &settings)
            .await
            .expect("github issue sync storage");
        let password_reset_email_storage = setup_password_reset_email_storage(&pg_pool, &settings)
            .await
            .expect("password reset email storage");
        let review_summary_storage = setup_review_summary_storage(&pg_pool, &settings)
            .await
            .expect("setup review summary storage");
        let already_registered_email_storage =
            setup_already_registered_email_storage(&pg_pool, &settings)
                .await
                .expect("already registered email storage");
        let tenant_invitation_email_storage =
            setup_tenant_invitation_email_storage(&pg_pool, &settings)
                .await
                .expect("tenant invitation email storage");
        let storage = setup_storage().await.expect("storage backend");
        let http_client = create_http_client().expect("http client");
        let webauthn = build_webauthn(&settings).expect("webauthn");

        let mock = MockOAuthHandle::start(MockGitLabUser {
            id: 42_001,
            username: "oauth_test_user".to_string(),
            email: Some(format!("oauth-test-{}@example.com", Uuid::new_v4())),
        })
        .await;

        let discord = wiremock::MockServer::start().await;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr: SocketAddr = listener.local_addr().expect("local addr");
        let base_url = format!("http://{addr}");

        let oauth_settings = OAuthSettings {
            app_base_url: base_url.clone(),
            encryption_key: TEST_OAUTH_ENCRYPTION_KEY.to_string(),
            default_redirect_path: "/dashboard".to_string(),
            github: None,
            gitlab: None,
            // 許可の一覧には mock の instance だけを置く（一覧に無い instance の試験は別の mock を立てる）
            gitlab_selfhosted_instances: parse_gitlab_selfhosted_instances(
                Some(&mock.base_url),
                Some(ProviderConfig {
                    client_id: TEST_OAUTH_CLIENT_ID.to_string(),
                    client_secret: TEST_OAUTH_CLIENT_SECRET.to_string(),
                }),
                None,
                None,
            )
            .expect("selfhosted allowlist"),
            google: None,
            oidc: None,
            github_app: Some(ProviderConfig {
                client_id: TEST_OAUTH_CLIENT_ID.to_string(),
                client_secret: TEST_OAUTH_CLIENT_SECRET.to_string(),
            }),
            discord: Some(ProviderConfig {
                client_id: TEST_OAUTH_CLIENT_ID.to_string(),
                client_secret: TEST_OAUTH_CLIENT_SECRET.to_string(),
            }),
            forgejo_instances: service::oauth::forgejo_instances(settings.forgejo.as_ref())
                .expect("forgejo allowlist"),
            discord_test_endpoints: Some(auth_core::provider::ProviderEndpoints {
                authorize_url: format!("{}/authorize", discord.uri()),
                token_url: format!("{}/token", discord.uri()),
                userinfo_url: format!("{}/users/@me", discord.uri()),
                scopes: vec!["identify"],
                use_oidc_id_token: false,
            }),
        };

        let sse_hub = service::sse::SseHub::new(
            redis_client.clone(),
            service::sse::SseHubConfig::from_secs(
                settings.sse_pubsub_ping_interval_secs,
                settings.sse_pubsub_ping_timeout_secs,
            ),
        );
        let sse_limiter = service::sse::SseLimiter::new(settings.sse_max_connections_per_user);
        let state = AppState {
            settings,
            db: db.clone().into(),
            pg_pool: pg_pool.clone().into(),
            redis_client,
            smtp_client,
            verification_email_storage,
            github_webhook_storage,
            github_issue_sync_storage,
            password_reset_email_storage,
            already_registered_email_storage,
            tenant_invitation_email_storage,
            review_summary_storage,
            storage,
            drive_config,
            oauth_settings,
            http_client,
            webauthn,
            sse_hub,
            sse_limiter,
        };

        let session_store = SessionStore::<SessionRedisPool>::new(
            Some(state.redis_client.conn.clone().into()),
            session_config,
        )
        .await
        .expect("session store");

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        // ルーターの組み立てはスタックを 1MB 近く使う。大きな試験関数（フレームが数百 KB）の中から
        // 呼ぶと、試験スレッドの 2MB を使い切るので、専用のスレッドで組み立てる
        let (router, _) = std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| routes::create_routes().split_for_parts())
            .expect("spawn router builder")
            .join()
            .expect("build router");
        let router = router
            .with_state(state.clone())
            .layer(Extension(state.redis_client.clone()))
            .layer(Extension(shutdown_rx))
            // 本番（`src/server.rs`）と同じく、Cookie で認証する API に `Origin` の検査を掛ける。
            // `/mcp` と OAuth の公開のエンドポイントは、本番と同じく検査の外に載る
            .layer(axum::middleware::from_fn_with_state(
                state.clone(),
                handler::middlewares::csrf::csrf_origin_check,
            ))
            .layer(SessionLayer::new(session_store));
        let router = handler::mcp::mount(router, state.clone());

        let app_router = router.clone();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app_router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .expect("serve test app");
        });

        let client = Client::builder()
            .cookie_store(true)
            .redirect(Policy::none())
            .build()
            .expect("reqwest client");

        Self {
            state: TestState { db, app: state },
            pg_pool,
            base_url,
            mock,
            discord,
            shutdown_tx,
            sent_mails,
            sql_log,
            client,
            router,
        }
    }

    /// 記録した SQL を捨てる。`sql_since_clear` と組で、1 要求分の SQL を数える
    pub fn clear_sql_log(&self) {
        self.sql_log.lock().expect("sql log lock").clear();
    }

    /// `clear_sql_log` 以降に `state.db` が発行した SQL（古い順）
    pub fn sql_since_clear(&self) -> Vec<String> {
        self.sql_log.lock().expect("sql log lock").clone()
    }

    /// これまでに送信されたメール（古い順）。
    pub fn sent_mails(&self) -> Vec<SentMail> {
        self.sent_mails.lock().expect("sent mails lock").clone()
    }

    pub async fn request(&self, req: Request<Body>) -> TestResponse {
        let response = self
            .router
            .clone()
            .oneshot(req)
            .await
            .expect("router response");
        let status = response.status();
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let body = response
            .into_body()
            .collect()
            .await
            .expect("body collect")
            .to_bytes();
        let body = String::from_utf8_lossy(&body).into_owned();
        TestResponse {
            status,
            body,
            set_cookie,
        }
    }

    pub fn instance_url(&self) -> &str {
        &self.mock.base_url
    }

    pub fn set_mock_user(&self, user: MockGitLabUser) {
        self.mock.set_user(user);
    }

    pub async fn insert_user_default(&self) -> TestUser {
        insert_user(&self.state.db, false, false).await
    }

    pub async fn insert_user(&self, is_admin: bool, is_suspended: bool) -> TestUser {
        insert_user(&self.state.db, is_admin, is_suspended).await
    }

    pub async fn insert_oauth_user(&self, email: Option<&str>) -> TestUser {
        let id = Uuid::new_v4();
        let email = email
            .map(str::to_string)
            .unwrap_or_else(|| format!("pw-user-{id}@example.com"));
        let password = "TestPassword123!".to_string();
        let password_hash = create_password_hash(&password).expect("password hash");

        users::ActiveModel {
            account_kind: Set(entity::users::AccountKind::Human),
            bot_tenant_id: Set(None),
            id: Set(id),
            username: Set(format!("test_{}", &id.to_string()[..8])),
            bio: Set(Some(String::new())),
            avatar_url: Set(None),
            avatar_storage_key: Set(None),
            email: Set(email.clone()),
            email_verified: Set(true),
            password_hash: Set(Some(password_hash)),
            is_admin: Set(false),
            is_suspended: Set(false),
            sessions_revoked_at: Set(None),
            totp_enabled: Set(false),
            developer_mode: Set(false),
            review_auto_approve: NotSet,
            review_auto_request_changes: NotSet,
        }
        .insert(&self.state.db)
        .await
        .expect("insert user");

        TestUser {
            id,
            email,
            password,
        }
    }

    pub async fn insert_passkey_user(
        &self,
        email_verified: bool,
        password: Option<&str>,
    ) -> TestUser {
        insert_passkey_user(&self.state.db, email_verified, password).await
    }

    pub async fn insert_tenant_project(&self, owner_id: Uuid) -> TestTenantProject {
        let tenant_id = Uuid::new_v4();
        let project_id = Uuid::new_v4();
        let suffix = &tenant_id.to_string()[..8];

        tenants::ActiveModel {
            id: Set(tenant_id),
            display_id: Set(format!("gh-{suffix}")),
            name: Set(format!("GitHub Test {suffix}")),
            description: Set(String::new()),
            icon_url: Set(None),
            icon_emoji: Set(None),
            icon_storage_key: Set(None),
            drive_quota_bytes: Set(None),
            require_2fa: Set(false),
            allow_public_projects: Set(false),
        }
        .insert(&self.state.db)
        .await
        .expect("insert tenant");
        insert_owner_member(&self.state.db, tenant_id, owner_id).await;

        projects::ActiveModel {
            id: Set(project_id),
            name: Set("github-test".into()),
            description: Set(String::new()),
            tenant_id: Set(tenant_id),
            icon_emoji: Set(None),
            icon_url: Set(None),
            icon_storage_key: Set(None),
            // テナントごとに一意なキー。project key 制約 ^[A-Z][A-Z0-9]{1,9}$ を満たす。
            // 全テスト共通の "GHUB" 固定だと、同一 DB を共有する複数テストバイナリ間で衝突する。
            key: Set(format!("P{}", suffix.to_uppercase())),
            personal_owner_id: Set(None),
            inherit_tenant_members: Set(true),
            default_status_id: Set(None),
            default_done_status_id: Set(None),
            is_public: Set(false),
            public_attachments: Set(false),
            public_reviews: Set(false),
            auto_progress_on_done: Set(false),
        }
        .insert(&self.state.db)
        .await
        .expect("insert project");

        TestTenantProject {
            tenant_id,
            project_id,
        }
    }

    /// PAT を DB へ直に挿し、平文トークンを返す（発行 API を経ない）。
    /// 発行 API そのものを試すテストは `POST /v1/personal_tokens` を叩くこと。
    pub async fn insert_pat(
        &self,
        user_id: Uuid,
        tenant_id: Uuid,
        scopes: Vec<Scope>,
        allowed_project_ids: Option<Vec<Uuid>>,
    ) -> String {
        self.insert_pat_in_tenants(user_id, &[tenant_id], scopes, allowed_project_ids)
            .await
    }

    /// 複数のテナントに結び付いた PAT を DB へ直に挿し、平文トークンを返す。
    pub async fn insert_pat_in_tenants(
        &self,
        user_id: Uuid,
        tenant_ids: &[Uuid],
        scopes: Vec<Scope>,
        allowed_project_ids: Option<Vec<Uuid>>,
    ) -> String {
        insert_personal_token_for_test(
            &self.state.db,
            user_id,
            tenant_ids,
            &self.state.settings.personal_token_secret,
            scopes,
            allowed_project_ids,
        )
        .await
    }

    pub fn reset_session_client(&mut self) {
        self.client = Client::builder()
            .cookie_store(true)
            .redirect(Policy::none())
            .build()
            .expect("reqwest client");
    }

    pub fn session_client(&self) -> Client {
        self.client.clone()
    }

    /// `session_client` で控えたセッションへ戻す。
    pub fn use_session_client(&mut self, client: Client) {
        self.client = client;
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn login_session(&mut self, email: &str, password: &str) -> StatusCode {
        let response = self
            .client
            .post(format!("{}/v1/auth/login", self.base_url))
            .json(&serde_json::json!({ "email": email, "password": password }))
            .send()
            .await
            .expect("login request");
        response.status()
    }

    pub async fn login_session_no_content(&mut self, email: &str, password: &str) {
        let status = self.login_session(email, password).await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "login expected 204 NO_CONTENT"
        );
    }

    pub async fn enable_2fa(&mut self, user: &TestUser) -> Enabled2fa {
        let status = self.login_session(&user.email, &user.password).await;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "full login before 2fa setup"
        );

        let setup = self
            .post_json_with_session("/v1/auth/2fa/totp/setup", serde_json::json!({}))
            .await;
        assert_eq!(setup.status(), StatusCode::OK);
        let setup_body: serde_json::Value = setup.json().await.expect("setup json");
        let uri = setup_body["otpauth_uri"].as_str().expect("otpauth_uri");
        let secret = secret_from_otpauth_uri(uri);
        let totp =
            build_totp(&secret, &self.state.settings.totp_issuer, &user.email).expect("build totp");
        let code = totp.generate_current().expect("totp code");

        let verify = self
            .post_json_with_session(
                "/v1/auth/2fa/totp/verify-setup",
                serde_json::json!({ "code": code }),
            )
            .await;
        assert_eq!(verify.status(), StatusCode::OK);
        let body: serde_json::Value = verify.json().await.expect("verify-setup json");
        let codes: Vec<String> = body["recovery_codes"]
            .as_array()
            .expect("recovery_codes array")
            .iter()
            .map(|v| v.as_str().expect("code str").to_string())
            .collect();

        self.reset_session_client();
        Enabled2fa {
            recovery_codes: codes,
            totp_secret: secret,
        }
    }

    pub async fn login_half_authed(&mut self, user: &TestUser) {
        let response = self
            .client
            .post(format!("{}/v1/auth/login", self.base_url))
            .json(&serde_json::json!({ "email": user.email, "password": user.password }))
            .send()
            .await
            .expect("login");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "2fa login returns JSON body"
        );
        let body: serde_json::Value = response.json().await.expect("login json");
        assert_eq!(body["requires_2fa"].as_bool(), Some(true));
    }

    pub async fn oauth_start(&self, link: bool) -> Response {
        let mut url = format!(
            "{}/v1/auth/oauth/gitlab_selfhosted?instance_url={}",
            self.base_url,
            urlencoding::encode(self.instance_url())
        );
        if link {
            url.push_str("&redirect_after=/settings");
        }
        self.client
            .get(&url)
            .send()
            .await
            .expect("oauth start request")
    }

    /// 既に結んだ連携で本人確認する（再認証）。連携は足さぬ。
    pub async fn oauth_start_reauth(&self) -> Response {
        let url = format!(
            "{}/v1/auth/oauth/gitlab_selfhosted?instance_url={}&reauth=true&redirect_after=/settings",
            self.base_url,
            urlencoding::encode(self.instance_url())
        );
        self.client
            .get(&url)
            .send()
            .await
            .expect("oauth reauth start request")
    }

    pub async fn follow_oauth_start(&self, start: Response) -> Response {
        assert!(is_redirect(start.status()), "oauth start redirect");
        let authorize_url = start
            .headers()
            .get("location")
            .expect("oauth start location")
            .to_str()
            .expect("location utf8")
            .to_string();

        let to_callback = self
            .client
            .get(authorize_url)
            .send()
            .await
            .expect("follow mock authorize redirect");

        assert!(is_redirect(to_callback.status()), "mock authorize redirect");
        let callback_url = to_callback
            .headers()
            .get("location")
            .expect("callback location")
            .to_str()
            .expect("callback location utf8")
            .to_string();

        self.client
            .get(callback_url)
            .send()
            .await
            .expect("oauth callback request")
    }

    pub async fn get_me(&self) -> Response {
        self.client
            .get(format!("{}/v1/auth/me", self.base_url))
            .send()
            .await
            .expect("me request")
    }

    pub async fn get(&self, path: &str) -> Response {
        self.client
            .get(format!("{}{path}", self.base_url))
            .send()
            .await
            .expect("get request")
    }

    pub async fn get_with_session(&self, path: &str) -> Response {
        self.get(path).await
    }

    pub async fn post_json(&self, path: &str, body: serde_json::Value) -> Response {
        self.client
            .post(format!("{}{path}", self.base_url))
            .json(&body)
            .send()
            .await
            .expect("post request")
    }

    pub async fn post_json_with_session(&self, path: &str, body: serde_json::Value) -> Response {
        self.client
            .post(format!("{}{path}", self.base_url))
            .json(&body)
            .send()
            .await
            .expect("post request")
    }

    pub async fn post_json_with_bearer(
        &self,
        path: &str,
        body: serde_json::Value,
        token: &str,
    ) -> Response {
        self.client
            .post(format!("{}{path}", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .json(&body)
            .send()
            .await
            .expect("post request")
    }

    pub async fn put_json_with_bearer(
        &self,
        path: &str,
        body: serde_json::Value,
        token: &str,
    ) -> Response {
        self.client
            .put(format!("{}{path}", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .json(&body)
            .send()
            .await
            .expect("put request")
    }

    pub async fn post_json_with_session_and_headers(
        &self,
        path: &str,
        body: serde_json::Value,
        ip: &str,
        user_agent: &str,
    ) -> Response {
        self.client
            .post(format!("{}{path}", self.base_url))
            .header("x-forwarded-for", ip)
            .header(header::USER_AGENT, user_agent)
            .json(&body)
            .send()
            .await
            .expect("post request")
    }

    pub async fn put_json_with_session(&self, path: &str, body: serde_json::Value) -> Response {
        self.client
            .put(format!("{}{path}", self.base_url))
            .json(&body)
            .send()
            .await
            .expect("put request")
    }

    pub async fn patch_json_with_session(&self, path: &str, body: serde_json::Value) -> Response {
        self.client
            .patch(format!("{}{path}", self.base_url))
            .json(&body)
            .send()
            .await
            .expect("patch request")
    }

    pub async fn delete_with_session(&self, path: &str) -> Response {
        self.client
            .delete(format!("{}{path}", self.base_url))
            .send()
            .await
            .expect("delete request")
    }

    pub async fn patch_json_with_bearer(
        &self,
        path: &str,
        body: serde_json::Value,
        token: &str,
    ) -> Response {
        self.client
            .patch(format!("{}{path}", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .json(&body)
            .send()
            .await
            .expect("patch request")
    }

    /// 本文を取らない更新を PAT で叩く（全件既読・1 件既読）。
    pub async fn patch_with_bearer(&self, path: &str, token: &str) -> Response {
        self.client
            .patch(format!("{}{path}", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .expect("bearer request")
    }

    pub async fn get_with_bearer(&self, path: &str, token: &str) -> Response {
        self.client
            .get(format!("{}{path}", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .expect("bearer request")
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    /// MCP の入口（`POST /mcp`）へ JSON-RPC を 1 件送る。
    ///
    /// セッション Cookie を持たない新しいクライアントで送る（`self.client` は Cookie を覚えている）。
    /// Cookie や別のヘッダーを付けた要求は、テスト側で `session_client()` から組み立てる。
    pub async fn mcp(&self, token: Option<&str>, body: serde_json::Value) -> Response {
        let mut request = Client::new()
            .post(format!("{}/mcp", self.base_url))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("MCP-Protocol-Version", "2025-11-25");
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        request
            .body(body.to_string())
            .send()
            .await
            .expect("mcp request")
    }

    pub async fn delete_json_with_session(&self, path: &str, body: serde_json::Value) -> Response {
        self.client
            .delete(format!("{}{path}", self.base_url))
            .json(&body)
            .send()
            .await
            .expect("delete request")
    }

    pub async fn count_connections_for_user(&self, user_id: Uuid) -> u64 {
        oauth_connections::Entity::find()
            .filter(oauth_connections::Column::UserId.eq(user_id))
            .all(&self.state.db)
            .await
            .expect("load connections")
            .len() as u64
    }

    pub async fn cleanup_user(&self, user_id: Uuid) {
        let _ = oauth_connections::Entity::delete_many()
            .filter(oauth_connections::Column::UserId.eq(user_id))
            .exec(&self.state.db)
            .await;

        let integrations = forge_integrations::Entity::find()
            .filter(forge_integrations::Column::CreatedBy.eq(user_id))
            .all(&self.state.db)
            .await
            .expect("list forge integrations for cleanup");
        for row in integrations {
            let active: forge_integrations::ActiveModel = row.into();
            active
                .delete(&self.state.db)
                .await
                .expect("cleanup forge integration");
        }

        let owned_ids: Vec<Uuid> = tenant_members::Entity::find()
            .filter(tenant_members::Column::UserId.eq(user_id))
            .filter(tenant_members::Column::Role.eq(entity::tenant_members::TenantRole::Owner))
            .all(&self.state.db)
            .await
            .expect("list owner rows for cleanup")
            .into_iter()
            .map(|member| member.tenant_id)
            .collect();
        let owned_tenants = tenants::Entity::find()
            .filter(tenants::Column::Id.is_in(owned_ids))
            .all(&self.state.db)
            .await
            .expect("list tenants for cleanup");
        for row in owned_tenants {
            let active: tenants::ActiveModel = row.into();
            active.delete(&self.state.db).await.expect("cleanup tenant");
        }

        users::Entity::delete_by_id(user_id)
            .exec(&self.state.db)
            .await
            .expect("cleanup user");
    }
}

pub struct TestResponse {
    pub status: StatusCode,
    pub body: String,
    pub set_cookie: Option<String>,
}

pub async fn insert_user(db: &DatabaseConnection, is_admin: bool, is_suspended: bool) -> TestUser {
    let id = Uuid::new_v4();
    let email = format!("integration-test-{id}@example.com");
    let password = "TestPassword123!".to_string();
    let password_hash = create_password_hash(&password).expect("password hash");

    users::ActiveModel {
        account_kind: Set(entity::users::AccountKind::Human),
        bot_tenant_id: Set(None),
        id: Set(id),
        username: Set(format!("test_{}", &id.to_string()[..8])),
        bio: Set(Some(String::new())),
        avatar_url: Set(None),
        avatar_storage_key: Set(None),
        email: Set(email.clone()),
        email_verified: Set(true),
        password_hash: Set(Some(password_hash)),
        is_admin: Set(is_admin),
        is_suspended: Set(is_suspended),
        sessions_revoked_at: Set(None),
        totp_enabled: Set(false),
        developer_mode: Set(false),
        review_auto_approve: NotSet,
        review_auto_request_changes: NotSet,
    }
    .insert(db)
    .await
    .expect("insert user");

    TestUser {
        id,
        email,
        password,
    }
}

pub async fn insert_passkey_user(
    db: &DatabaseConnection,
    email_verified: bool,
    password: Option<&str>,
) -> TestUser {
    let id = Uuid::new_v4();
    let email = format!("webauthn-test-{id}@example.com");
    let password = password.map(|p| p.to_string()).unwrap_or_default();
    let password_hash = if password.is_empty() {
        String::new()
    } else {
        create_password_hash(&password).expect("password hash")
    };

    users::ActiveModel {
        account_kind: Set(entity::users::AccountKind::Human),
        bot_tenant_id: Set(None),
        id: Set(id),
        username: Set(format!("test_{}", &id.to_string()[..8])),
        bio: Set(Some(String::new())),
        avatar_url: Set(None),
        avatar_storage_key: Set(None),
        email: Set(email.clone()),
        email_verified: Set(email_verified),
        password_hash: Set(if password_hash.is_empty() {
            None
        } else {
            Some(password_hash)
        }),
        totp_enabled: Set(false),
        developer_mode: Set(false),
        review_auto_approve: NotSet,
        review_auto_request_changes: NotSet,
        is_admin: Set(false),
        is_suspended: Set(false),
        sessions_revoked_at: Set(None),
    }
    .insert(db)
    .await
    .expect("insert user");

    TestUser {
        id,
        email,
        password,
    }
}

/// パスキーの行を DB へ直に挿す（登録フローを経ない）。2FA を満たす利用者を作る用。
pub async fn insert_passkey(db: &DatabaseConnection, user_id: Uuid) {
    passkeys::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(user_id),
        credential_id: Set(user_id.as_bytes().to_vec()),
        public_key: Set(vec![1, 2, 3]),
        aaguid: Set(None),
        sign_count: Set(0),
        name: Set("test-passkey".into()),
        last_used_at: Set(None),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await
    .expect("insert passkey");
}

pub fn secret_from_otpauth_uri(uri: &str) -> String {
    let parsed = Url::parse(uri).expect("otpauth uri");
    parsed
        .query_pairs()
        .find(|(k, _)| k == "secret")
        .map(|(_, v)| v.into_owned())
        .expect("secret query param")
}

pub fn current_totp_code(secret: &str, issuer: &str, email: &str) -> String {
    let totp = build_totp(secret, issuer, email).expect("totp");
    totp.generate_current().expect("code")
}

/// PAT を DB へ直に挿し、平文トークンを返す（発行 API を経ない）。
///
/// scopes と `allowed_project_ids` は呼び出し側が決める。scopes を `Vec<Scope>` で受けるのは、
/// 生 SQL に JSON リテラルを書くと綴り違いが実行時の 403 にしかならぬため。
/// `TestApp` を持っているなら `TestApp::insert_pat` の包み越しに呼ぶ方が短い。
pub async fn insert_personal_token_for_test(
    db: &DatabaseConnection,
    user_id: Uuid,
    tenant_ids: &[Uuid],
    secret: &str,
    scopes: Vec<Scope>,
    allowed_project_ids: Option<Vec<Uuid>>,
) -> String {
    use backend::utils::auth::{bind_personal_token_tenants, generate_personal_token};

    let (token, token_hash) = generate_personal_token(secret).expect("generate pat");
    let token_id = Uuid::new_v4();
    personal_tokens::ActiveModel {
        id: Set(token_id),
        name: Set("integration-test".into()),
        token_hash: Set(token_hash),
        token_last_four: Set(token[token.len().saturating_sub(4)..].to_string()),
        expires_at: Set(None),
        last_used_at: Set(None),
        revoked: Set(false),
        user_id: Set(user_id),
        scopes: Set(ScopeList(scopes)),
        oauth_client_id: Set(None),
        project_restricted: Set(allowed_project_ids.is_some()),
    }
    .insert(db)
    .await
    .expect("insert pat");
    bind_personal_token_tenants(db, token_id, tenant_ids)
        .await
        .expect("bind pat tenants");
    // 発行の検査を通さずに直に挿す（テナント外のプロジェクトへ結び付ける試験があるため）
    let project_ids = allowed_project_ids.unwrap_or_default();
    if !project_ids.is_empty() {
        entity::personal_token_projects::Entity::insert_many(project_ids.into_iter().map(
            |project_id| entity::personal_token_projects::ActiveModel {
                token_id: Set(token_id),
                project_id: Set(project_id),
            },
        ))
        .exec_without_returning(db)
        .await
        .expect("bind pat projects");
    }
    token
}

/// アドバイザリロックを握る（`service::drive::lock_tenant_drive` と同じ鍵で押さえる用）。
pub async fn execute_advisory_lock<C: sea_orm::ConnectionTrait>(conn: &C, key: i64) {
    common::db::execute_bound(conn, "SELECT pg_advisory_xact_lock(?)", vec![key.into()])
        .await
        .expect("advisory lock");
}

/// テストの前提を作るための生 SQL。`?` ではなく `$N` を使う（common::db のヘルパー経由）。
pub async fn execute_sql<C: sea_orm::ConnectionTrait>(
    conn: &C,
    sql: &str,
    values: Vec<sea_orm::Value>,
) {
    common::db::execute_bound(conn, sql, values)
        .await
        .expect("execute sql");
}

pub async fn insert_tenant(db: &DatabaseConnection, owner_id: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    tenants::ActiveModel {
        id: Set(id),
        display_id: Set(format!("t-{}", &id.to_string()[..8])),
        name: Set("Test Tenant".into()),
        description: Set(String::new()),
        icon_url: Set(None),
        icon_emoji: Set(None),
        icon_storage_key: Set(None),
        drive_quota_bytes: Set(None),
        require_2fa: Set(false),
        allow_public_projects: Set(false),
    }
    .insert(db)
    .await
    .expect("insert tenant");
    insert_owner_member(db, id, owner_id).await;
    id
}

/// テナントの持ち主の所属行（`Owner`）。テナントを直に INSERT する試験が一緒に入れる
pub async fn insert_owner_member(db: &DatabaseConnection, tenant_id: Uuid, owner_id: Uuid) {
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(tenant_id),
        user_id: Set(owner_id),
        role: Set(entity::tenant_members::TenantRole::Owner),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(db)
    .await
    .expect("insert owner member");
}

/// #568: プロジェクトメンバーはテナントメンバーの絞り込みなので、
/// テストが `project_members` へ直接 INSERT する場合もテナントメンバーを先に用意する。
/// 既に居る場合（オーナーも所属行を持つ）は何もしない。
pub async fn ensure_tenant_member_for_project(
    db: &DatabaseConnection,
    project_id: Uuid,
    user_id: Uuid,
) {
    let project = projects::Entity::find_by_id(project_id)
        .one(db)
        .await
        .expect("find project")
        .expect("project exists");
    let existing = tenant_members::Entity::find()
        .filter(tenant_members::Column::TenantId.eq(project.tenant_id))
        .filter(tenant_members::Column::UserId.eq(user_id))
        .one(db)
        .await
        .expect("find tenant member");
    if existing.is_some() {
        return;
    }
    tenant_members::ActiveModel {
        id: Set(Uuid::new_v4()),
        tenant_id: Set(project.tenant_id),
        user_id: Set(user_id),
        role: Set(entity::tenant_members::TenantRole::Member),
        department: Set(None),
        position: Set(None),
        team: Set(None),
    }
    .insert(db)
    .await
    .expect("insert tenant member");
}

/// プロジェクトの継承を切り、`project_members` に載せた人だけが入れる形にする。
///
/// TASK-501 より前は、メンバーを 1 人載せるとそれだけでプロジェクトが閉じた。閉じたプロジェクトを
/// 前提に書かれた試験は、メンバーを載せた後にこれを呼んで同じ形を作る。
pub async fn stop_inheriting(db: &DatabaseConnection, project_id: Uuid) {
    execute_sql(
        db,
        "UPDATE projects SET inherit_tenant_members = false WHERE id = $1",
        vec![project_id.into()],
    )
    .await;
}

/// 応答の本文を JSON として読む。
pub async fn json_body(res: Response) -> serde_json::Value {
    res.json::<serde_json::Value>().await.expect("json body")
}

/// テナントに 2 つめのプロジェクトを直接作る（プロジェクト境界の検証用）。
pub async fn insert_extra_project(app: &TestApp, tenant_id: Uuid) -> Uuid {
    let project_id = Uuid::new_v4();
    let suffix = &project_id.to_string()[..8];
    projects::ActiveModel {
        id: Set(project_id),
        name: Set("second-project".into()),
        description: Set(String::new()),
        tenant_id: Set(tenant_id),
        icon_emoji: Set(None),
        icon_url: Set(None),
        icon_storage_key: Set(None),
        key: Set(format!("Q{}", suffix.to_uppercase())),
        personal_owner_id: Set(None),
        inherit_tenant_members: Set(true),
        default_status_id: Set(None),
        default_done_status_id: Set(None),
        is_public: Set(false),
        public_attachments: Set(false),
        public_reviews: Set(false),
        auto_progress_on_done: Set(false),
    }
    .insert(&app.state.db)
    .await
    .expect("insert extra project");
    project_id
}

/// GitHub のインストール ID。同じ DB を共有する他テストと衝突しない範囲で散らす
/// （github_http が振る舞いを切り替える基準値 1_500_000_000_000 より下に収める）。
pub fn unique_installation_id() -> i64 {
    300_000_000_000_i64 + (Uuid::new_v4().as_u128() % 900_000_000_000) as i64
}

/// 書き戻しのキュー（apalis.jobs）への INSERT を、文ごとに行数で記録し始める。
/// 記録は [`take_push_insert_log`] で取り出して片付ける
pub async fn start_push_insert_log(db: &DatabaseConnection) {
    // 前の試験が途中で落ちて残した分を消してから作る（DB を共有する cargo test で連鎖して落ちないように）
    db.execute_unprepared(
        "DROP TRIGGER IF EXISTS log_push_insert ON apalis.jobs;
         DROP FUNCTION IF EXISTS log_push_insert();
         DROP TABLE IF EXISTS push_insert_log;
         CREATE TABLE push_insert_log (n bigint NOT NULL);
         CREATE FUNCTION log_push_insert() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             INSERT INTO push_insert_log
                 SELECT COUNT(*) FROM new_rows WHERE job_type = TG_ARGV[0];
             RETURN NULL;
         END $$;",
    )
    .await
    .expect("create push insert log");
    db.execute_unprepared(&format!(
        "CREATE TRIGGER log_push_insert AFTER INSERT ON apalis.jobs
         REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT
         EXECUTE FUNCTION log_push_insert('{}')",
        backend::jobs::github_issue_sync::QUEUE_NAME
    ))
    .await
    .expect("create push insert trigger");
}

/// [`start_push_insert_log`] からの書き戻しの INSERT ごとの行数（書き戻しを含まない文は除く）
pub async fn take_push_insert_log(db: &DatabaseConnection) -> Vec<i64> {
    let inserts = db
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DatabaseBackend::Postgres,
            "SELECT n FROM push_insert_log WHERE n > 0",
        ))
        .await
        .expect("read push insert log")
        .into_iter()
        .map(|row| row.try_get::<i64>("", "n").expect("n"))
        .collect();
    db.execute_unprepared(
        "DROP TRIGGER log_push_insert ON apalis.jobs;
         DROP FUNCTION log_push_insert();
         DROP TABLE push_insert_log;",
    )
    .await
    .expect("drop push insert log");
    inserts
}

/// ステータスを 1 行、API を通さずに入れる。`is_default` なら既定に向ける。完了のステータスは、
/// `is_default_done` のときと、既定の完了がまだ無いときに、既定の完了に向ける（API の作成と同じ）。
#[allow(clippy::too_many_arguments)]
pub async fn insert_status(
    db: &DatabaseConnection,
    id: Uuid,
    project_id: Uuid,
    name: &str,
    color: &str,
    position: i16,
    category: project_statuses::StatusCategory,
    is_default: bool,
    is_default_done: bool,
) -> Result<project_statuses::Model, sea_orm::DbErr> {
    let status = project_statuses::ActiveModel {
        id: Set(id),
        project_id: Set(project_id),
        name: Set(name.into()),
        color: Set(color.into()),
        position: Set(position),
        category: Set(category),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await?;
    if is_default {
        projects::Entity::update_many()
            .col_expr(projects::Column::DefaultStatusId, Expr::value(id))
            .filter(projects::Column::Id.eq(project_id))
            .exec(db)
            .await?;
    }
    if status.is_done() {
        let mut update = projects::Entity::update_many()
            .col_expr(projects::Column::DefaultDoneStatusId, Expr::value(id))
            .filter(projects::Column::Id.eq(project_id));
        if !is_default_done {
            update = update.filter(projects::Column::DefaultDoneStatusId.is_null());
        }
        update.exec(db).await?;
    }
    Ok(status)
}

/// プロジェクトにステータスを 1 件作る（`Todo` を既定、完了状態は後ろに置く）。
pub async fn create_status(
    app: &TestApp,
    tp: &TestTenantProject,
    name: &str,
    is_done: bool,
) -> Uuid {
    let response = app
        .post_json_with_session(
            &format!(
                "/v1/tenants/{}/projects/{}/statuses",
                tp.tenant_id, tp.project_id
            ),
            serde_json::json!({
                "name": name,
                "color": "#336699",
                "position": if is_done { 2 } else { 1 },
                "is_default": name == "Todo",
                "category": if is_done { "done" } else { "todo" },
            }),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "create status {name}"
    );
    let body: serde_json::Value = response.json().await.expect("status json");
    body["id"]
        .as_str()
        .expect("status id")
        .parse()
        .expect("uuid")
}

/// ログイン済みセッションでファイルをアップロードし、レスポンス JSON を返す。
pub async fn upload_drive_file(
    app: &TestApp,
    tenant_id: Uuid,
    folder_id: Option<Uuid>,
    file_name: &str,
    mime: &str,
    body: &[u8],
) -> serde_json::Value {
    let mut form = reqwest::multipart::Form::new();
    if let Some(folder_id) = folder_id {
        form = form.text("folder_id", folder_id.to_string());
    }
    form = form.part(
        "file",
        reqwest::multipart::Part::bytes(body.to_vec())
            .file_name(file_name.to_string())
            .mime_str(mime)
            .expect("mime"),
    );

    let response = app
        .client()
        .post(format!(
            "{}/v1/tenants/{tenant_id}/drive/files",
            app.base_url()
        ))
        .multipart(form)
        .send()
        .await
        .expect("upload request");
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "アップロードは成功するはず"
    );
    response.json().await.expect("upload response json")
}

pub fn file_id_of(file: &serde_json::Value) -> Uuid {
    Uuid::parse_str(file["id"].as_str().expect("id is string")).expect("id is uuid")
}

/// `watchdog` の見張り。落とすと見張りは止まる。
pub struct Watchdog(#[allow(dead_code)] std::sync::mpsc::Sender<()>);

/// 試験を OS スレッドの見張りで守る。`limit` を過ぎても落とされなければ、何を待っていたかを
/// 書いてプロセスごと落とす。
///
/// current_thread のランタイムで、失敗したジョブのリトライが休まず回り続けると、タイマーを
/// 進める番が来ず、`tokio::time::timeout` が効かない。試験の止まりが外の timeout（45 分）まで続く。
/// 正常な試験の最長（初回の schema 同期込みで 1 分余り）の三倍ほどを `limit` にすること。
pub fn watchdog(waiting_for: &'static str, limit: std::time::Duration) -> Watchdog {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if rx.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            eprintln!("watchdog: {waiting_for} が {limit:?} を過ぎても終わらぬ。試験を落とす");
            std::process::exit(1);
        }
    });
    Watchdog(tx)
}

/// GitHub の連携行を DB へ直に入れる。トークンの列はジョブが毎回取り直すので中身は使われない
pub async fn insert_github_integration(
    db: &sea_orm::DatabaseConnection,
    project_id: Uuid,
    installation_id: i64,
    repo_owner: &str,
    repo_name: &str,
    created_by: Uuid,
) -> forge_integrations::Model {
    let now = chrono::Utc::now().into();
    service::forge::integration::insert_github(
        db,
        project_id,
        installation_id,
        repo_owner,
        repo_name,
        "unused".into(),
        now,
        created_by,
        now,
    )
    .await
    .expect("insert github integration")
}

/// リポジトリの行（`forge_repositories`）を、無ければ作って `id` を返す
pub async fn ensure_forge_repository(
    db: &sea_orm::DatabaseConnection,
    project_id: Uuid,
    host: &str,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
) -> Uuid {
    service::forge::repository::ensure(
        db,
        project_id,
        &service::forge::events::ForgeRepo {
            host: host.into(),
            host_url: host_url.into(),
            repo_owner: repo_owner.into(),
            repo_name: repo_name.into(),
        },
    )
    .await
    .expect("ensure forge repository")
}

/// ラウンドが指す PR 行の `id`。無ければ `state = unknown` で作る（起票と同じ形）。
/// 連携の無いプロジェクトのラウンドは 4 つの値を空文字で渡す
pub async fn review_pull_request(
    db: &sea_orm::DatabaseConnection,
    project_id: Uuid,
    host: &str,
    host_url: &str,
    owner: &str,
    name: &str,
    number: i32,
) -> Uuid {
    service::reviews::ensure_pull_request_row(
        db,
        project_id,
        &service::reviews::RepoRef {
            host: host.into(),
            host_url: host_url.into(),
            owner: owner.into(),
            name: name.into(),
        },
        number,
    )
    .await
    .expect("ensure pull request row")
}

/// リポジトリの行。連携行や PR 行が指す名前を確かめるときに使う
pub async fn forge_repository(
    db: &sea_orm::DatabaseConnection,
    id: Uuid,
) -> entity::forge_repositories::Model {
    entity::forge_repositories::Entity::find_by_id(id)
        .one(db)
        .await
        .expect("query forge repository")
        .expect("forge repository row")
}

/// GitLab の連携行を DB へ直に入れる。`repo_owner` は入れ子の group を含みうる
pub async fn insert_gitlab_integration(
    db: &sea_orm::DatabaseConnection,
    project_id: Uuid,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    repo_id: i64,
    created_by: Uuid,
) -> forge_integrations::Model {
    let repository_id =
        ensure_forge_repository(db, project_id, "gitlab", host_url, repo_owner, repo_name).await;
    forge_integrations::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        host: Set("gitlab".into()),
        host_url: Set(host_url.into()),
        installation_id: Set(None),
        repository_id: Set(repository_id),
        access_token_enc: Set(None),
        token_expires_at: Set(None),
        repo_id: Set(Some(repo_id)),
        webhook_id: Set(Some(repo_id + 1)),
        webhook_secret_enc: Set(Some("unused".into())),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await
    .expect("insert gitlab integration")
}

/// Forgejo の連携行を DB へ直に入れる
pub async fn insert_forgejo_integration(
    db: &sea_orm::DatabaseConnection,
    project_id: Uuid,
    host_url: &str,
    repo_owner: &str,
    repo_name: &str,
    repo_id: i64,
    created_by: Uuid,
) -> forge_integrations::Model {
    let repository_id =
        ensure_forge_repository(db, project_id, "forgejo", host_url, repo_owner, repo_name).await;
    forge_integrations::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        host: Set("forgejo".into()),
        host_url: Set(host_url.into()),
        installation_id: Set(None),
        repository_id: Set(repository_id),
        access_token_enc: Set(None),
        token_expires_at: Set(None),
        repo_id: Set(Some(repo_id)),
        webhook_id: Set(Some(repo_id + 1)),
        webhook_secret_enc: Set(Some("unused".into())),
        created_by: Set(created_by),
        created_at: Set(chrono::Utc::now().into()),
    }
    .insert(db)
    .await
    .expect("insert forgejo integration")
}

/// 「完了時に進捗を 100% にする」（`projects.auto_progress_on_done`）を DB で直接切り替える
pub async fn set_auto_progress(db: &DatabaseConnection, project_id: Uuid, on: bool) {
    execute_sql(
        db,
        "UPDATE projects SET auto_progress_on_done = $2 WHERE id = $1",
        vec![project_id.into(), on.into()],
    )
    .await;
}

/// タスクの進捗と退避（`progress_before_done`）を DB で直接入れる
pub async fn set_progress(db: &DatabaseConnection, task_id: Uuid, now: i16, saved: Option<i16>) {
    execute_sql(
        db,
        "UPDATE tasks SET progress_pct = $2, progress_before_done = $3 WHERE id = $1",
        vec![task_id.into(), now.into(), saved.into()],
    )
    .await;
}

/// タスクの (進捗, 退避)
pub async fn progress_of(db: &DatabaseConnection, task_id: Uuid) -> (i16, Option<i16>) {
    let task = entity::tasks::Entity::find_by_id(task_id)
        .one(db)
        .await
        .expect("query task")
        .expect("task row");
    (task.progress_pct, task.progress_before_done)
}
