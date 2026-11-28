//! The web dashboard (docs/dashboard.md): signing in with the chat account, sessions, the
//! cookie and CSRF rule, no cross-origin access, what members may do, and update checks.

use crate::common;

use common::*;
use quark::accounts::{Imported, Role};
use quark_testkit::{http_request, HttpResponse, Options, TestServer};
use serde_json::{json, Value};

const CSRF: (&str, &str) = ("X-Quark-Dashboard", "1");
const JSON: (&str, &str) = ("Content-Type", "application/json");

fn body(r: &HttpResponse) -> Value {
    serde_json::from_slice(&r.body).unwrap_or(Value::Null)
}

async fn post(s: &TestServer, path: &str, headers: &[(&str, &str)], v: &Value) -> HttpResponse {
    let mut h = vec![JSON];
    h.extend_from_slice(headers);
    http_request(s.http().expect("web listener"), "POST", path, &h, v.to_string().as_bytes()).await.expect("an HTTP answer")
}

async fn sign_in_as(s: &TestServer, jid: &str, password: &str) -> HttpResponse {
    post(s, "/dashboard/api/session", &[CSRF], &json!({ "jid": jid, "password": password })).await
}

/// A signed-in session: the `Cookie` header value the browser would send.
async fn session(s: &TestServer, jid: &str, password: &str) -> String {
    let r = sign_in_as(s, jid, password).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(body(&r)["value"].get("token").is_none(), "the token never reaches page scripts");
    let cookie = r.header("set-cookie").expect("a cookie").split(';').next().unwrap_or_default().to_string();
    assert!(cookie.starts_with("quark_dash=") && cookie.len() > 40, "{cookie}");
    cookie
}

async fn call(s: &TestServer, cookie: &str, cmd: &str, args: Value) -> HttpResponse {
    post(s, "/dashboard/api/call", &[("Cookie", cookie), CSRF], &json!({ "cmd": cmd, "args": args })).await
}

async fn whoami(s: &TestServer, cookie: &str) -> u16 {
    http_request(s.http().expect("web listener"), "GET", "/dashboard/api/session", &[("Cookie", cookie)], b"")
        .await
        .expect("an HTTP answer")
        .status
}

#[tokio::test]
async fn meta_answers_without_signing_in() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let r = http_request(s.http().unwrap(), "GET", "/dashboard/api/meta", &[], b"").await?;
    assert_eq!(r.status, 200);
    let v = body(&r);
    assert_eq!((v["value"]["server"].clone(), v["value"]["hosts"].clone()), (json!("quark"), json!([s.domain()])));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    Ok(())
}

#[tokio::test]
async fn the_chat_password_signs_in_and_a_wrong_one_does_not() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    let ok = sign_in_as(&s, "Sam@quark.test", "correct horse").await;
    assert_eq!(ok.status, 200, "{}", ok.text());
    let v = body(&ok)["value"].clone();
    assert_eq!(v["user"], json!({ "jid": "sam@quark.test", "host": "quark.test", "role": "member" }));
    assert!(v["expires"].as_i64().unwrap() > quark_testkit::quark_core::time::now_ms());
    let cookie = ok.header("set-cookie").unwrap();
    for part in ["HttpOnly", "Secure", "SameSite=Strict", "Path=/dashboard"] {
        assert!(cookie.contains(part), "{cookie}");
    }
    // One domain: the bare name works too.
    assert_eq!(sign_in_as(&s, "sam", "correct horse").await.status, 200);

    let wrong = sign_in_as(&s, "sam@quark.test", "wrong horse").await;
    let nobody = sign_in_as(&s, "nobody@quark.test", "correct horse").await;
    let elsewhere = sign_in_as(&s, "sam@other.test", "correct horse").await;
    for r in [&wrong, &nobody, &elsewhere] {
        assert_eq!(r.status, 401);
        assert_eq!(body(r)["error"], "That name and password don't match.", "no hint which part was wrong");
        assert!(r.header("set-cookie").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn accounts_with_keys_for_only_one_scram_hash_sign_in() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let facts = Imported { role: Role::Member, enabled: true, created: None };
    for (i, user) in ["sha1", "sha256", "sha512"].into_iter().enumerate() {
        let mut k = quark::accounts::keys_for(&format!("{user} password"));
        for (j, slot) in k.keys.iter_mut().enumerate() {
            if j != i {
                *slot = None;
            }
        }
        s.srv.accounts.create_with_keys(s.domain(), user, &k, &facts).await?;
        assert_eq!(sign_in_as(&s, user, "wrong password").await.status, 401, "{user}");
        let r = sign_in_as(&s, user, &format!("{user} password")).await;
        assert_eq!(r.status, 200, "{user}: {}", r.text());
    }
    Ok(())
}

#[tokio::test]
async fn a_turned_off_account_is_told_only_with_the_right_password() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    let cookie = session(&s, "sam", "correct horse").await;
    s.set_enabled("sam", false).await?;
    assert_eq!(whoami(&s, &cookie).await, 401, "turning the account off ends its sessions");
    assert_eq!(sign_in_as(&s, "sam", "wrong horse").await.status, 401);
    let r = sign_in_as(&s, "sam", "correct horse").await;
    assert_eq!((r.status, body(&r)["code"].clone()), (403, json!("forbidden")));
    Ok(())
}

