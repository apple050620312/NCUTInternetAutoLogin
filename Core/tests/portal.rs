use axum::{
    extract::{Form, OriginalUri, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Router,
};
use ncut_core::{Engine, LoginBackoff, Status};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Clone)]
struct Fixture {
    mode: &'static str,
    port: u16,
    online: Arc<AtomicBool>,
    visits: Arc<AtomicUsize>,
    submitted: Arc<AtomicBool>,
    keepalive_visits: Arc<AtomicUsize>,
    verification_attempts: Arc<AtomicUsize>,
    discovery_visits: Arc<AtomicUsize>,
    discovery_available: Arc<AtomicBool>,
}

impl Fixture {
    fn campus_form(&self) -> bool {
        matches!(
            self.mode,
            "direct"
                | "campus_http"
                | "campus_js"
                | "foreign_redirect"
                | "windows_fallback"
                | "stale_http"
                | "stale_js"
                | "stale_html"
                | "cached"
        )
    }
}

async fn connectivity(State(state): State<Fixture>, headers: HeaderMap) -> Response {
    assert_eq!(headers["accept"], "application/dns-json");
    assert!(!headers.contains_key("cookie"));
    if !state.online.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if state.mode == "direct"
        && state.submitted.load(Ordering::SeqCst)
        && state.verification_attempts.fetch_add(1, Ordering::SeqCst) < 2
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let reply = r#"{"Status":0,"Question":[{"name":"example.com","type":1}]}"#;
    match state.mode {
        "doh_wrong_type" => reply.into_response(),
        "doh_invalid_json" => ([("content-type", "application/dns-json")], "{").into_response(),
        "doh_dns_error" => (
            [("content-type", "application/dns-json")],
            r#"{"Status":2}"#,
        )
            .into_response(),
        "doh_redirect" => Redirect::temporary("/dns-reply").into_response(),
        _ => ([("content-type", "application/dns-json")], reply).into_response(),
    }
}

