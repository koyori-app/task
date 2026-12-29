//! Sentry の初期化と、tracing・HTTP レイヤーへの組み込み。

use std::any::Any;
use std::backtrace::Backtrace;
use std::borrow::Cow;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::sync::LazyLock;

use axum::{Router, body::Body, http::Request, middleware};
use common::error::SENTRY_CAPTURED_LOG_TARGET;
use common::settings::Settings;
use handler::middlewares::sentry_context::scrub_request;
use regex::Regex;
use sentry::integrations::tower::{NewSentryLayer, SentryHttpLayer};
use sentry::integrations::tracing::{BreadcrumbLayer, ErrorLayer, SpanLayer};
use sentry::protocol::{Breadcrumb, Context, Event, Exception, Mechanism, Value};
use tower::ServiceBuilder;
use tracing::{Level, Metadata, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{LevelFilter, filter_fn};
use tracing_subscriber::registry::LookupSpan;

/// apalis の `.enable_tracing()` が出すイベントの target の接頭辞
const APALIS_TRACE_TARGET_PREFIX: &str = "apalis::layers::tracing";

const FILTERED: &str = "[Filtered]";

/// 名前にこれを含むキーの値は機微として扱う（`set-cookie` は `cookie` に含まれる）
const SENSITIVE_KEYS: &str = "token|secret|password|passwd|authorization|cookie|api[_-]?key|access[_-]?key|private[_-]?key|credential|session";

static SENSITIVE_KEY_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){SENSITIVE_KEYS}")).unwrap());

/// 文字列の中の機微な値を伏せる規則。上から順に適用する。
static TEXT_SCRUBBERS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    let rule = |pattern: String, replacement: String| (Regex::new(&pattern).unwrap(), replacement);
    vec![
        // JSON の本文や Rust の Debug 表示: `"access_token":"..."` `token: "..."` `token="..."`
        rule(
            format!(r#"(?i)("?[\w-]*(?:{SENSITIVE_KEYS})[\w-]*"?\s*[:=]\s*)"(?:[^"\\]|\\.)*""#),
            format!(r#"${{1}}"{FILTERED}""#),
        ),
        // 文字列に埋め込まれてエスケープされた JSON: `\"access_token\":\"...\"`
        rule(
            format!(
                r#"(?i)(\\"[\w-]*(?:{SENSITIVE_KEYS})[\w-]*\\"\s*:\s*)\\"(?:[^"\\]|\\[^"])*\\""#
            ),
            format!(r#"${{1}}\"{FILTERED}\""#),
        ),
        // ヘッダー行は値の形が決まらない（GitHub の `Authorization: token ...` など）ので行末まで
        rule(
            r"(?i)\b(proxy-authorization|authorization|set-cookie|cookie)\s*:[^\r\n]*".to_owned(),
            format!("$1: {FILTERED}"),
        ),
        rule(
            r"(?i)\b(bearer|basic)\s+[A-Za-z0-9\-._~+/]+=*".to_owned(),
            format!("$1 {FILTERED}"),
        ),
        // メールのリンクや OAuth のコールバックに載る資格（`?token=...` `&code=...` など）
        rule(
            format!(r#"(?i)([?&](?:code|state)|[\w-]*(?:{SENSITIVE_KEYS})[\w-]*)=[^&\s"']+"#),
            format!("$1={FILTERED}"),
        ),
        rule(
            r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}".to_owned(),
            FILTERED.to_owned(),
        ),
    ]
});

/// DSN が設定されているときの Sentry の設定。未設定・空なら `None`（初期化せず、何も送らない）。
pub fn client_options(
    settings: &Settings,
) -> Result<Option<sentry::ClientOptions>, sentry::types::ParseDsnError> {
    let Some(dsn) = settings
        .sentry_dsn
        .as_deref()
        .map(str::trim)
        .filter(|dsn| !dsn.is_empty())
    else {
        return Ok(None);
    };
    // `ClientOptions` は non_exhaustive で、構造体の式では作れない。builder で組み、DSN は
    // 不正なら panic する `dsn()` ではなくフィールドへ入れて、parse の失敗を呼び元へ返す
    let mut options = sentry::ClientOptions::new()
        .maybe_release(sentry::release_name!())
        // 未設定でも 0.0 を明示する（`Disabled` ではなく固定率）。親の標本化の判断は引き継ぐ
        .traces_sample_rate(settings.traces_sample_rate())
        // 本番既定は false。必要時のみ環境変数で opt-in 推奨
        .send_default_pii(false)
        .before_send(|mut event| {
            scrub_event(&mut event);
            Some(event)
        })
        .before_breadcrumb(|mut breadcrumb| {
            scrub_breadcrumb(&mut breadcrumb);
            Some(breadcrumb)
        });
    options.dsn = Some(dsn.parse()?);
    options.environment = settings
        .rust_env
        .as_deref()
        .map(str::trim)
        .filter(|env| !env.is_empty())
        .map(|env| Cow::Owned(env.to_owned()));
    Ok(Some(options))
}

/// 実行時に組み立てられた panic の文言の代わりに出す固定の文
pub const PANIC_MESSAGE_WITHHELD: &str = "<panic message withheld>";

/// コンパイル時に決まる文言（`&'static str`）だけを返す。ほかは固定の文にする。
/// `format!` された文言（`String`）には宛先などの実行時の値が混ざりうる
pub fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&'static str>()
        .copied()
        .unwrap_or(PANIC_MESSAGE_WITHHELD)
}

