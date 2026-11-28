//! The web dashboard at `/dashboard` (docs/dashboard.md): the embedded UI and its JSON API.
//!
//! People sign in with their chat account. The session token goes to the browser as an
//! HttpOnly cookie for the UI served here, and in the answer for a UI on another origin, which
//! sends it as a bearer token. A request that changes something with the cookie must carry
//! `X-Quark-Dashboard: 1`: a page on another site can only add that header after a CORS
//! preflight, which only `dashboard.origins` pass, so the header is the CSRF guard. Admins can
//! run every admin command; members only their own `me.*` ones.

pub mod assets;
mod limit;
mod me;
pub mod store;

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Extension, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::accounts::Role;
use crate::admin::ApiError;
use crate::config::{Config, DASHBOARD_MAX_HOURS};
use crate::db::Migration;
use crate::http::Conn;
use crate::modules::Module;
use crate::server::{Host, Server};

pub const COOKIE: &str = "quark_dash";
pub const CSRF_HEADER: &str = "x-quark-dashboard";
const LOGIN_BODY_MAX: usize = 8 << 10;
const MEMBER_BODY_MAX: usize = 64 << 10;
const HOUR_MS: i64 = 3_600_000;
const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// Registers the session table and its cleanup, and the update checks.
pub struct Dashboard;

#[async_trait]
impl Module for Dashboard {
    fn name(&self) -> &'static str {
        "dashboard"
    }

    fn migrations(&self) -> Vec<&'static Migration> {
        vec![&store::MIGRATION]
    }

    fn start(&self, srv: &Arc<Server>) {
        let s = srv.clone();
        tokio::spawn(async move {
            let mut shutdown = s.shutdown_signal();
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(SWEEP_EVERY) => {}
                    _ = shutdown.changed() => return,
                }
                if let Err(e) = store::sweep(&s.db, quark_core::time::now_ms()).await {
                    tracing::warn!(error = %e, "couldn't remove expired dashboard sessions");
                }
            }
        });
        crate::update::spawn(srv);
    }
}

/// Ends an account's dashboard sessions, all but `keep`.
pub async fn revoke_sessions(srv: &Server, host: &str, user: &str, keep: Option<&str>) {
    if let Err(e) = store::revoke_all(&srv.db, host, user, keep).await {
        tracing::warn!(error = %e, %host, %user, "couldn't end dashboard sessions");
    }
}

pub fn router(srv: &Arc<Server>) -> Router {
    Router::new()
        .route("/dashboard", get(page_root))
        .route("/dashboard/", get(page_root))
        .route("/dashboard/api/meta", get(meta).options(preflight))
        .route("/dashboard/api/session", post(sign_in).get(whoami).delete(sign_out).options(preflight))
        .route("/dashboard/api/call", post(call).options(preflight))
        .route("/dashboard/api/{*rest}", any(api_missing))
        .route("/dashboard/{*path}", get(page))
        .with_state(srv.clone())
}

// ------------------------------------------------------------------------------ the UI

async fn page_root(State(srv): State<Arc<Server>>, headers: HeaderMap) -> Response {
    if !srv.config().dashboard.enabled {
        return off();
    }
    assets::serve("index.html", &headers)
}

async fn page(State(srv): State<Arc<Server>>, Path(path): Path<String>, headers: HeaderMap) -> Response {
    if !srv.config().dashboard.enabled {
        return off();
    }
    assets::serve(&path, &headers)
}

fn off() -> Response {
    (StatusCode::NOT_FOUND, "Nothing here.\n").into_response()
}

// ------------------------------------------------------------------------------ answers

/// A refused API request: the HTTP status and the admin envelope.
struct Refusal {
    status: StatusCode,
    error: ApiError,
    retry_after: Option<u64>,
}

impl Refusal {
    fn new(status: StatusCode, error: ApiError) -> Self {
        Refusal { status, error, retry_after: None }
    }
    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, ApiError::unauthorized("Sign in again to continue."))
    }
    fn forbidden(m: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, ApiError::forbidden(m))
    }
}

/// The browser origins allowed cross-origin, as configured.
fn allowed_origin<'a>(cfg: &Config, req: &'a HeaderMap) -> Option<&'a str> {
    let origin = req.get(header::ORIGIN)?.to_str().ok()?;
    cfg.dashboard.origins.iter().any(|o| o.eq_ignore_ascii_case(origin)).then_some(origin)
}

fn finish(cfg: &Config, req: &HeaderMap, mut r: Response) -> Response {
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::VARY, HeaderValue::from_static("origin"));
    if let Some(o) = allowed_origin(cfg, req).and_then(|o| HeaderValue::from_str(o).ok()) {
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
        h.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, HeaderValue::from_static("retry-after"));
    }
    r
}