#[tokio::test]
async fn repeated_failures_are_slowed_down() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    for i in 0..6 {
        assert_eq!(sign_in_as(&s, &format!("guess{i}"), "nope nope").await.status, 401);
    }
    let r = sign_in_as(&s, "sam", "correct horse").await;
    assert_eq!(r.status, 429, "the address has to wait, even with the right password");
    assert_eq!(body(&r)["code"], "rate_limited");
    let secs: u64 = r.header("retry-after").expect("Retry-After").parse()?;
    assert!((1..=2).contains(&secs), "{secs}");
    Ok(())
}

#[tokio::test]
async fn the_cookie_needs_the_dashboard_header_to_change_anything() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_admin("root", "correct horse").await?;
    let cookie = session(&s, "root", "correct horse").await;
    let cookie_h = ("Cookie", cookie.as_str());
    let addr = s.http().unwrap();

    let r = http_request(addr, "GET", "/dashboard/api/session", &[cookie_h], b"").await?;
    assert_eq!((r.status, body(&r)["value"]["role"].clone()), (200, json!("admin")));

    let req = json!({ "cmd": "status", "args": {} });
    let r = post(&s, "/dashboard/api/call", &[cookie_h], &req).await;
    assert_eq!((r.status, body(&r)["code"].clone()), (403, json!("forbidden")));
    let r = post(&s, "/dashboard/api/call", &[cookie_h, ("X-Quark-Dashboard", "yes")], &req).await;
    assert_eq!(r.status, 403, "only the exact value counts");
    let r = post(&s, "/dashboard/api/call", &[cookie_h, CSRF], &req).await;
    assert_eq!((r.status, body(&r)["value"]["server"].clone()), (200, json!("quark")));

    // Signing in itself needs the header too, so no other site can sign a browser in.
    let r = post(&s, "/dashboard/api/session", &[], &json!({ "jid": "root", "password": "correct horse" })).await;
    assert_eq!(r.status, 403);

    // Signing out without the header is refused; with it, the session ends and the cookie goes.
    assert_eq!(http_request(addr, "DELETE", "/dashboard/api/session", &[cookie_h], b"").await?.status, 403);
    let r = http_request(addr, "DELETE", "/dashboard/api/session", &[cookie_h, CSRF], b"").await?;
    assert_eq!(r.status, 200);
    assert!(r.header("set-cookie").is_some_and(|c| c.contains("Max-Age=0")));
    assert_eq!(http_request(addr, "GET", "/dashboard/api/session", &[cookie_h], b"").await?.status, 401);
    Ok(())
}