/// 本番の起動の入口。panic フックを置いてから、ランタイムを作って `body` を走らせる。
///
/// 起動時の panic も伏せるため、ランタイムを作る前にフックを置く（`#[tokio::main]` は本体より先に
/// ランタイムを作る）。panic フックの持ち主はここだけにする（Sentry の panic 連携は入れていない）。
/// `main` と、フックを確かめる試験の子プロセスだけが呼ぶ
pub fn run_with_panic_hook<F: Future>(body: F) -> std::io::Result<F::Output> {
    std::panic::set_hook(Box::new(report_panic));
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(body))
}

/// panic を標準エラーに 1 行、Sentry に 1 件で報告する。出すのは場所・スレッド名・
/// スタックトレースと [`panic_message`] の文で、std の既定のフックは呼ばない（文言を出すため）。
/// `tracing::error!` も使わない（`ErrorLayer` が Sentry の 2 件目を作るため）
pub fn report_panic(info: &PanicHookInfo<'_>) {
    let message = panic_message(info.payload());
    let location = info
        .location()
        .map_or_else(|| "<unknown>".to_owned(), ToString::to_string);
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("<unnamed>");
    // フックの中で panic すると abort になるので、書き込みの失敗は無視する
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "thread '{name}' panicked at {location}: {message}");
    // std の既定のフックと同じく `RUST_BACKTRACE` だけで決める（`Backtrace::capture` は
    // `RUST_LIB_BACKTRACE` を優先するので使わない）
    if std::env::var_os("RUST_BACKTRACE").is_some_and(|v| v != "0") {
        let _ = writeln!(stderr, "{}", Backtrace::force_capture());
    }
    drop(stderr);

    // Sentry の panic 連携と同じ形のイベント。クライアントが無ければ何もしない
    sentry::Hub::with_active(|hub| {
        // スレッド名は例外にひも付けたスレッドとして載せる
        let thread = sentry::integrations::backtrace::current_thread(false);
        hub.capture_event(Event {
            exception: vec![Exception {
                ty: "panic".into(),
                thread_id: thread.id.clone(),
                mechanism: Some(Mechanism {
                    ty: "panic".into(),
                    handled: Some(false),
                    ..Default::default()
                }),
                value: Some(format!("{message} at {location}")),
                stacktrace: sentry::integrations::backtrace::current_stacktrace(),
                ..Default::default()
            }]
            .into(),
            threads: vec![thread].into(),
            level: sentry::Level::Fatal,
            ..Default::default()
        });
        if let Some(client) = hub.client() {
            client.flush(None);
        }
    });
}