fn answer(cfg: &Config, req: &HeaderMap, status: StatusCode, result: Result<Value, ApiError>) -> Response {
    let r = (status, [(header::CONTENT_TYPE, "application/json")], crate::admin::respond(result)).into_response();
    finish(cfg, req, r)
}

fn refuse(cfg: &Config, req: &HeaderMap, f: Refusal) -> Response {
    let mut r = answer(cfg, req, f.status, Err(f.error));
    if let Some(secs) = f.retry_after {
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
    }
    r
}

async fn preflight(State(srv): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let cfg = srv.config();
    if !cfg.dashboard.enabled {
        return off();
    }
    let Some(origin) = allowed_origin(&cfg, &headers).and_then(|o| HeaderValue::from_str(o).ok()) else {
        return (StatusCode::FORBIDDEN, [(header::VARY, "origin")]).into_response();
    };
    (
        StatusCode::NO_CONTENT,
        [
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
            (header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, DELETE")),
            (header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("authorization, content-type, x-quark-dashboard")),
            (header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600")),
            (header::VARY, HeaderValue::from_static("origin")),
        ],
    )
        .into_response()
}

async fn api_missing(State(srv): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let cfg = srv.config();
    if !cfg.dashboard.enabled {
        return off();
    }
    answer(&cfg, &headers, StatusCode::NOT_FOUND, Err(ApiError::not_found("There's no such dashboard API.")))
}

async fn meta(State(srv): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let cfg = srv.config();
    if !cfg.dashboard.enabled {
        return off();
    }
    let hosts: Vec<String> = srv.hosts().iter().map(|h| h.domain.clone()).collect();
    let v = json!({ "server": "quark", "version": env!("CARGO_PKG_VERSION"), "hosts": hosts, "dashboard": true });
    answer(&cfg, &headers, StatusCode::OK, Ok(v))
}

// ------------------------------------------------------------------------------ sessions

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    Cookie,
    Bearer,
}

/// A signed-in request.
pub(crate) struct Session {
    pub id: String,
    pub host: Arc<Host>,
    pub user: String,
    pub jid: String,
    pub role: Role,
    pub expires: i64,
}

fn cookie_token(h: &HeaderMap) -> Option<&str> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE).and_then(|r| r.strip_prefix('=')))
        .map(str::trim)
}

fn bearer_token(h: &HeaderMap) -> Option<&str> {
    let v = h.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

fn changes(m: &Method) -> bool {
    !matches!(*m, Method::GET | Method::HEAD | Method::OPTIONS)
}

fn has_csrf_header(h: &HeaderMap) -> bool {
    h.get(CSRF_HEADER).is_some_and(|v| v.as_bytes() == b"1")
}

/// Which session a request belongs to, refusing cookie requests that change something without
/// the CSRF header.
async fn authenticate(srv: &Server, headers: &HeaderMap, method: &Method) -> Result<Session, Refusal> {
    let (token, via) = match bearer_token(headers) {
        Some(t) => (t, Via::Bearer),
        None => (cookie_token(headers).ok_or_else(Refusal::unauthorized)?, Via::Cookie),
    };
    if via == Via::Cookie && changes(method) && !has_csrf_header(headers) {
        return Err(Refusal::forbidden("This request needs the X-Quark-Dashboard header."));
    }
    let idle = i64::from(srv.config().dashboard.session_hours) * HOUR_MS;
    let found = store::find(&srv.db, token, idle, quark_core::time::now_ms())
        .await
        .map_err(|e| Refusal::new(StatusCode::INTERNAL_SERVER_ERROR, ApiError::internal(e)))?
        .ok_or_else(Refusal::unauthorized)?;
    let host = srv.host(&found.host).ok_or_else(Refusal::unauthorized)?;
    let bare = quark_core::Jid::bare_unchecked(&found.user, &host.domain);
    let role = if host.is_admin_jid(&bare) { Role::Admin } else { Role::Member };
    Ok(Session { jid: bare.to_string(), id: found.id, user: found.user, expires: found.expires, host, role })
}

fn set_cookie(token: &str, max_age_secs: i64) -> HeaderValue {
    let v = format!("{COOKIE}={token}; Path=/dashboard; Max-Age={max_age_secs}; HttpOnly; Secure; SameSite=Strict");
    HeaderValue::from_str(&v).unwrap_or_else(|_| HeaderValue::from_static("quark_dash=; Path=/dashboard; Max-Age=0"))
}

fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static("quark_dash=; Path=/dashboard; Max-Age=0; HttpOnly; Secure; SameSite=Strict")
}