#[tokio::test]
async fn other_sites_get_no_way_in_even_with_old_origins_config() -> anyhow::Result<()> {
    let opts = Options { extra_config: "[dashboard]\norigins = [\"https://dash.example\"]\n".into(), ..Default::default() };
    let s = TestServer::start_with(opts).await?;
    s.add_admin("root", "correct horse").await?;
    let addr = s.http().unwrap();
    let cookie = session(&s, "root", "correct horse").await;
    let token = cookie.trim_start_matches("quark_dash=");

    let preflight = [
        ("Origin", "https://dash.example"),
        ("Access-Control-Request-Method", "POST"),
        ("Access-Control-Request-Headers", "x-quark-dashboard"),
    ];
    let r = http_request(addr, "OPTIONS", "/dashboard/api/call", &preflight, b"").await?;
    assert!(r.status >= 400, "{}", r.status);
    assert!(r.header("access-control-allow-origin").is_none() && r.header("access-control-allow-headers").is_none());

    // The token as a bearer header is just a request without a session.
    let auth = format!("Bearer {token}");
    let req = json!({ "cmd": "status", "args": {} });
    let r = post(&s, "/dashboard/api/call", &[("Authorization", &auth), CSRF], &req).await;
    assert_eq!((r.status, body(&r)["code"].clone()), (401, json!("unauthorized")));
    let r = http_request(addr, "GET", "/dashboard/api/session", &[("Authorization", &auth)], b"").await?;
    assert_eq!(r.status, 401);

    let r = post(&s, "/dashboard/api/call", &[("Cookie", &cookie), CSRF, ("Origin", "https://dash.example")], &req).await;
    assert_eq!(r.status, 200);
    assert!(r.header("access-control-allow-origin").is_none(), "the browser keeps the answer from the other site");
    let r = http_request(addr, "GET", "/dashboard/api/meta", &[("Origin", "https://dash.example")], b"").await?;
    assert!(r.header("access-control-allow-origin").is_none());
    assert_eq!(whoami(&s, &format!("quark_dash={}", "x".repeat(43))).await, 401);
    Ok(())
}

#[tokio::test]
async fn members_only_reach_their_own_account() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    s.add_user("kim", "battery staple").await?;
    let sam = session(&s, "sam", "correct horse").await;
    let kim = session(&s, "kim", "battery staple").await;
    let host = s.domain();

    for (cmd, args) in [
        ("snapshot", json!({})),
        ("account.update", json!({ "host": host, "user": "kim", "password": "taken over" })),
        ("account.delete", json!({ "host": host, "user": "kim" })),
        ("config.get", json!({})),
        ("update.check", json!({})),
        ("update.install", json!({})),
        ("update.status", json!({})),
    ] {
        let r = call(&s, &sam, cmd, args).await;
        assert_eq!((r.status, body(&r)["code"].clone()), (403, json!("forbidden")), "{cmd}");
    }
    assert!(can_sign_in(&s, "kim", "battery staple").await, "kim's account is untouched");

    let me = body(&call(&s, &sam, "me.get", json!({ "jid": "kim@quark.test" })).await)["value"].clone();
    assert_eq!((me["jid"].clone(), me["role"].clone()), (json!("sam@quark.test"), json!("member")), "arguments can't name someone else");
    assert_eq!(body(&call(&s, &sam, "status", json!({})).await)["ok"], true);

    // Kim's dashboard session can't be ended from Sam's.
    let kims = body(&call(&s, &kim, "me.sessions", json!({})).await)["value"][0]["id"].as_str().unwrap().to_string();
    let r = body(&call(&s, &sam, "me.sessions.revoke", json!({ "id": kims })).await);
    assert_eq!(r["code"], "not_found");
    assert_eq!(whoami(&s, &kim).await, 200);
    Ok(())
}

#[tokio::test]
async fn members_sign_out_their_own_devices() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    s.add_user("kim", "battery staple").await?;
    let mut phone = s.login("sam", "correct horse").await?;
    let mut kims = s.login("kim", "battery staple").await?;
    let sam = session(&s, "sam", "correct horse").await;
    let me = body(&call(&s, &sam, "me.get", json!({})).await)["value"].clone();
    let devices = me["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    let resource = devices[0]["resource"].as_str().unwrap().to_string();

    let kim_res = kims.jid.clone().unwrap().split('/').nth(1).unwrap().to_string();
    if kim_res != resource {
        let r = body(&call(&s, &sam, "me.signout", json!({ "resource": kim_res })).await);
        assert_eq!(r["code"], "not_found", "another account's device isn't Sam's to end");
    }
    assert_eq!(body(&call(&s, &sam, "me.signout", json!({ "resource": resource })).await)["ok"], true);
    assert_eq!(stream_error(&mut phone).await, "reset");
    kims.send_raw("<presence/>").await?;
    assert!(s.srv.sessions.is_online(&quark_testkit::quark_core::Jid::parse("kim@quark.test")?));
    Ok(())
}

