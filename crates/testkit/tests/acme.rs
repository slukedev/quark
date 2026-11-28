//! Certificates from an ACME CA ([acme]): a small stand-in CA that checks HTTP-01 challenges
//! against the real web listener and signs the CSR it gets, so the whole path runs: account,
//! order, challenge, finalize, storage, reload, and no new order after a restart.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use quark_testkit::{http_request, Options, TestServer};
use serde_json::{json, Value};
use sha2::Digest;

#[derive(Default)]
struct Order {
    name: String,
    token: String,
    valid: bool,
    invalid: bool,
    cert: Option<String>,
}

struct Ca {
    base: String,
    /// The web listener the challenges are fetched from, once the server is up.
    web: std::sync::Mutex<Option<SocketAddr>>,
    thumbprint: std::sync::Mutex<Option<String>>,
    orders: std::sync::Mutex<Vec<Order>>,
    failed_checks: std::sync::Mutex<Vec<String>>,
    issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
    root_pem: String,
}

type St = State<Arc<Ca>>;

fn json_answer(status: StatusCode, v: Value, location: Option<String>) -> Response {
    let mut r = (status, [(header::CONTENT_TYPE, "application/json")], v.to_string()).into_response();
    r.headers_mut().insert("replay-nonce", "nonce-123".parse().expect("a header value"));
    if let Some(l) = location {
        r.headers_mut().insert(header::LOCATION, l.parse().expect("a header value"));
    }
    r
}

/// The JWS fields the stand-in cares about: the protected header and the payload.
fn jws(body: &str) -> (Value, Value) {
    let v: Value = serde_json::from_str(body).expect("a JWS");
    let part = |k: &str| -> Value {
        let raw = B64.decode(v[k].as_str().unwrap_or_default()).unwrap_or_default();
        if raw.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&raw).expect("JSON inside the JWS")
        }
    };
    (part("protected"), part("payload"))
}