#[derive(Deserialize)]
struct SignIn {
    jid: String,
    password: String,
}

const MISMATCH: &str = "That name and password don't match.";

/// The account a sign-in names: `user@host`, or `user` when the server has one domain. The
/// domain may not be one of ours; the password check then fails like any other.
fn sign_in_account(srv: &Server, given: &str) -> Option<(String, String)> {
    let given = given.trim();
    if given.is_empty() || given.len() > 1024 {
        return None;
    }
    if given.contains('@') {
        let j = quark_core::Jid::parse(given).ok()?;
        return Some((j.domain().to_string(), j.node()?.to_lowercase()));
    }
    let hosts = srv.hosts();
    let [only] = hosts.as_slice() else { return None };
    Some((only.domain.clone(), given.to_lowercase()))
}

async fn read_body(body: Body, max: usize) -> Result<axum::body::Bytes, Refusal> {
    axum::body::to_bytes(body, max)
        .await
        .map_err(|_| Refusal::new(StatusCode::PAYLOAD_TOO_LARGE, ApiError::invalid("The request is too big.")))
}

async fn sign_in(State(srv): State<Arc<Server>>, Extension(conn): Extension<Conn>, headers: HeaderMap, body: Body) -> Response {
    let cfg = srv.config();
    if !cfg.dashboard.enabled {
        return off();
    }
    match sign_in_inner(&srv, &cfg, &conn, &headers, body).await {
        Ok(r) => r,
        Err(f) => refuse(&cfg, &headers, f),
    }
}

async fn sign_in_inner(srv: &Arc<Server>, cfg: &Config, conn: &Conn, headers: &HeaderMap, body: Body) -> Result<Response, Refusal> {
    if !has_csrf_header(headers) {
        return Err(Refusal::forbidden("This request needs the X-Quark-Dashboard header."));
    }
    let peer = crate::http::peer(conn, headers);
    // A password sent in the clear from the internet: refuse rather than teach people to.
    if !peer.secure && !peer.proxied && !crate::http::is_private(peer.ip) {
        return Err(Refusal::forbidden("Sign in over HTTPS."));
    }
    let raw = read_body(body, LOGIN_BODY_MAX).await?;
    let req: SignIn = serde_json::from_slice(&raw)
        .map_err(|_| Refusal::new(StatusCode::BAD_REQUEST, ApiError::invalid("Send a name and a password.")))?;
    let limits = srv.ext::<limit::Limits>();
    let account = sign_in_account(srv, &req.jid).unwrap_or_else(|| (String::new(), req.jid.trim().to_lowercase()));
    let now = Instant::now();
    if let Some(wait) = limits.wait(peer.ip, &account, now) {
        let secs = wait.as_secs().max(1);
        return Err(Refusal {
            status: StatusCode::TOO_MANY_REQUESTS,
            error: ApiError::new("rate_limited", format!("Too many tries. Wait {secs} seconds, then try again.")),
            retry_after: Some(secs),
        });
    }
    let Ok(_check) = limits.checks.clone().try_acquire_owned() else {
        return Err(Refusal {
            status: StatusCode::TOO_MANY_REQUESTS,
            error: ApiError::new("rate_limited", "The server is busy. Try again in a moment."),
            retry_after: Some(1),
        });
    };
    let (host, user) = &account;
    let state = if req.password.is_empty() || req.password.len() > 1024 {
        None
    } else {
        srv.accounts
            .check_sign_in(host, user, &req.password)
            .await
            .map_err(|e| Refusal::new(StatusCode::INTERNAL_SERVER_ERROR, ApiError::internal(e)))?
    };
    let jid = format!("{user}@{host}");
    let ip = peer.ip.to_string();
    let host = match (state, srv.host(host)) {
        (Some(true), Some(h)) => h,
        (Some(false), Some(_)) => {
            tracing::info!(target: "quark::audit", via = "dashboard", actor = %jid, %ip, "dashboard sign-in refused: account off");
            return Err(Refusal::forbidden("This account is turned off. Ask an admin to turn it back on."));
        }
        _ => {
            limits.fail(peer.ip, account.clone(), now);
            srv.stats.auth_failures.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(target: "quark::audit", via = "dashboard", actor = %jid.chars().take(200).collect::<String>(), %ip, "dashboard sign-in failed");
            return Err(Refusal::new(StatusCode::UNAUTHORIZED, ApiError::unauthorized(MISMATCH)));
        }
    };
    limits.succeeded(&account);
    let idle = i64::from(cfg.dashboard.session_hours) * HOUR_MS;
    let max = i64::from(DASHBOARD_MAX_HOURS) * HOUR_MS;
    let ua = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok());
    let now_ms = quark_core::time::now_ms();
    let issued = store::create(&srv.db, &host.domain, user, ua, idle, max, now_ms)
        .await
        .map_err(|e| Refusal::new(StatusCode::INTERNAL_SERVER_ERROR, ApiError::internal(e)))?;
    let bare = quark_core::Jid::bare_unchecked(user, &host.domain);
    let role = if host.is_admin_jid(&bare) { Role::Admin } else { Role::Member };
    tracing::info!(target: "quark::audit", via = "dashboard", actor = %jid, %ip, session = %issued.id, "dashboard sign-in");
    let v = json!({
        "token": issued.token,
        "expires": issued.expires,
        "user": { "jid": bare.to_string(), "host": host.domain, "role": role },
    });
    let mut r = answer(cfg, headers, StatusCode::OK, Ok(v));
    r.headers_mut().insert(header::SET_COOKIE, set_cookie(&issued.token, max / 1000));
    Ok(r)
}