#[tokio::test]
async fn new_passwords_follow_the_minimum_length_setting() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    let sam = session(&s, "sam", "correct horse").await;
    let me = body(&call(&s, &sam, "me.get", json!({})).await)["value"].clone();
    assert_eq!(me["minPassword"], Value::Null, "off by default");
    let r = body(&call(&s, &sam, "me.password", json!({ "current": "correct horse", "next": "x" })).await);
    assert_eq!(r["ok"], true, "one character is enough: {r}");
    assert!(can_sign_in(&s, "sam", "x").await);

    let mut settings = admin_ok(&s, json!({ "cmd": "settings.get", "args": { "host": s.domain() } })).await;
    assert_eq!(settings["minPassword"], json!({ "on": false, "length": 8 }));
    settings["minPassword"] = json!({ "on": true, "length": 12 });
    let r = admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": s.domain(), "settings": settings } })).await;
    assert!(r["notes"].to_string().contains("at least 12 characters"), "{r}");
    let me = body(&call(&s, &sam, "me.get", json!({})).await)["value"].clone();
    assert_eq!(me["minPassword"], 12);
    let r = body(&call(&s, &sam, "me.password", json!({ "current": "x", "next": "eleven char" })).await);
    assert_eq!((r["code"].clone(), r["error"].clone()), (json!("invalid"), json!("Passwords here are at least 12 characters.")));
    let r = body(&call(&s, &sam, "me.password", json!({ "current": "x", "next": "twelve chars" })).await);
    assert_eq!(r["ok"], true, "{r}");

    // Gluon's settings have no minPassword: saving them leaves it as it was.
    let mut gluon = settings.clone();
    gluon.as_object_mut().unwrap().remove("minPassword");
    gluon.as_object_mut().unwrap().remove("lockout");
    gluon["history"] = json!("1m");
    admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": s.domain(), "settings": gluon } })).await;
    let now = admin_ok(&s, json!({ "cmd": "settings.get", "args": { "host": s.domain() } })).await;
    assert_eq!((now["minPassword"].clone(), now["history"].clone()), (json!({ "on": true, "length": 12 }), json!("1m")));
    // Out of range is refused.
    settings["minPassword"]["length"] = json!(129);
    let r = admin(&s, json!({ "cmd": "settings.set", "args": { "host": s.domain(), "settings": settings } })).await;
    assert_eq!(r["code"], "invalid", "{r}");
    Ok(())
}

/// Through a trusted proxy on loopback that says the client is `ip`.
async fn sign_in_from(s: &TestServer, ip: &str, jid: &str, password: &str) -> HttpResponse {
    let h = [CSRF, ("X-Forwarded-For", ip), ("X-Forwarded-Proto", "https")];
    post(s, "/dashboard/api/session", &h, &json!({ "jid": jid, "password": password })).await
}