/// Sentry を初期化済みか。未初期化なら送り先が無いので、レイヤーを積まずコストをなくす。
fn is_enabled() -> bool {
    sentry::Hub::current().client().is_some()
}

/// tracing の info 以上の span を transaction・span に、error をイベントに、warn / info を
/// ブレッドクラムにする。structured log としては送らない（`LogLayer` を積まない）。
/// Sentry を初期化していなければ `None`（レイヤーを積まない）。
///
/// sentry 0.49 で非推奨になった `SentryLayer`（上と同じ選び方を一つにまとめていた）を、
/// 個別のレイヤーと level の絞りに分けた形。
pub fn tracing_layer<S>() -> Option<Vec<Box<dyn Layer<S> + Send + Sync>>>
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    is_enabled().then(|| {
        vec![
            SpanLayer::new().with_filter(LevelFilter::INFO).boxed(),
            BreadcrumbLayer::new()
                .with_filter(filter_fn(|metadata| {
                    metadata.is_event()
                        && matches!(*metadata.level(), Level::WARN | Level::INFO)
                        && !is_ignored_target(metadata)
                }))
                .boxed(),
            ErrorLayer::new()
                .with_filter(filter_fn(|metadata| {
                    metadata.is_event()
                        && *metadata.level() == Level::ERROR
                        && !is_ignored_target(metadata)
                }))
                .boxed(),
        ]
    })
}

/// Sentry へ送らぬ event の target。AppError は capture_anyhow で送信済み。ジョブの失敗は
/// 試行ごとに出るうえエラー文に宛先が混ざるので送らず、最終的な失敗を job::failure_report が送る
fn is_ignored_target(metadata: &Metadata<'_>) -> bool {
    let target = metadata.target();
    target == SENTRY_CAPTURED_LOG_TARGET || target.starts_with(APALIS_TRACE_TARGET_PREFIX)
}

/// リクエストごとの Hub・トランザクションを張る。外側から順に
/// `NewSentryLayer` → `SentryHttpLayer` → `scrub_request`。
/// Sentry を初期化していなければ何も足さない。
pub fn with_request_tracking(router: Router) -> Router {
    if !is_enabled() {
        return router;
    }
    router.layer(
        ServiceBuilder::new()
            .layer(NewSentryLayer::<Request<Body>>::new_from_top())
            .layer(SentryHttpLayer::new().enable_transaction())
            .layer(middleware::from_fn(scrub_request)),
    )
}

fn scrub_text(text: &str) -> Option<String> {
    let mut scrubbed = Cow::Borrowed(text);
    for (pattern, replacement) in TEXT_SCRUBBERS.iter() {
        if let Cow::Owned(replaced) = pattern.replace_all(&scrubbed, replacement.as_str()) {
            scrubbed = Cow::Owned(replaced);
        }
    }
    match scrubbed {
        Cow::Owned(replaced) if replaced != text => Some(replaced),
        _ => None,
    }
}

fn scrub_string(text: &mut String) {
    if let Some(scrubbed) = scrub_text(text) {
        *text = scrubbed;
    }
}

fn scrub_value(value: &mut Value) {
    match value {
        Value::String(text) => scrub_string(text),
        Value::Array(items) => items.iter_mut().for_each(scrub_value),
        Value::Object(map) => scrub_fields(map.iter_mut()),
        _ => {}
    }
}

/// キーが機微なら値を形によらず丸ごと伏せ、それ以外は値の中を見る
fn scrub_fields<'a>(fields: impl Iterator<Item = (&'a String, &'a mut Value)>) {
    for (key, value) in fields {
        if SENSITIVE_KEY_PATTERN.is_match(key) {
            *value = Value::String(FILTERED.to_owned());
        } else {
            scrub_value(value);
        }
    }
}