async fn whoami(State(srv): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let cfg = srv.config();
    if !cfg.dashboard.enabled {
        return off();
    }
    match authenticate(&srv, &headers, &Method::GET).await {
        Ok(s) => {
            answer(&cfg, &headers, StatusCode::OK, Ok(json!({ "jid": s.jid, "host": s.host.domain, "role": s.role, "expires": s.expires })))
        }
        Err(f) => refuse(&cfg, &headers, f),
    }
}

async fn sign_out(State(srv): State<Arc<Server>>, headers: HeaderMap) -> Response {
    let cfg = srv.config();
    if !cfg.dashboard.enabled {
        return off();
    }
    let mut r = match authenticate(&srv, &headers, &Method::DELETE).await {
        Ok(s) => match store::revoke(&srv.db, &s.host.domain, &s.user, &s.id).await {
            Ok(_) => {
                tracing::info!(target: "quark::audit", via = "dashboard", actor = %s.jid, session = %s.id, "dashboard sign-out");
                answer(&cfg, &headers, StatusCode::OK, Ok(json!({})))
            }
            Err(e) => answer(&cfg, &headers, StatusCode::INTERNAL_SERVER_ERROR, Err(ApiError::internal(e))),
        },
        Err(f) if f.status == StatusCode::UNAUTHORIZED => answer(&cfg, &headers, StatusCode::OK, Ok(json!({}))),
        Err(f) => return refuse(&cfg, &headers, f),
    };
    r.headers_mut().insert(header::SET_COOKIE, clear_cookie());
    r
}

// ------------------------------------------------------------------------------ commands

/// Commands about the whole server rather than one domain.
const SERVER_WIDE: &[&str] = &["config.get", "config.check", "config.set", "reload", "turn.set", "update.check", "update.install"];

/// Whether an admin of `host` may run `cmd` with `args`. On a server with one domain, always.
/// With several, a domain's admins manage that domain; server-wide commands are for admins of
/// the first domain in the config file.
fn scope(srv: &Server, host: &Host, cmd: &str, args: &mut Value) -> Result<(), Refusal> {
    let hosts = srv.hosts();
    let primary = srv.config().hosts.first().map(|h| h.domain.clone());
    if hosts.len() <= 1 || primary.as_deref() == Some(host.domain.as_str()) {
        return Ok(());
    }
    let elsewhere = || Refusal::forbidden(format!("You can only manage {} here.", host.domain));
    if SERVER_WIDE.contains(&cmd) {
        return Err(Refusal::forbidden("Only admins of the server's first domain can change server-wide things."));
    }
    let ours = |d: &str| {
        let d = d.trim().trim_end_matches('.').to_ascii_lowercase();
        d == host.domain || srv.component_host(&d).is_some_and(|h| h.domain == host.domain)
    };
    let Some(o) = args.as_object_mut() else { return Ok(()) };
    if matches!(cmd, "account.export" | "account.import" | "snapshot") && o.get("host").is_none_or(Value::is_null) {
        o.insert("host".into(), Value::String(host.domain.clone()));
    }
    if let Some(h) = o.get("host").and_then(Value::as_str) {
        if !ours(h) {
            return Err(elsewhere());
        }
    }
    for key in ["service", "jid", "from"] {
        if let Some(j) = o.get(key).and_then(Value::as_str) {
            let domain = j.rsplit_once('@').map_or(j, |(_, d)| d);
            let domain = domain.split('/').next().unwrap_or(domain);
            if !ours(domain) {
                return Err(elsewhere());
            }
        }
    }
    Ok(())
}