#[tokio::test]
async fn one_account_is_locked_out_only_when_the_setting_says_so() -> anyhow::Result<()> {
    let opts = Options { extra_config: "[http]\ntrusted_proxies = [\"127.0.0.0/8\"]\n".into(), ..Default::default() };
    let s = TestServer::start_with(opts).await?;
    s.add_user("sam", "correct horse").await?;
    s.add_user("kim", "battery staple").await?;

    // Off (the default): 30 wrong passwords for sam from 30 addresses, and sam still gets in.
    for i in 0..30 {
        assert_eq!(sign_in_from(&s, &format!("192.0.2.{i}"), "sam", "wrong horse").await.status, 401, "try {i}");
    }
    assert_eq!(sign_in_from(&s, "198.51.100.1", "sam", "correct horse").await.status, 200);
    // One address that keeps failing still waits, whichever account it tries next.
    for _ in 0..6 {
        assert_eq!(sign_in_from(&s, "203.0.113.9", "sam", "wrong horse").await.status, 401);
    }
    assert_eq!(sign_in_from(&s, "203.0.113.9", "kim", "battery staple").await.status, 429);

    // On: after `tries` wrong passwords sam waits, from any address, even with the right one.
    let mut settings = admin_ok(&s, json!({ "cmd": "settings.get", "args": { "host": s.domain() } })).await;
    assert_eq!(settings["lockout"], json!({ "on": false, "tries": 10, "minutes": 5 }));
    settings["lockout"] = json!({ "on": true, "tries": 3, "minutes": 1 });
    admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": s.domain(), "settings": settings } })).await;
    for i in 0..3 {
        assert_eq!(sign_in_from(&s, &format!("192.0.2.{}", 100 + i), "sam", "wrong horse").await.status, 401);
    }
    assert_eq!(sign_in_from(&s, "198.51.100.2", "sam", "correct horse").await.status, 200, "3 are free, and a right one clears them");
    for i in 0..4 {
        assert_eq!(sign_in_from(&s, &format!("192.0.2.{}", 110 + i), "sam", "wrong horse").await.status, 401);
    }
    let r = sign_in_from(&s, "198.51.100.3", "sam", "correct horse").await;
    assert_eq!((r.status, body(&r)["code"].clone()), (429, json!("rate_limited")));
    let secs: u64 = r.header("retry-after").expect("Retry-After").parse()?;
    assert!((1..=2).contains(&secs), "{secs}");
    assert_eq!(sign_in_from(&s, "198.51.100.4", "kim", "battery staple").await.status, 200, "other accounts don't wait");

    // Saved without it (as Gluon does), the lockout stays on; turned off, the wait is lifted.
    let mut gluon = settings.clone();
    gluon.as_object_mut().unwrap().remove("lockout");
    admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": s.domain(), "settings": gluon } })).await;
    assert_eq!(sign_in_from(&s, "198.51.100.5", "sam", "correct horse").await.status, 429);
    settings["lockout"]["on"] = json!(false);
    let r = admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": s.domain(), "settings": settings } })).await;
    assert!(r["notes"].to_string().contains("limits per address"), "{r}");
    assert_eq!(sign_in_from(&s, "198.51.100.6", "sam", "correct horse").await.status, 200);
    Ok(())
}

#[tokio::test]
async fn a_new_password_ends_the_other_dashboard_sessions() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    let here = session(&s, "sam", "correct horse").await;
    let laptop = session(&s, "sam", "correct horse").await;

    let r = body(&call(&s, &here, "me.password", json!({ "current": "wrong horse", "next": "battery staple" })).await);
    assert_eq!(r["code"], "invalid");
    let r = body(&call(&s, &here, "me.password", json!({ "current": "correct horse", "next": "" })).await);
    assert_eq!(r["code"], "invalid", "never empty");
    let r = body(&call(&s, &here, "me.password", json!({ "current": "correct horse", "next": "battery staple" })).await);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(whoami(&s, &laptop).await, 401);
    assert_eq!(whoami(&s, &here).await, 200, "the session it was changed from stays");
    assert!(can_sign_in(&s, "sam", "battery staple").await);
    assert_eq!(sign_in_as(&s, "sam", "correct horse").await.status, 401);

    // An admin resetting it ends every session, this one too.
    admin_ok(&s, json!({ "cmd": "account.update", "args": { "host": s.domain(), "user": "sam", "password": "staple battery" } })).await;
    assert_eq!(whoami(&s, &here).await, 401);
    Ok(())
}

#[tokio::test]
async fn role_changes_and_deletion_end_sessions() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_admin("root", "correct horse").await?;
    s.add_user("sam", "battery staple").await?;
    let root = session(&s, "root", "correct horse").await;
    let sam = session(&s, "sam", "battery staple").await;
    let host = s.domain();

    // Setting the role it already has changes nothing.
    let r = call(&s, &root, "account.update", json!({ "host": host, "user": "sam", "role": "member" })).await;
    assert_eq!(body(&r)["ok"], true);
    assert_eq!(whoami(&s, &sam).await, 200);
    call(&s, &root, "account.update", json!({ "host": host, "user": "sam", "role": "admin" })).await;
    assert_eq!(whoami(&s, &sam).await, 401);

    let sam = session(&s, "sam", "battery staple").await;
    let snapshot = call(&s, &sam, "snapshot", json!({})).await;
    assert_eq!(snapshot.status, 200, "an admin now");
    assert_eq!(body(&call(&s, &root, "account.delete", json!({ "host": host, "user": "sam" })).await)["ok"], true);
    assert_eq!(whoami(&s, &sam).await, 401);
    Ok(())
}