async fn probe(State(state): State<Fixture>) -> Response {
    state.discovery_visits.fetch_add(1, Ordering::SeqCst);
    if !state.discovery_available.load(Ordering::SeqCst)
        || matches!(
            state.mode,
            "windows_fallback" | "windows_unrelated" | "direct"
        )
    {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if state.online.load(Ordering::SeqCst) || state.mode.starts_with("doh_") {
        return StatusCode::NO_CONTENT.into_response();
    }
    match state.mode {
        "unrelated" => "<title>Other network</title>".into_response(),
        "large" => "x".repeat(300_000).into_response(),
        "js" => "<script>window.location = '/fgtauth?from-url';</script>".into_response(),
        "campus_http" => Redirect::temporary("/login?from-url").into_response(),
        "campus_js" => {
            "<script>window.location.replace('/login?from-url');</script>".into_response()
        }
        "stale_http" | "stale_html" => Redirect::temporary("/fgtauth?stale").into_response(),
        "stale_js" => format!(
            r#"<html><head><script>window.location="http://127.0.0.1:{}/fgtauth?stale";</script></head></html>"#,
            state.port,
        )
        .into_response(),
        "foreign_redirect" => {
            Redirect::temporary(&format!("http://localhost:{}/fgtauth?from-url", state.port))
                .into_response()
        }
        "cached" => "<script>window.location = '/login?from-url';</script>".into_response(),
        _ => Redirect::temporary("/fgtauth?from-url").into_response(),
    }
}

async fn windows_probe(State(state): State<Fixture>) -> Response {
    if state.mode == "windows_unrelated" {
        return "<title>Other network</title>".into_response();
    }
    if state.online.load(Ordering::SeqCst) {
        "Microsoft Connect Test".into_response()
    } else {
        Redirect::temporary("/login?from-url").into_response()
    }
}

async fn campus_portal(
    State(state): State<Fixture>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let query = uri.query().unwrap();
    if matches!(state.mode, "wrong_title" | "foreign_form") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if state.mode == "changed_gateway"
        && headers["host"].to_str().unwrap().starts_with("localhost:")
    {
        return StatusCode::GONE.into_response();
    }
    if matches!(
        state.mode,
        "direct" | "foreign_redirect" | "stale_http" | "stale_js" | "stale_html"
    ) || (state.mode == "cached" && query != "from-url")
    {
        assert_eq!(query.len(), 16);
        assert!(query.bytes().all(|byte| byte.is_ascii_hexdigit()));
    } else {
        assert_eq!(query, "from-url");
    }
    let visit = state.visits.fetch_add(1, Ordering::SeqCst) + 1;
    // Field order, names and action come from the live NCUT /login form.
    format!(
        "<title>校園網路認證 | 國立勤益科技大學</title>
         <form id='loginForm' action='/' method='post'>
         <input type='hidden' name='4Tredir' value='http://127.0.0.1:{}/login?{query}'>
         <input type='hidden' name='magic' value='{visit:016x}'>
         <input type='text' name='username' required>
         <input type='password' name='password' required></form>",
        state.port
    )
    .into_response()
}

async fn portal(State(state): State<Fixture>) -> Response {
    if matches!(state.mode, "stale_http" | "stale_js") {
        return StatusCode::GONE.into_response();
    }
    if state.mode == "stale_html" {
        return "<title>國立勤益科技大學</title><p>請重新登入</p>".into_response();
    }
    let visit = state.visits.fetch_add(1, Ordering::SeqCst) + 1;
    let title = if state.mode == "wrong_title" {
        "Other"
    } else {
        "勤益科技大學"
    };
    let action = if state.mode == "foreign_form" {
        "http://example.com/auth"
    } else {
        "/auth"
    };
    let body = format!(
        "<title>{title}</title><form method='post' action='{action}'>
         <input name='username'><input type='password' name='password'>
         <input name='magic' value='token-{visit}&amp;special'>
         <input name='4Tredir' value='http://test.invalid/destination?x=1&amp;y=2'></form>"
    );
    ([("set-cookie", "session=fixture; Path=/; HttpOnly")], body).into_response()
}
async fn submit(
    State(state): State<Fixture>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    state.submitted.store(true, Ordering::SeqCst);
    assert_eq!(form["username"], "s+中文&= 123");
    assert_eq!(form["password"], "secret&=+\"'\\ 密碼");
    let visit = state.visits.load(Ordering::SeqCst);
    if state.campus_form() {
        let referer = headers["referer"].to_str().unwrap();
        assert!(referer.starts_with("http://127.0.0.1:"));
        assert_eq!(form["4Tredir"], referer);
        assert_eq!(form["magic"], format!("{visit:016x}"));
    } else {
        assert!(headers["cookie"]
            .to_str()
            .unwrap()
            .contains("session=fixture"));
        assert_eq!(form["magic"], format!("token-{visit}&special"));
        assert_eq!(form["4Tredir"], "http://test.invalid/destination?x=1&y=2");
    }
    if state.mode == "post_redirect" {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [("location", "http://example.com/steal")],
        )
            .into_response();
    }
    if state.mode == "reject" {
        return "invalid password".into_response();
    }
    if state.mode != "false_success" {
        state.online.store(true, Ordering::SeqCst);
    }
    if state.campus_form() {
        return "<script>window.location='/keepalive?session-token';</script>".into_response();
    }
    "<a href='/keepalive?secret-token'>Connected</a>".into_response()
}

async fn keepalive(State(state): State<Fixture>, OriginalUri(uri): OriginalUri) -> Response {
    assert_eq!(uri.query(), Some("session-token"));
    state.keepalive_visits.fetch_add(1, Ordering::SeqCst);
    "<title>國立勤益科技大學</title><p>你已成功登入</p><a href='/logout?session-token'>登出</a>"
        .into_response()
}