async fn call(State(srv): State<Arc<Server>>, headers: HeaderMap, body: Body) -> Response {
    let cfg = srv.config();
    if !cfg.dashboard.enabled {
        return off();
    }
    let s = match authenticate(&srv, &headers, &Method::POST).await {
        Ok(s) => s,
        Err(f) => return refuse(&cfg, &headers, f),
    };
    let max = if s.role == Role::Admin { crate::admin::MAX_REQUEST } else { MEMBER_BODY_MAX };
    let raw = match read_body(body, max).await {
        Ok(b) => b,
        Err(f) => return refuse(&cfg, &headers, f),
    };
    let parsed =
        std::str::from_utf8(&raw).map_err(|_| ApiError::invalid("The request isn't valid UTF-8.")).and_then(crate::admin::parse_request);
    let (cmd, mut args) = match parsed {
        Ok(x) => x,
        Err(e) => return answer(&cfg, &headers, StatusCode::OK, Err(e)),
    };
    let r = if cmd.starts_with("me.") {
        me::run(&srv, &s, &cmd, args).await
    } else if cmd == "status" {
        crate::admin::execute(&srv, &cmd, json!({}), "dashboard", Some(&s.jid)).await
    } else if s.role != Role::Admin {
        crate::admin::audit("dashboard", Some(&s.jid), &cmd, "", Some(&ApiError::forbidden("")));
        return refuse(&cfg, &headers, Refusal::forbidden("Only admins can do that."));
    } else {
        if let Err(f) = scope(&srv, &s.host, &cmd, &mut args) {
            crate::admin::audit("dashboard", Some(&s.jid), &cmd, "", Some(&f.error));
            return refuse(&cfg, &headers, f);
        }
        let mut r = crate::admin::execute(&srv, &cmd, args, "dashboard", Some(&s.jid)).await;
        if cmd == "snapshot" {
            if let Ok(v) = &mut r {
                keep_hosts(&srv, &s.host, v);
            }
        }
        r
    };
    match r {
        Err(e) if e.code == "forbidden" => refuse(&cfg, &headers, Refusal::new(StatusCode::FORBIDDEN, e)),
        Err(e) if e.code == "rate_limited" => refuse(&cfg, &headers, Refusal::new(StatusCode::TOO_MANY_REQUESTS, e)),
        r => answer(&cfg, &headers, StatusCode::OK, r),
    }
}

/// On a server with several domains, a domain's admins only see their own in the snapshot.
fn keep_hosts(srv: &Server, host: &Host, v: &mut Value) {
    let primary = srv.config().hosts.first().map(|h| h.domain.clone());
    if primary.as_deref() == Some(host.domain.as_str()) {
        return;
    }
    if let Some(list) = v.get_mut("hosts").and_then(Value::as_array_mut) {
        list.retain(|h| h.get("host").and_then(Value::as_str) == Some(host.domain.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut m = HeaderMap::new();
        for (k, v) in pairs {
            m.append(*k, HeaderValue::from_static(v));
        }
        m
    }

    #[test]
    fn tokens_come_from_bearer_first_then_the_cookie() {
        let both = h(&[("authorization", "Bearer abc"), ("cookie", "x=1; quark_dash=def")]);
        assert_eq!(bearer_token(&both), Some("abc"));
        assert_eq!(cookie_token(&both), Some("def"));
        assert_eq!(cookie_token(&h(&[("cookie", "quark_dashboard=nope")])), None);
        assert_eq!(bearer_token(&h(&[("authorization", "Basic abc")])), None);
    }

    #[test]
    fn sign_in_names_need_a_domain_on_multi_domain_servers() {
        let d = tempfile::tempdir().unwrap();
        let srv = crate::run::test_server(d.path(), "");
        assert_eq!(sign_in_account(&srv, " Sam "), Some(("a.test".into(), "sam".into())));
        assert_eq!(sign_in_account(&srv, "Sam@A.test"), Some(("a.test".into(), "sam".into())));
        assert_eq!(sign_in_account(&srv, "a.test"), Some(("a.test".into(), "a.test".into())));
        assert_eq!(sign_in_account(&srv, "@a.test"), None);
        assert_eq!(sign_in_account(&srv, ""), None);
    }

    #[test]
    fn the_cookie_is_locked_down() {
        let c = set_cookie("tok", 60);
        let c = c.to_str().unwrap();
        for part in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/dashboard", "Max-Age=60"] {
            assert!(c.contains(part), "{c}");
        }
    }
}