#[tokio::test]
async fn members_invite_friends_only_when_sign_up_allows_it() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "correct horse").await?;
    let sam = session(&s, "sam", "correct horse").await;
    let inv = body(&call(&s, &sam, "me.invite", json!({})).await)["value"].clone();
    assert_eq!((inv["inviter"].clone(), inv["role"].clone()), (json!("sam@quark.test"), json!("member")));

    let mut settings = s.srv.host(s.domain()).unwrap().settings().as_ref().clone();
    settings.sign_up = quark::settings::SignUp::Closed;
    s.srv.set_settings(s.domain(), settings).await.map_err(anyhow::Error::msg)?;
    let r = call(&s, &sam, "me.invite", json!({})).await;
    assert_eq!((r.status, body(&r)["code"].clone()), (403, json!("forbidden")));
    Ok(())
}

#[tokio::test]
async fn admin_calls_answer_like_the_admin_api() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_admin("root", "correct horse").await?;
    let root = session(&s, "root", "correct horse").await;
    let r =
        call(&s, &root, "account.create", json!({ "host": s.domain(), "user": "new", "password": "pw for new", "role": "member" })).await;
    assert_eq!(body(&r), json!({ "ok": true, "value": true }));
    let r = call(&s, &root, "account.create", json!({ "host": s.domain(), "user": "new", "password": "pw for new" })).await;
    assert_eq!((r.status, body(&r)["code"].clone()), (200, json!("exists")));
    let r = call(&s, &root, "no.such", json!({})).await;
    assert_eq!(body(&r)["code"], "invalid");
    let snap = body(&call(&s, &root, "snapshot", json!({})).await);
    assert!(snap["value"]["hosts"][0]["accounts"].as_array().unwrap().iter().any(|a| a["user"] == "new"));
    Ok(())
}

#[tokio::test]
async fn the_ui_is_served_with_strict_headers_and_api_typos_are_json() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let addr = s.http().unwrap();
    for path in ["/dashboard", "/dashboard/", "/dashboard/accounts/sam"] {
        let r = http_request(addr, "GET", path, &[], b"").await?;
        assert_eq!(r.status, 200, "{path}");
        assert!(r.header("content-type").unwrap().starts_with("text/html"), "{path}");
        let csp = r.header("content-security-policy").unwrap();
        assert!(csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"), "{csp}");
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(r.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(r.header("cache-control"), Some("no-cache"));
    }
    let r = http_request(addr, "GET", "/dashboard/api/nope", &[], b"").await?;
    assert_eq!((r.status, body(&r)["code"].clone()), (404, json!("not_found")));
    if quark::dashboard::assets::built() {
        let r = http_request(addr, "GET", "/dashboard/assets/missing-file.js", &[], b"").await?;
        assert_eq!(r.status, 404);
    }
    Ok(())
}

#[tokio::test]
async fn the_dashboard_can_be_turned_off() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { extra_config: "[dashboard]\nenabled = false\n".into(), ..Default::default() }).await?;
    s.add_user("sam", "correct horse").await?;
    let addr = s.http().unwrap();
    assert_eq!(http_request(addr, "GET", "/dashboard", &[], b"").await?.status, 404);
    assert_eq!(http_request(addr, "GET", "/dashboard/api/meta", &[], b"").await?.status, 404);
    assert_eq!(sign_in_as(&s, "sam", "correct horse").await.status, 404);
    Ok(())
}

/// A stand-in for the GitHub releases API.
async fn fake_github(releases: Value) -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let app = axum::Router::new().route("/releases", axum::routing::get(move || async move { axum::Json(releases.clone()) }));
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(format!("http://127.0.0.1:{}/releases", addr.port()))
}