/// RFC 7638 thumbprint of an EC key.
fn thumbprint(jwk: &Value) -> String {
    let f = |k: &str| jwk[k].as_str().expect("an EC key").to_string();
    let canon = format!(r#"{{"crv":"{}","kty":"EC","x":"{}","y":"{}"}}"#, f("crv"), f("x"), f("y"));
    B64.encode(sha2::Sha256::digest(canon.as_bytes()))
}

fn order_json(ca: &Ca, id: usize, o: &Order) -> Value {
    let status = match (&o.cert, o.valid, o.invalid) {
        (Some(_), _, _) => "valid",
        (None, true, _) => "ready",
        (None, false, true) => "invalid",
        _ => "pending",
    };
    let mut v = json!({
        "status": status,
        "identifiers": [{ "type": "dns", "value": o.name }],
        "authorizations": [format!("{}/authz/{id}", ca.base)],
        "finalize": format!("{}/finalize/{id}", ca.base),
    });
    if o.cert.is_some() {
        v["certificate"] = json!(format!("{}/cert/{id}", ca.base));
    }
    v
}

async fn directory(State(ca): St) -> Response {
    let b = &ca.base;
    json_answer(
        StatusCode::OK,
        json!({ "newNonce": format!("{b}/nonce"), "newAccount": format!("{b}/account"), "newOrder": format!("{b}/order") }),
        None,
    )
}

async fn nonce() -> Response {
    ([("replay-nonce", "nonce-123"), ("cache-control", "no-store")], "").into_response()
}

async fn new_account(State(ca): St, body: String) -> Response {
    let (protected, _) = jws(&body);
    *ca.thumbprint.lock().expect("the lock") = Some(thumbprint(&protected["jwk"]));
    json_answer(StatusCode::CREATED, json!({ "status": "valid" }), Some(format!("{}/acct/1", ca.base)))
}

async fn new_order(State(ca): St, body: String) -> Response {
    let (_, payload) = jws(&body);
    let name = payload["identifiers"][0]["value"].as_str().unwrap_or_default().to_string();
    let mut orders = ca.orders.lock().expect("the lock");
    let id = orders.len();
    orders.push(Order { name, token: format!("token-{id}-{}", rand::random::<u32>()), ..Default::default() });
    let v = order_json(&ca, id, &orders[id]);
    json_answer(StatusCode::CREATED, v, Some(format!("{}/order/{id}", ca.base)))
}

async fn order(State(ca): St, Path(id): Path<usize>) -> Response {
    let orders = ca.orders.lock().expect("the lock");
    json_answer(StatusCode::OK, order_json(&ca, id, &orders[id]), None)
}

async fn authz(State(ca): St, Path(id): Path<usize>) -> Response {
    let orders = ca.orders.lock().expect("the lock");
    let o = &orders[id];
    let status = if o.valid {
        "valid"
    } else if o.invalid {
        "invalid"
    } else {
        "pending"
    };
    let v = json!({
        "status": status,
        "identifier": { "type": "dns", "value": o.name },
        "challenges": [{ "type": "http-01", "url": format!("{}/chall/{id}", ca.base), "token": o.token, "status": status }],
    });
    json_answer(StatusCode::OK, v, None)
}

/// Fetches the answer from Quark the way a CA would: plain HTTP, port 80 (here the test
/// listener), the name in `Host`.
async fn challenge(State(ca): St, Path(id): Path<usize>) -> Response {
    let (name, token) = {
        let o = &ca.orders.lock().expect("the lock")[id];
        (o.name.clone(), o.token.clone())
    };
    let mut web = None;
    for _ in 0..100 {
        web = *ca.web.lock().expect("the lock");
        if web.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let expected = format!("{token}.{}", ca.thumbprint.lock().expect("the lock").clone().unwrap_or_default());
    let got = match web {
        Some(addr) => http_request(addr, "GET", &format!("/.well-known/acme-challenge/{token}"), &[("Host", &name)], b"").await.ok(),
        None => None,
    };
    let ok = got.as_ref().is_some_and(|r| r.status == 200 && r.body == expected.as_bytes());
    if ok {
        ca.orders.lock().expect("the lock")[id].valid = true;
    } else {
        ca.orders.lock().expect("the lock")[id].invalid = true;
        ca.failed_checks.lock().expect("the lock").push(name);
    }
    let status = if ok { "valid" } else { "invalid" };
    json_answer(
        StatusCode::OK,
        json!({ "type": "http-01", "url": format!("{}/chall/{id}", ca.base), "token": token, "status": status }),
        None,
    )
}

async fn finalize(State(ca): St, Path(id): Path<usize>, body: String) -> Response {
    let (_, payload) = jws(&body);
    let der = B64.decode(payload["csr"].as_str().unwrap_or_default()).expect("a CSR");
    let csr = rcgen::CertificateSigningRequestParams::from_der(&der.into()).expect("a valid CSR");
    let cert = csr.signed_by(&ca.issuer).expect("signing");
    let v = {
        let mut orders = ca.orders.lock().expect("the lock");
        orders[id].cert = Some(format!("{}{}", cert.pem(), ca.root_pem));
        order_json(&ca, id, &orders[id])
    };
    json_answer(StatusCode::OK, v, None)
}

async fn cert(State(ca): St, Path(id): Path<usize>, _h: HeaderMap) -> Response {
    let pem = ca.orders.lock().expect("the lock")[id].cert.clone().unwrap_or_default();
    ([(header::CONTENT_TYPE, "application/pem-certificate-chain"), (header::HeaderName::from_static("replay-nonce"), "nonce-123")], pem)
        .into_response()
}

async fn start_ca() -> anyhow::Result<Arc<Ca>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let mut p = rcgen::CertificateParams::new(Vec::<String>::new())?;
    p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    p.distinguished_name.push(rcgen::DnType::CommonName, "Stand-in ACME CA");
    let key = rcgen::KeyPair::generate()?;
    let root_pem = p.self_signed(&key)?.pem();
    let ca = Arc::new(Ca {
        base,
        web: std::sync::Mutex::new(None),
        thumbprint: std::sync::Mutex::new(None),
        orders: std::sync::Mutex::new(Vec::new()),
        failed_checks: std::sync::Mutex::new(Vec::new()),
        issuer: rcgen::Issuer::new(p, key),
        root_pem,
    });
    let app = Router::new()
        .route("/dir", get(directory))
        .route("/nonce", get(nonce).head(nonce))
        .route("/account", post(new_account))
        .route("/order", post(new_order))
        .route("/order/{id}", post(order))
        .route("/authz/{id}", post(authz))
        .route("/chall/{id}", post(challenge))
        .route("/finalize/{id}", post(finalize))
        .route("/cert/{id}", post(cert))
        .with_state(ca.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(ca)
}

/// Waits until every name has a certificate from the stand-in CA.
async fn issued(s: &TestServer, names: &[&str]) -> anyhow::Result<()> {
    for _ in 0..200 {
        if names.iter().all(|n| s.srv.certs.info(n).is_some_and(|i| i.issuer.as_deref() == Some("Stand-in ACME CA"))) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("no certificates: {:?}", names.iter().map(|n| s.srv.certs.info(n)).collect::<Vec<_>>())
}

#[tokio::test]
async fn every_name_gets_a_certificate_over_http_01_and_a_restart_reuses_them() -> anyhow::Result<()> {
    let ca = start_ca().await?;
    let cfg = format!("[acme]\nenabled = true\ndirectory = \"{}/dir\"\nemail = \"ops@quark.test\"\n", ca.base);
    let mut s = TestServer::start_with(Options { extra_config: cfg, ..Default::default() }).await?;
    *ca.web.lock().expect("the lock") = s.http();
    let names = ["quark.test", "rooms.quark.test", "upload.quark.test"];
    issued(&s, &names).await?;
    assert!(ca.failed_checks.lock().expect("the lock").is_empty());
    let ordered: HashMap<String, usize> = ca.orders.lock().expect("the lock").iter().fold(HashMap::new(), |mut m, o| {
        *m.entry(o.name.clone()).or_default() += 1;
        m
    });
    assert_eq!(ordered.len(), 3, "one certificate per name: {ordered:?}");
    assert!(ordered.values().all(|n| *n == 1));

    // The answers are withdrawn once the CA has seen them.
    let token = ca.orders.lock().expect("the lock")[0].token.clone();
    let r = http_request(s.http().unwrap(), "GET", &format!("/.well-known/acme-challenge/{token}"), &[], b"").await?;
    assert_eq!(r.status, 404);

    // Clients get the new certificate on their next handshake, and the account was kept.
    let c = quark_testkit::Client::connect_tls(s.c2s_tls(), s.domain()).await?;
    drop(c);
    let data = s.srv.config().server.data_dir.join("acme");
    assert_eq!(std::fs::read_dir(&data)?.count(), 1, "one account file");

    let before = ca.orders.lock().expect("the lock").len();
    s.restart().await?;
    *ca.web.lock().expect("the lock") = s.http();
    issued(&s, &names).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(ca.orders.lock().expect("the lock").len(), before, "valid certificates aren't ordered again after a restart");
    Ok(())
}

#[tokio::test]
async fn a_failed_challenge_keeps_the_self_signed_certificate_and_startup_goes_on() -> anyhow::Result<()> {
    let ca = start_ca().await?;
    let cfg = format!("[acme]\nenabled = true\ndirectory = \"{}/dir\"\n", ca.base);
    let s = TestServer::start_with(Options { extra_config: cfg, ..Default::default() }).await?;
    // The CA is never told where the server is, so every check fails.
    *ca.web.lock().expect("the lock") = Some("127.0.0.1:9".parse()?);
    for _ in 0..200 {
        if ca.failed_checks.lock().expect("the lock").len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(ca.failed_checks.lock().expect("the lock").len(), 3, "each name was tried once, then waits");
    assert!(s.srv.certs.info("quark.test").is_some_and(|i| i.self_signed));
    s.add_user("sam", "correct horse").await?;
    s.login("sam", "correct horse").await?;
    Ok(())
}