fn scrub_breadcrumb(breadcrumb: &mut Breadcrumb) {
    if let Some(message) = breadcrumb.message.as_mut() {
        scrub_string(message);
    }
    scrub_fields(breadcrumb.data.iter_mut());
}

/// ログのメッセージやフィールドに混ざったメールアドレスと資格を伏せる。
/// エラー文は SMTP の応答や外部 API の本文を含むことがあり、書く側では防ぎ切れない。
fn scrub_event(event: &mut Event<'static>) {
    if let Some(message) = event.message.as_mut() {
        scrub_string(message);
    }
    if let Some(logentry) = event.logentry.as_mut() {
        scrub_string(&mut logentry.message);
        logentry.params.iter_mut().for_each(scrub_value);
    }
    for exception in event.exception.values.iter_mut() {
        if let Some(value) = exception.value.as_mut() {
            scrub_string(value);
        }
    }
    for (key, value) in event.tags.iter_mut() {
        if SENSITIVE_KEY_PATTERN.is_match(key) {
            *value = FILTERED.to_owned();
        } else {
            scrub_string(value);
        }
    }
    scrub_fields(event.extra.iter_mut());
    for context in event.contexts.values_mut() {
        if let Context::Other(fields) = context {
            scrub_fields(fields.iter_mut());
        }
    }
    event
        .breadcrumbs
        .values
        .iter_mut()
        .for_each(scrub_breadcrumb);
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, routing::get};
    use common::error::AppError;
    use sentry::Envelope;
    use sentry::protocol::{EnvelopeItem, Map};
    use std::sync::Arc;
    use tower::ServiceExt;
    use tracing_subscriber::layer::SubscriberExt;

    fn settings(dsn: Option<&str>) -> Settings {
        let mut settings: Settings = serde_json::from_value(serde_json::json!({
            "database_url": "",
            "redis_url": "",
            "smtp_host": "",
            "smtp_port": 0,
            "smtp_username": "",
            "smtp_password": "",
            "smtp_from": "",
            "email_verification_app_url": "http://localhost:3000",
            "personal_token_secret": "",
            "recovery_code_secret": "",
            "totp_encryption_key": "",
        }))
        .unwrap();
        settings.sentry_dsn = dsn.map(str::to_owned);
        settings
    }

    /// tracing の Sentry レイヤーを積んだ購読者の下で `run` を実行し、送られたものを返す
    fn captured_events(run: impl FnOnce()) -> Vec<Event<'static>> {
        sentry::test::with_captured_events(|| {
            let subscriber = tracing_subscriber::registry().with(tracing_layer());
            tracing::subscriber::with_default(subscriber, run);
        })
    }

    #[test]
    fn panic_message_keeps_only_compile_time_text() {
        let payload = |f: fn()| std::panic::catch_unwind(f).unwrap_err();
        let secret = "secret@example.com";

        let constant = payload(|| panic!("static text"));
        assert_eq!(panic_message(&*constant), "static text");
        let formatted =
            payload(|| panic!("{} exploded", std::hint::black_box("secret@example.com")));
        assert!(formatted.downcast_ref::<String>().unwrap().contains(secret));
        assert_eq!(panic_message(&*formatted), PANIC_MESSAGE_WITHHELD);
        let other = payload(|| std::panic::panic_any(42u8));
        assert_eq!(panic_message(&*other), PANIC_MESSAGE_WITHHELD);
    }

    #[test]
    fn unset_or_empty_dsn_does_not_initialize() {
        assert!(client_options(&settings(None)).unwrap().is_none());
        // docker-compose の `${SENTRY_DSN:-}` は未設定を空文字で渡す
        assert!(client_options(&settings(Some(""))).unwrap().is_none());
    }

    #[test]
    fn invalid_dsn_is_an_error() {
        assert!(client_options(&settings(Some("not-a-dsn"))).is_err());
    }

    #[test]
    fn options_carry_environment_and_sample_rate() {
        let mut settings = settings(Some("https://public@sentry.example.com/1"));
        settings.rust_env = Some("production".into());
        settings.sentry_traces_sample_rate = Some(0.5);

        let options = client_options(&settings).unwrap().unwrap();

        assert_eq!(options.environment.as_deref(), Some("production"));
        assert!(matches!(
            options.traces_sampling_strategy,
            sentry::TracesSamplingStrategy::FixedRate(rate) if rate == 0.5
        ));
        assert!(!options.send_default_pii);
    }

    #[test]
    fn unset_sample_rate_is_an_explicit_zero_rate_not_disabled() {
        let options = client_options(&settings(Some("https://public@sentry.example.com/1")))
            .unwrap()
            .unwrap();

        assert!(matches!(
            options.traces_sampling_strategy,
            sentry::TracesSamplingStrategy::FixedRate(rate) if rate == 0.0
        ));
        assert_eq!(options.environment, None);
    }

    #[test]
    fn tracing_layer_is_added_only_with_a_client() {
        assert!(tracing_layer::<tracing_subscriber::Registry>().is_none());
        sentry::test::with_captured_events(|| {
            assert!(tracing_layer::<tracing_subscriber::Registry>().is_some());
        });
    }

    #[test]
    fn request_tracking_passes_through_without_a_client() {
        let outer = sentry::Hub::current();
        assert!(outer.client().is_none());
        let router = with_request_tracking(Router::new().route(
            "/ok",
            get(move || {
                let outer = outer.clone();
                async move {
                    // レイヤーが積まれていれば、リクエストごとの別の Hub になる
                    assert!(Arc::ptr_eq(&outer, &sentry::Hub::current()));
                    StatusCode::NO_CONTENT
                }
            }),
        ));

        let request = Request::builder().uri("/ok").body(Body::empty()).unwrap();
        let response = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(router.oneshot(request))
            .unwrap();

        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    #[test]
    fn request_tracking_binds_a_request_hub_with_a_client() {
        let events = sentry::test::with_captured_events(|| {
            let outer = sentry::Hub::current();
            let router = with_request_tracking(Router::new().route(
                "/hub",
                get(move || {
                    let outer = outer.clone();
                    async move {
                        if Arc::ptr_eq(&outer, &sentry::Hub::current()) {
                            StatusCode::CONFLICT
                        } else {
                            StatusCode::NO_CONTENT
                        }
                    }
                }),
            ));
            let request = Request::builder().uri("/hub").body(Body::empty()).unwrap();
            let response = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(router.oneshot(request))
                .unwrap();
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
        });
        assert!(events.is_empty());
    }

    #[test]
    fn errors_become_events_and_lower_levels_become_breadcrumbs() {
        let events = captured_events(|| {
            tracing::info!("info crumb");
            tracing::warn!("warn crumb");
            tracing::debug!("debug ignored");
            tracing::error!("error event");
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].message.as_deref(), Some("error event"));
        let crumbs: Vec<_> = events[0]
            .breadcrumbs
            .iter()
            .filter_map(|crumb| crumb.message.as_deref())
            .collect();
        assert_eq!(crumbs, ["info crumb", "warn crumb"]);
    }

    #[test]
    fn app_error_is_sent_once_through_the_layer() {
        use axum::response::IntoResponse;

        let events = captured_events(|| {
            let _ = AppError::Internal(anyhow::anyhow!("boom")).into_response();
        });

        assert_eq!(events.len(), 1);
        assert!(events[0].message.is_none());
        assert_eq!(events[0].exception.len(), 1);
    }

    #[test]
    fn apalis_trace_events_are_not_sent() {
        let events = captured_events(|| {
            tracing::error!(
                target: "apalis::layers::tracing::on_failure",
                result = "550 <victim@example.com>",
                "task.failed"
            );
        });

        assert!(events.is_empty());
    }

    /// `tracing_layer` の下で `run` を実行し、Sentry へ送られた封筒を返す（transaction も送る設定）
    fn layer_envelopes(run: impl FnOnce()) -> Vec<Envelope> {
        sentry::test::with_captured_envelopes_options(
            || {
                let subscriber = tracing_subscriber::registry().with(tracing_layer());
                tracing::subscriber::with_default(subscriber, run);
            },
            sentry::ClientOptions::new().traces_sample_rate(1.0),
        )
    }

    #[test]
    fn only_error_events_and_transactions_leave_the_process() {
        let envelopes = layer_envelopes(|| {
            tracing::info!("info crumb");
            tracing::warn!("warn crumb");
            tracing::debug!("debug ignored");
            tracing::info_span!("work").in_scope(|| tracing::info!("crumb in span"));
            tracing::debug_span!("hidden").in_scope(|| {});
            tracing::error!("error event");
        });

        // info・warn のログは breadcrumb にするだけで、structured log や metric としては送らない
        let items: Vec<_> = envelopes.iter().flat_map(Envelope::items).collect();
        assert!(
            items
                .iter()
                .all(|item| matches!(item, EnvelopeItem::Event(_) | EnvelopeItem::Transaction(_))),
            "{items:?}"
        );
        let events: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                EnvelopeItem::Event(event) => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].message.as_deref(), Some("error event"));
        let crumbs: Vec<_> = events[0]
            .breadcrumbs
            .iter()
            .filter_map(|crumb| crumb.message.as_deref())
            .collect();
        // span の中の breadcrumb は、その span の scope の中にだけ残り、span の外の error には載らない
        assert_eq!(crumbs, ["info crumb", "warn crumb"]);
        // info 以上の span だけが transaction になる
        let transactions: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                EnvelopeItem::Transaction(transaction) => transaction.name.as_deref(),
                _ => None,
            })
            .collect();
        assert_eq!(transactions, ["work"]);
    }

    #[test]
    fn ignored_targets_leave_no_breadcrumbs() {
        let events = captured_events(|| {
            tracing::info!(target: "apalis::layers::tracing::on_request", "apalis crumb");
            tracing::warn!(target: SENTRY_CAPTURED_LOG_TARGET, "captured crumb");
            tracing::info!("kept crumb");
            tracing::error!("error event");
        });

        assert_eq!(events.len(), 1);
        let crumbs: Vec<_> = events[0]
            .breadcrumbs
            .iter()
            .filter_map(|crumb| crumb.message.as_deref())
            .collect();
        assert_eq!(crumbs, ["kept crumb"]);
    }

    #[test]
    fn scrub_text_hides_emails_and_credentials() {
        let scrubbed = scrub_text(
            "550 <victim@example.com> https://a.test/cb?code=abc&state=def token=ghi \
             access_token=jkl password=mno",
        )
        .unwrap();

        for secret in ["victim@", "abc", "def", "ghi", "jkl", "mno"] {
            assert!(!scrubbed.contains(secret), "{scrubbed}");
        }
        assert_eq!(scrub_text("status code 500"), None);
    }

    /// `SECRET` が伏せられ、機微でない部分が残ることを確かめる
    fn assert_scrubbed(text: &str, kept: &str) {
        let scrubbed = scrub_text(text).unwrap_or_else(|| panic!("not scrubbed: {text}"));
        assert!(!scrubbed.contains("SECRET"), "{scrubbed}");
        assert!(scrubbed.contains(FILTERED), "{scrubbed}");
        assert!(scrubbed.contains(kept), "{scrubbed}");
    }

    #[test]
    fn scrub_text_hides_json_bodies() {
        assert_scrubbed(
            r#"github: {"login":"octocat","access_token":"SECRET"}"#,
            r#""login":"octocat""#,
        );
        assert_scrubbed(
            r#"{"Client_Secret" : "SEC\"RET SECRET", "id": 1}"#,
            r#""id": 1"#,
        );
        assert_scrubbed(r#"{"x-api-key":"SECRET"}"#, "x-api-key");
        assert_scrubbed(r#"{"private_key":"SECRET"}"#, "private_key");
        assert_scrubbed(r#"{"session_id":"SECRET"}"#, "session_id");
    }

    #[test]
    fn scrub_text_hides_escaped_json_and_debug_output() {
        assert_scrubbed(
            r#"body: "{\"refresh_token\":\"SECRET\",\"login\":\"octocat\"}""#,
            r#"\"login\":\"octocat\""#,
        );
        assert_scrubbed(
            r#"Credentials { password: "SECRET", login: "octocat" }"#,
            "octocat",
        );
    }

    #[test]
    fn scrub_text_hides_authorization_schemes() {
        assert_scrubbed("sent with Bearer SECRET.abc-_~+/== failed", "failed");
        assert_scrubbed("basic U0VDUkVUSECRET== rejected", "rejected");
        assert_scrubbed("Authorization: token SECRET\nAccept: json", "Accept: json");
        assert_scrubbed("Proxy-Authorization: Digest SECRET", "Proxy-Authorization");
    }

    #[test]
    fn scrub_text_hides_cookie_headers() {
        assert_scrubbed(
            "Cookie: session=SECRET; other=SECRET\r\nAccept: json",
            "Accept: json",
        );
        assert_scrubbed(
            "set-cookie: session=SECRET; Path=/; HttpOnly\nserver: x",
            "server: x",
        );
    }

    #[test]
    fn scrub_text_hides_key_value_pairs() {
        assert_scrubbed("https://a.test/cb?code=SECRET&state=SECRET&x=1", "x=1");
        assert_scrubbed("token=SECRET next", "next");
        assert_scrubbed("api_key=SECRET next", "next");
        assert_scrubbed("session=SECRET next", "next");
    }

    #[test]
    fn scrub_text_keeps_ordinary_messages() {
        for text in [
            "status code 500",
            "connection refused: tcp connect error",
            r#"{"login":"octocat","id":1}"#,
        ] {
            assert_eq!(scrub_text(text), None, "{text}");
        }
    }

    #[test]
    fn scrub_fields_hides_whole_values_under_sensitive_keys() {
        let mut value = serde_json::json!({
            "token": "SECRET",
            "Authorization": ["SECRET"],
            "SET-COOKIE": { "value": "SECRET" },
            "api_key": 12345,
            "nested": { "list": [{ "refresh_token": "SECRET", "login": "octocat" }] },
            "count": 3,
        });

        scrub_value(&mut value);

        assert_eq!(
            value,
            serde_json::json!({
                "token": FILTERED,
                "Authorization": FILTERED,
                "SET-COOKIE": FILTERED,
                "api_key": FILTERED,
                "nested": { "list": [{ "refresh_token": FILTERED, "login": "octocat" }] },
                "count": 3,
            })
        );
    }

    #[test]
    fn scrub_covers_top_level_fields_of_events_and_breadcrumbs() {
        let mut event = Event::default();
        event.tags.insert("session".into(), "SECRET".into());
        event.extra.insert("token".into(), "SECRET".into());
        event.contexts.insert(
            "Rust Tracing Fields".into(),
            Context::Other(Map::from_iter([("password".to_owned(), "SECRET".into())])),
        );
        event.breadcrumbs.values.push(Breadcrumb {
            data: Map::from_iter([("cookie".to_owned(), "SECRET".into())]),
            ..Default::default()
        });

        scrub_event(&mut event);

        let rendered = serde_json::to_string(&event).unwrap();
        assert!(!rendered.contains("SECRET"), "{rendered}");
    }

    #[test]
    fn scrub_event_reaches_every_text_field() {
        let secret = "victim@example.com";
        let mut event = Event {
            message: Some(secret.into()),
            ..Default::default()
        };
        event.exception.values.push(sentry::protocol::Exception {
            value: Some(secret.into()),
            ..Default::default()
        });
        event.tags.insert("tag".into(), secret.into());
        event.extra.insert("extra".into(), secret.into());
        event.contexts.insert(
            "Rust Tracing Fields".into(),
            Context::Other(Map::from_iter([(
                "nested".to_owned(),
                serde_json::json!({ "list": [secret] }),
            )])),
        );
        event.breadcrumbs.values.push(Breadcrumb {
            message: Some(secret.into()),
            data: Map::from_iter([("email".to_owned(), secret.into())]),
            ..Default::default()
        });

        scrub_event(&mut event);

        let rendered = serde_json::to_string(&event).unwrap();
        assert!(!rendered.contains(secret), "{rendered}");
    }

    async fn failing_handler() -> Result<(), AppError> {
        handler::middlewares::sentry_context::set_user(uuid::Uuid::nil());
        handler::middlewares::sentry_context::set_tenant(uuid::Uuid::max());
        Err(AppError::Internal(anyhow::anyhow!("boom")))
    }

    fn request_envelopes() -> Vec<Envelope> {
        sentry::test::with_captured_envelopes_options(
            || {
                let router = with_request_tracking(
                    Router::new().route("/v1/share/{token}", get(failing_handler)),
                );
                let request = Request::builder()
                    .uri("/v1/share/pathSECRET?token=querySECRET")
                    .header("host", "api.example.com")
                    .header("cookie", "session=cookieSECRET")
                    .header("x-github-select-token", "headerSECRET")
                    .body(Body::empty())
                    .unwrap();
                let response = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(router.oneshot(request))
                    .unwrap();
                assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            },
            sentry::ClientOptions::new().traces_sample_rate(1.0),
        )
    }

    #[test]
    fn request_is_tracked_without_leaking_credentials() {
        let envelopes = request_envelopes();

        let mut event = None;
        let mut transaction = None;
        for envelope in &envelopes {
            for item in envelope.items() {
                match item {
                    EnvelopeItem::Event(found) => event = Some(found.clone()),
                    EnvelopeItem::Transaction(found) => transaction = Some(found.clone()),
                    _ => {}
                }
            }
        }
        let event = event.expect("error event");
        let transaction = transaction.expect("transaction");

        assert_eq!(
            transaction.name.as_deref(),
            Some("GET /v1/share/{token}"),
            "matched path should name the transaction"
        );
        for rendered in [
            serde_json::to_string(&event).unwrap(),
            serde_json::to_string(&transaction).unwrap(),
        ] {
            assert!(!rendered.contains("SECRET"), "{rendered}");
        }

        let user = event.user.as_ref().expect("user");
        assert_eq!(
            user.id.as_deref(),
            Some(uuid::Uuid::nil().to_string().as_str())
        );
        assert_eq!(user.email, None);
        assert_eq!(
            event.tags.get("tenant_id").map(String::as_str),
            Some(uuid::Uuid::max().to_string().as_str())
        );
    }

    #[test]
    fn scope_does_not_leak_between_requests() {
        let envelopes = sentry::test::with_captured_envelopes(|| {
            let router =
                with_request_tracking(Router::new().route("/authed", get(failing_handler)).route(
                    "/anonymous",
                    get(|| async { Err::<(), _>(AppError::Internal(anyhow::anyhow!("boom"))) }),
                ));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            for uri in ["/authed", "/anonymous"] {
                let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
                runtime.block_on(router.clone().oneshot(request)).unwrap();
            }
        });

        let events: Vec<_> = envelopes
            .iter()
            .flat_map(Envelope::items)
            .filter_map(|item| match item {
                EnvelopeItem::Event(event) => Some(event),
                _ => None,
            })
            .collect();
        assert_eq!(events.len(), 2);
        assert!(events[0].user.is_some());
        assert!(events[1].user.is_none());
        assert!(!events[1].tags.contains_key("tenant_id"));
    }
}