async fn fixture(mode: &'static str) -> (Engine, Fixture, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Fixture {
        mode,
        port: addr.port(),
        online: Arc::new(AtomicBool::new(false)),
        visits: Arc::new(AtomicUsize::new(0)),
        submitted: Arc::new(AtomicBool::new(false)),
        keepalive_visits: Arc::new(AtomicUsize::new(0)),
        verification_attempts: Arc::new(AtomicUsize::new(0)),
        discovery_visits: Arc::new(AtomicUsize::new(0)),
        discovery_available: Arc::new(AtomicBool::new(true)),
    };
    let app = Router::new()
        .route("/", post(submit))
        .route("/probe", get(probe))
        .route("/dns-query", get(connectivity))
        .route(
            "/dns-reply",
            get(|| async {
                (
                    [("content-type", "application/dns-json")],
                    r#"{"Status":0}"#,
                )
            }),
        )
        .route("/connecttest.txt", get(windows_probe))
        .route("/login", get(campus_portal))
        .route("/keepalive", get(keepalive))
        .route("/fgtauth", get(portal))
        .route("/auth", post(submit))
        .with_state(state.clone());
    let origin = format!("http://{addr}");
    let portal = if matches!(mode, "direct" | "foreign_redirect") {
        origin.as_str()
    } else {
        ""
    };
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (test_engine(state.port, portal, ""), state, server)
}

fn test_engine(port: u16, manual: &str, learned: &str) -> Engine {
    Engine::with_endpoints(
        &format!("http://127.0.0.1:{port}/dns-query"),
        &format!("http://127.0.0.1:{port}/probe"),
        manual,
        learned,
    )
    .unwrap()
}

