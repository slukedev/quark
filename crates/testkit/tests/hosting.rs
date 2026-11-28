//! Running behind a TCP proxy that passes connections through (Fly.io): PROXY protocol headers
//! on every TCP listener, Quark's own HTTPS listener, and plain HTTP sent there.

use quark::proxy::header;
use quark_testkit::{http_request, http_request_with_prefix, https_request, Client, Options, TestServer};
use serde_json::{json, Value};

const CLIENT: &str = "203.0.113.77:50123";

fn behind_proxy() -> Options {
    Options { listen_extra: "proxy_protocol = [\"127.0.0.0/8\"]\nhttps = [\"127.0.0.1:0\"]".into(), ..Default::default() }
}

fn proxy_header(to: std::net::SocketAddr) -> Vec<u8> {
    header(CLIENT.parse().expect("an address"), to)
}

#[tokio::test]
async fn a_chat_client_behind_the_proxy_is_known_by_its_own_address() -> anyhow::Result<()> {
    let s = TestServer::start_with(behind_proxy()).await?;
    s.add_user("sam", "correct horse").await?;
    let mut c = Client::connect_with_prefix(s.c2s(), s.domain(), &proxy_header(s.c2s())).await?;
    c.starttls().await?;
    c.auth_scram("SCRAM-SHA-256", "sam", "correct horse").await?;
    c.bind(Some("phone")).await?;
    let sessions = s.srv.sessions.on_host(s.domain());
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].info.ip, Some("203.0.113.77".parse()?));

    // A connection from the proxy without a header (its health check) keeps its own address.
    let mut direct = s.login_as("sam", "correct horse", "laptop").await?;
    direct.send_raw("<presence/>").await?;
    let ips: Vec<_> = s.srv.sessions.on_host(s.domain()).iter().map(|h| h.info.ip).collect();
    assert!(ips.contains(&Some("127.0.0.1".parse()?)), "{ips:?}");
    Ok(())
}

#[tokio::test]
async fn a_broken_header_from_the_proxy_network_is_dropped() -> anyhow::Result<()> {
    let s = TestServer::start_with(behind_proxy()).await?;
    let mut bad = proxy_header(s.c2s());
    bad[12] = 0x11; // version 1
    assert!(Client::connect_with_prefix(s.c2s(), s.domain(), &bad).await.is_err());
    Ok(())
}

#[tokio::test]
async fn without_the_setting_a_header_is_just_garbage() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let web = s.http().expect("web listener");
    let r = http_request_with_prefix(web, &proxy_header(web), "GET", "/health", &[]).await;
    assert!(r.map_or(true, |r| r.status >= 400), "nobody else can claim an address");
    Ok(())
}

#[tokio::test]
async fn plain_http_is_sent_to_https_except_challenges_and_health_checks() -> anyhow::Result<()> {
    let s = TestServer::start_with(behind_proxy()).await?;
    let (plain, tls) = (s.web_ports()[0], s.web_ports()[1]);
    let hdr = proxy_header(plain);
    let r = http_request_with_prefix(plain, &hdr, "GET", "/dashboard/people?x=1", &[]).await?;
    assert_eq!(r.status, 308);
    assert_eq!(r.header("location"), Some("https://quark.test/dashboard/people?x=1"), "behind the proxy the public port is 443");
    let r = http_request(plain, "POST", "/http-bind", &[], b"<body/>").await?;
    assert_eq!(r.status, 308, "every method, so nothing is sent in the clear twice");
    let r = http_request_with_prefix(plain, &hdr, "GET", "/health", &[]).await?;
    assert_eq!(r.status, 200);
    let r = http_request(plain, "GET", "/metrics", &[], b"").await?;
    assert_eq!(r.status, 200, "local scrapers keep plain HTTP");
    let r = http_request_with_prefix(plain, &hdr, "GET", "/metrics", &[]).await?;
    assert_ne!(r.status, 200, "and the internet still can't read it");
    let r = http_request_with_prefix(plain, &hdr, "GET", "/.well-known/acme-challenge/unknown", &[]).await?;
    assert_eq!(r.status, 404, "challenges are answered on plain HTTP");
    let r = http_request(plain, "GET", "/", &[("Host", "bad host")], b"").await?;
    assert_eq!(r.status, 400);

    let r = https_request(tls, &hdr, "quark.test", "GET", "/dashboard/api/meta", &[], b"").await?;
    assert_eq!(r.status, 200, "{}", r.text());
    Ok(())
}

#[tokio::test]
async fn without_a_proxy_the_redirect_names_the_https_port() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { listen_extra: "https = [\"127.0.0.1:0\"]".into(), ..Default::default() }).await?;
    let (plain, tls) = (s.web_ports()[0], s.web_ports()[1]);
    let r = http_request(plain, "GET", "/dashboard", &[], b"").await?;
    assert_eq!(r.header("location").map(String::from), Some(format!("https://quark.test:{}/dashboard", tls.port())));
    Ok(())
}

#[tokio::test]
async fn web_rate_limits_count_each_client_behind_the_proxy_on_its_own() -> anyhow::Result<()> {
    let s = TestServer::start_with(behind_proxy()).await?;
    s.add_user("sam", "correct horse").await?;
    let tls = s.web_ports()[1];
    let sign_in = |from: &'static str, password: &'static str| async move {
        let hdr = header(from.parse().expect("an address"), tls);
        let body = json!({ "jid": "sam", "password": password }).to_string();
        let headers = [("Content-Type", "application/json"), ("X-Quark-Dashboard", "1")];
        https_request(tls, &hdr, "quark.test", "POST", "/dashboard/api/session", &headers, body.as_bytes()).await.map(|r| r.status)
    };
    for _ in 0..6 {
        assert_eq!(sign_in("203.0.113.77:1000", "wrong horse").await?, 401);
    }
    assert_eq!(sign_in("203.0.113.77:1001", "correct horse").await?, 429, "that client has to wait");
    assert_eq!(sign_in("198.51.100.20:2000", "correct horse").await?, 200, "another client behind the same proxy doesn't");
    let r = https_request(tls, b"", "quark.test", "GET", "/dashboard/api/session", &[], b"").await?;
    let v: Value = serde_json::from_slice(&r.body)?;
    assert_eq!((r.status, v["code"].clone()), (401, json!("unauthorized")));
    Ok(())
}