#[tokio::test]
async fn update_checks_report_the_newest_release_for_the_channel() -> anyhow::Result<()> {
    let url = fake_github(json!([
        { "tag_name": "v99.0.0-rc.1", "prerelease": true, "html_url": "https://example.test/rc", "body": "rc", "published_at": "2026-05-02T00:00:00Z", "assets": [] },
        { "tag_name": "v98.1.0", "prerelease": false, "html_url": "https://example.test/98", "body": "Fixes", "published_at": "2026-05-01T00:00:00Z", "assets": [] },
        { "tag_name": "v0.0.1", "prerelease": false, "assets": [] }
    ]))
    .await?;
    let cfg = format!("[update]\nauto = \"off\"\nreleases_url = \"{url}\"\n");
    let s = TestServer::start_with(Options { extra_config: cfg, ..Default::default() }).await?;
    s.add_admin("root", "correct horse").await?;
    let root = session(&s, "root", "correct horse").await;
    let v = body(&call(&s, &root, "update.check", json!({})).await)["value"].clone();
    assert_eq!(v["current"], env!("CARGO_PKG_VERSION"));
    assert_eq!((v["latest"].clone(), v["notes"].clone()), (json!("98.1.0"), json!("Fixes")), "stable skips the release candidate");
    assert_eq!(v["auto"], "off");
    assert_eq!(v["mode"], json!(quark::update::mode()));
    assert!(v["checkedAt"].as_i64().is_some());
    if quark::update::mode() == quark::update::Mode::Container {
        assert_eq!(v["canInstall"], false);
    }

    s.change_config(|c| c.update.channel = quark::config::UpdateChannel::Edge)?;
    // A check moments ago is reused until it goes stale; the admin socket asks again the same way.
    let cached = admin_ok(&s, json!({ "cmd": "update.check" })).await;
    assert_eq!(cached["latest"], "98.1.0");
    Ok(())
}

#[tokio::test]
async fn update_install_refuses_when_there_is_nothing_newer() -> anyhow::Result<()> {
    let url = fake_github(json!([{ "tag_name": "v0.0.1", "prerelease": false, "assets": [] }])).await?;
    let cfg = format!("[update]\nauto = \"off\"\nreleases_url = \"{url}\"\n");
    let s = TestServer::start_with(Options { extra_config: cfg, ..Default::default() }).await?;
    let r = admin(&s, json!({ "cmd": "update.install" })).await;
    assert_eq!(r["ok"], false);
    assert_eq!(r["code"], "invalid", "{r}");
    Ok(())
}

/// On a server with several domains, an admin of one names addresses in it only, however the
/// address is written: in `a@x/b@y` the account is on x.
#[tokio::test]
async fn domain_admins_cannot_reach_another_domain_through_a_resource() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { extra_config: "[[host]]\ndomain = \"other.test\"\n".into(), ..Default::default() }).await?;
    s.add_user("sam", password()).await?;
    s.srv.accounts.create("other.test", "dee", password(), Role::Admin).await?;
    if let Some(h) = s.srv.host("other.test") {
        h.set_role_cache("dee", Role::Admin);
    }
    let dee = session(&s, "dee@other.test", password()).await;
    let mut phone = s.login("sam", password()).await?;
    for (cmd, args) in [
        ("message.send", json!({ "from": "sam@quark.test/x@other.test", "to": "sam@quark.test", "body": "not from sam" })),
        ("message.send", json!({ "from": "dee@other.test", "to": "sam@quark.test", "body": "hi", "jid": "sam@quark.test/@other.test" })),
        ("room.destroy", json!({ "jid": "room@groups.quark.test/x@other.test" })),
        ("account.omemo", json!({ "jid": "sam@quark.test/@other.test" })),
    ] {
        let r = call(&s, &dee, cmd, args.clone()).await;
        assert_eq!((r.status, body(&r)["code"].clone()), (403, json!("forbidden")), "{cmd} {args}");
    }
    assert!(phone
        .recv_within(std::time::Duration::from_millis(300))
        .await?
        .is_none_or(|m| m.child_text("body", quark_testkit::quark_core::ns::CLIENT).is_none()));
    let r = call(&s, &dee, "account.omemo", json!({ "jid": "dee@other.test" })).await;
    assert_eq!(body(&r)["value"], json!({ "devices": [] }));
    Ok(())
}