#[tokio::test]
async fn a_valid_doh_reply_confirms_connectivity() {
    let (engine, state, server) = fixture("cached").await;
    state.online.store(true, Ordering::SeqCst);
    let result = engine.reconnect(|| panic!("already online")).await;
    assert_eq!(result.status, Status::Online);
    assert_eq!(result.discovered_portal_url, None);
    assert_eq!(state.discovery_visits.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn invalid_doh_and_gstatic_204_do_not_confirm_connectivity() {
    for mode in [
        "doh_wrong_type",
        "doh_invalid_json",
        "doh_dns_error",
        "doh_redirect",
    ] {
        let (engine, state, server) = fixture(mode).await;
        state.online.store(true, Ordering::SeqCst);
        let result = engine.check().await;
        assert_eq!(result.status, Status::Unstable, "{mode}");
        assert_eq!(result.discovered_portal_url, None);
        assert_eq!(state.discovery_visits.load(Ordering::SeqCst), 1);
        server.abort();
    }
}

#[tokio::test]
async fn reuses_a_learned_origin_in_a_new_engine_without_gstatic() {
    let (engine, state, server) = fixture("cached").await;
    let result = engine.check().await;
    assert_eq!(result.status, Status::NeedsLogin);
    let learned = result.discovered_portal_url.unwrap();
    assert_eq!(learned, format!("http://127.0.0.1:{}/", state.port));
    assert!(!state.submitted.load(Ordering::SeqCst));

    state.discovery_available.store(false, Ordering::SeqCst);
    let result = test_engine(state.port, "", &learned)
        .reconnect(|| Some(("s+中文&= 123".into(), "secret&=+\"'\\ 密碼".into())))
        .await;
    assert_eq!(result.status, Status::Online);
    assert_eq!(result.discovered_portal_url, None);
    assert_eq!(state.keepalive_visits.load(Ordering::SeqCst), 1);
    assert_eq!(state.discovery_visits.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn replaces_an_unavailable_learned_origin_but_respects_a_manual_pin() {
    let (_, state, server) = fixture("changed_gateway").await;
    let unavailable = format!("http://localhost:{}/", state.port);
    let learned = format!("http://127.0.0.1:{}/", state.port);
    let result = test_engine(state.port, &unavailable, &learned)
        .reconnect(|| panic!("manual origin is unavailable"))
        .await;
    assert_eq!(result.status, Status::Unstable);
    assert_eq!(result.discovered_portal_url, None);
    assert_eq!(state.discovery_visits.load(Ordering::SeqCst), 1);

    let result = test_engine(state.port, "", &unavailable)
        .reconnect(|| Some(("s+中文&= 123".into(), "secret&=+\"'\\ 密碼".into())))
        .await;
    assert_eq!(result.status, Status::Online);
    assert_eq!(result.discovered_portal_url, Some(learned));
    assert_eq!(state.discovery_visits.load(Ordering::SeqCst), 2);
    server.abort();
}
#[tokio::test]
async fn redirects_cookies_form_encoding_and_verification() {
    for mode in ["http", "js", "campus_http", "campus_js"] {
        let (engine, state, server) = fixture(mode).await;
        assert_eq!(engine.check().await.status, Status::NeedsLogin);
        assert_eq!(
            engine
                .connect("s+中文&= 123", "secret&=+\"'\\ 密碼")
                .await
                .unwrap(),
            Status::Online
        );
        assert!(state.submitted.load(Ordering::SeqCst));
        assert_eq!(state.visits.load(Ordering::SeqCst), 2);
        assert_eq!(engine.check().await.status, Status::Online);
        server.abort();
    }
}

#[tokio::test]
async fn reconnects_through_saved_portal_after_external_probe_stops_working() {
    let (engine, state, server) = fixture("direct").await;
    state.online.store(true, Ordering::SeqCst);
    assert_eq!(
        engine.reconnect(|| panic!("already online")).await.status,
        Status::Online
    );
    for visit in 1..=2 {
        state.online.store(false, Ordering::SeqCst);
        state.verification_attempts.store(0, Ordering::SeqCst);
        assert_eq!(
            engine
                .reconnect(|| Some(("s+中文&= 123".into(), "secret&=+\"'\\ 密碼".into())))
                .await
                .status,
            Status::Online
        );
        assert_eq!(state.visits.load(Ordering::SeqCst), visit);
        assert_eq!(state.keepalive_visits.load(Ordering::SeqCst), visit);
    }
    assert_eq!(state.discovery_visits.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn reconnects_without_a_saved_portal_when_the_primary_probe_has_no_redirect() {
    let (engine, state, server) = fixture("windows_fallback").await;
    let fallback = format!("http://127.0.0.1:{}/connecttest.txt", state.port);
    let engine = engine.with_fallback_discovery(&fallback).unwrap();

    assert_eq!(
        engine
            .reconnect(|| Some(("s+中文&= 123".into(), "secret&=+\"'\\ 密碼".into())))
            .await
            .status,
        Status::Online
    );
    assert!(state.submitted.load(Ordering::SeqCst));
    assert_eq!(state.keepalive_visits.load(Ordering::SeqCst), 1);

    assert_eq!(
        engine.reconnect(|| panic!("already online")).await.status,
        Status::Online
    );
    server.abort();
}

#[tokio::test]
async fn reconnects_without_a_saved_portal_after_a_discovered_challenge_expires() {
    for mode in ["stale_http", "stale_js", "stale_html"] {
        let (engine, state, server) = fixture(mode).await;
        assert_eq!(
            engine
                .reconnect(|| Some(("s+中文&= 123".into(), "secret&=+\"'\\ 密碼".into())))
                .await
                .status,
            Status::Online,
            "{mode}"
        );
        assert!(state.submitted.load(Ordering::SeqCst));
        assert_eq!(state.visits.load(Ordering::SeqCst), 1);
        assert_eq!(state.keepalive_visits.load(Ordering::SeqCst), 1);
        server.abort();
    }
}

#[tokio::test]
async fn windows_fallback_does_not_treat_an_unrelated_200_as_online() {
    let (engine, state, server) = fixture("windows_unrelated").await;
    let fallback = format!("http://127.0.0.1:{}/connecttest.txt", state.port);
    let engine = engine.with_fallback_discovery(&fallback).unwrap();
    assert_eq!(
        engine.reconnect(|| panic!("unrelated portal")).await.status,
        Status::Unstable
    );
    assert!(!state.submitted.load(Ordering::SeqCst));
    server.abort();
}

#[tokio::test]
async fn renews_an_online_session_with_the_live_gateway_sequence() {
    let (engine, state, server) = fixture("direct").await;
    state.online.store(true, Ordering::SeqCst);
    assert!(
        engine
            .renew(|| Some(("s+中文&= 123".into(), "secret&=+\"'\\ 密碼".into())))
            .await
    );
    assert_eq!(state.visits.load(Ordering::SeqCst), 1);
    assert_eq!(state.keepalive_visits.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn only_submits_to_configured_portal_origin() {
    let (engine, state, server) = fixture("foreign_redirect").await;
    assert_eq!(
        engine
            .connect("s+中文&= 123", "secret&=+\"'\\ 密碼")
            .await
            .unwrap(),
        Status::Online
    );
    assert!(state.submitted.load(Ordering::SeqCst));
    assert_eq!(state.visits.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn verifies_connectivity_when_gateway_closes_the_post() {
    let (_, state, probe_server) = fixture("direct").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = format!("http://{}", listener.local_addr().unwrap());
    let gateway_state = state.clone();
    let gateway_server = tokio::spawn(async move {
        let (mut connection, _) = listener.accept().await.unwrap();
        let mut line = String::new();
        BufReader::new(&mut connection)
            .read_line(&mut line)
            .await
            .unwrap();
        assert!(line.starts_with("GET /login?"));
        assert!(!line.contains("magic="));
        let body = "<title>國立勤益科技大學</title><form action='/' method='post'>
            <input name='4Tredir' value='http://test.invalid/'>
            <input name='magic' value='0123456789abcdef'>
            <input name='username'><input name='password'></form>";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        connection.write_all(response.as_bytes()).await.unwrap();
        connection.shutdown().await.unwrap();

        let (mut connection, _) = listener.accept().await.unwrap();
        line.clear();
        BufReader::new(&mut connection)
            .read_line(&mut line)
            .await
            .unwrap();
        assert!(line.starts_with("POST / "));
        gateway_state.online.store(true, Ordering::SeqCst);
        // Closing without sending headers reproduces the observed transport failure.
    });

    let engine = test_engine(state.port, &gateway, "");
    assert_eq!(
        engine.connect("trial", "fixture").await.unwrap(),
        Status::Online
    );
    gateway_server.await.unwrap();
    probe_server.abort();
}

#[tokio::test]
async fn refuses_foreign_pages_and_bounds_responses() {
    for mode in ["unrelated", "large", "wrong_title", "foreign_form"] {
        let (engine, state, server) = fixture(mode).await;
        assert!(engine
            .connect("s+中文&= 123", "secret&=+\"'\\ 密碼")
            .await
            .is_err());
        assert!(!state.submitted.load(Ordering::SeqCst));
        server.abort();
    }
}
#[tokio::test]
async fn does_not_claim_false_success_or_forward_post() {
    for mode in ["reject", "false_success", "post_redirect"] {
        let (engine, _, server) = fixture(mode).await;
        assert_eq!(
            engine
                .connect("s+中文&= 123", "secret&=+\"'\\ 密碼")
                .await
                .unwrap(),
            Status::LoginFailed
        );
        server.abort();
    }
}
#[tokio::test]
async fn empty_credentials_do_not_submit() {
    let (engine, state, server) = fixture("http").await;
    assert_eq!(
        engine.connect("", "").await.unwrap(),
        Status::MissingCredentials
    );
    assert!(!state.submitted.load(Ordering::SeqCst));
    server.abort();
}

#[tokio::test]
async fn monitoring_paces_rejected_logins_and_still_notices_recovery() {
    let (engine, state, server) = fixture("false_success").await;
    let credentials = || Some(("s+中文&= 123".into(), "secret&=+\"'\\ 密碼".into()));
    let mut backoff = LoginBackoff::default();
    assert_eq!(
        engine.monitor(&mut backoff, credentials).await.status,
        Status::LoginFailed
    );
    assert!(state.submitted.swap(false, Ordering::SeqCst));

    // The next check reports the same failure without submitting the password again.
    let result = engine
        .monitor(&mut backoff, || panic!("login is waiting"))
        .await;
    assert_eq!(result.status, Status::LoginFailed);
    assert!(!state.submitted.load(Ordering::SeqCst));

    // New settings are tried at once.
    backoff.sync(1);
    assert_eq!(
        engine.monitor(&mut backoff, credentials).await.status,
        Status::LoginFailed
    );
    assert!(state.submitted.load(Ordering::SeqCst));

    state.online.store(true, Ordering::SeqCst);
    let result = engine
        .monitor(&mut backoff, || panic!("already online"))
        .await;
    assert_eq!(result.status, Status::Online);

    // A successful connection clears the wait for the next disconnect.
    state.online.store(false, Ordering::SeqCst);
    state.submitted.store(false, Ordering::SeqCst);
    engine.monitor(&mut backoff, credentials).await;
    assert!(state.submitted.load(Ordering::SeqCst));
    server.abort();
}
