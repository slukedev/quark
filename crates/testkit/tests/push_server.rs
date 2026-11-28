//! The push app server (XEP-0357) on push.<domain>: devices register with an ad-hoc command,
//! servers publish to it, and it signs a content-free wake-up for an HTTPS gateway, here a stand-in
//! on this machine.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::Router;
use hmac::{Hmac, Mac};
use quark_testkit::quark_core::stanza::ErrorType;
use quark_testkit::quark_core::{ns, Condition, Element, Jid};
use quark_testkit::{message, Client, Options, TestServer, DOMAIN};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::common::{admin, admin_ok};

const SECRET: &str = "a-long-shared-secret-for-the-test-gateway";
const KEY_ID: &str = "quark-test";
const TOKEN: &str = "5f0c2a4b6d8e1f3a5c7e9b1d3f5a7c9e5f0c2a4b6d8e1f3a5c7e9b1d3f5a7c9e";
const QUIET: Duration = Duration::from_millis(400);

/// A gateway that records what it gets and answers with `status`.
#[derive(Clone, Default)]
struct Gateway {
    got: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    status: Arc<Mutex<u16>>,
}

impl Gateway {
    async fn start() -> anyhow::Result<(Gateway, String)> {
        let gw = Gateway { status: Arc::new(Mutex::new(200)), ..Default::default() };
        let app = Router::new()
            .route(
                "/xmpp",
                post(|State(gw): State<Gateway>, headers: HeaderMap, body: String| async move {
                    let v = serde_json::from_str(&body).unwrap_or(Value::Null);
                    gw.got.lock().expect("the lock").push((headers, v));
                    StatusCode::from_u16(*gw.status.lock().expect("the lock")).unwrap_or(StatusCode::OK)
                }),
            )
            .with_state(gw.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/xmpp", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok((gw, url))
    }

    fn answer(&self, status: u16) {
        *self.status.lock().expect("the lock") = status;
    }

    fn count(&self) -> usize {
        self.got.lock().expect("the lock").len()
    }

    /// Waits for the `n`th request (1-based) and returns its body, checking its signature.
    async fn nth(&self, n: usize) -> anyhow::Result<Value> {
        for _ in 0..250 {
            if let Some((h, v)) = self.got.lock().expect("the lock").get(n - 1).cloned() {
                let sig = h.get("x-quark-signature").and_then(|s| s.to_str().ok()).unwrap_or_default().to_string();
                assert_eq!(sig, sign(&v), "the gateway can check the signature from the body alone");
                return Ok(v);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::bail!("the gateway got no request #{n}")
    }
}

/// What the gateway computes: HMAC-SHA256 over the body's fields, one per line.
fn sign(v: &Value) -> String {
    let s = |k: &str| match &v[k] {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let text = ["key", "id", "ts", "platform", "token", "topic", "environment", "priority", "account", "count"]
        .iter()
        .fold("quark-push-v1".to_string(), |acc, k| format!("{acc}\n{}", s(k)));
    let mut m = <Hmac<Sha256>>::new_from_slice(SECRET.as_bytes()).expect("any key length");
    m.update(text.as_bytes());
    format!("v1={}", hex(&m.finalize().into_bytes()))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn gateway_config(url: &str, extra: &str) -> String {
    format!("[push_gateway]\nurl = \"{url}\"\nkey_id = \"{KEY_ID}\"\nsecret = \"{SECRET}\"\n{extra}")
}

async fn server(domain: &str, url: &str, extra: &str, federated: bool) -> anyhow::Result<TestServer> {
    let s = TestServer::start_with(Options { domain: Some(domain.into()), extra_config: gateway_config(url, extra), ..Default::default() })
        .await?;
    s.set_settings(|st| {
        st.push_server.on = true;
        st.push_server.federated = federated;
    })
    .await?;
    Ok(s)
}

fn field(var: &str, value: &str) -> Element {
    Element::new("field", ns::DATA_FORMS).attr_set("var", var).text_child("value", ns::DATA_FORMS, value)
}

fn value(x: &Element, var: &str) -> Option<String> {
    x.children().find(|f| f.attr("var") == Some(var)).and_then(|f| f.child_text("value", ns::DATA_FORMS))
}

fn condition(iq: &Element) -> String {
    crate::common::condition(iq)
}

fn register_cmd(device: &str, token: &str, account: &str) -> Element {
    Element::new("command", ns::COMMANDS).attr_set("node", "register-push-apns").attr_set("action", "complete").child(
        Element::new("x", ns::DATA_FORMS)
            .attr_set("type", "submit")
            .child(field("token", token))
            .child(field("device-id", device))
            .child(field("topic", "dev.xenia.matrix"))
            .child(field("environment", "sandbox"))
            .child(field("account", account)),
    )
}

/// Registers a device and returns (node, secret).
async fn register(c: &mut Client, service: &str, device: &str, token: &str) -> anyhow::Result<(String, String)> {
    let r = c.iq_set(Some(service), register_cmd(device, token, "acct-7")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let cmd = r.get_child("command", ns::COMMANDS).expect("a command result");
    assert_eq!(cmd.attr("status"), Some("completed"));
    let x = cmd.get_child("x", ns::DATA_FORMS).expect("the node and secret");
    assert_eq!(value(x, "jid").as_deref(), Some(service));
    Ok((value(x, "node").unwrap_or_default(), value(x, "secret").unwrap_or_default()))
}

fn enable(service: &str, node: &str, secret: &str) -> Element {
    Element::new("enable", ns::PUSH).attr_set("jid", service).attr_set("node", node).child(
        Element::new("x", ns::DATA_FORMS)
            .attr_set("type", "submit")
            .child(field("FORM_TYPE", "http://jabber.org/protocol/pubsub#publish-options"))
            .child(field("secret", secret)),
    )
}

/// A publish as a server sends it, from `from` (an account's bare JID).
fn publish(from: &str, service: &str, node: &str, secret: &str) -> Element {
    let note = Element::new("notification", ns::PUSH).child(
        Element::new("x", ns::DATA_FORMS)
            .attr_set("type", "submit")
            .child(field("FORM_TYPE", "urn:xmpp:push:summary"))
            .child(field("message-count", "2"))
            .child(field("last-message-sender", "mallory@evil.test"))
            .child(field("last-message-body", "the plans")),
    );
    Element::new("iq", ns::CLIENT).attr_set("type", "set").attr_set("from", from).attr_set("to", service).child(
        Element::new("pubsub", ns::PUBSUB)
            .child(Element::new("publish", ns::PUBSUB).attr_set("node", node).child(Element::new("item", ns::PUBSUB).child(note)))
            .child(
                Element::new("publish-options", ns::PUBSUB).child(
                    Element::new("x", ns::DATA_FORMS)
                        .attr_set("type", "submit")
                        .child(field("FORM_TYPE", "http://jabber.org/protocol/pubsub#publish-options"))
                        .child(field("secret", secret)),
                ),
            ),
    )
}

async fn nodes(s: &TestServer) -> anyhow::Result<i64> {
    Ok(s.srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM push_server_nodes", quark::db::params![], |r| r.get(0))).await?)
}

async fn wait_offline(s: &TestServer, jid: &str) -> anyhow::Result<()> {
    let j = Jid::parse(jid)?;
    for _ in 0..100 {
        if s.srv.sessions.get(&j).is_none() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    anyhow::bail!("{jid} is still online")
}

#[tokio::test]
async fn a_device_registered_here_is_woken_through_the_gateway_without_the_message() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("alice", "password-a").await?;
    s.add_user("bob", "password-b").await?;
    let mut alice = s.online("alice", "password-a", "laptop").await?;
    let mut bob = s.online("bob", "password-b", "phone").await?;

    let items = bob.iq_get(Some(DOMAIN), Element::new("query", ns::DISCO_ITEMS)).await?;
    assert!(items.to_xml().contains(&service), "{items}");
    let info = bob.iq_get(Some(&service), Element::new("query", ns::DISCO_INFO)).await?;
    let q = info.get_child("query", ns::DISCO_INFO).unwrap();
    assert!(q.children().any(|c| c.attr("category") == Some("pubsub") && c.attr("type") == Some("push")), "{info}");
    let cmds = bob.iq_get(Some(&service), Element::new("query", ns::DISCO_ITEMS).attr_set("node", ns::COMMANDS)).await?;
    assert!(cmds.to_xml().contains("register-push-apns") && cmds.to_xml().contains("unregister-push-fcm"), "{cmds}");

    let (node, secret) = register(&mut bob, &service, "ios-device-1", TOKEN).await?;
    assert!(node.len() >= 32 && secret.len() >= 40, "unguessable: {node} {secret}");
    let r = bob.iq_set(None, enable(&service, &node, &secret)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/phone")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "the secret plan is…")).await?;
    let body = gw.nth(1).await?;
    assert_eq!(
        body,
        json!({
            "v": 1, "key": KEY_ID, "id": body["id"], "ts": body["ts"], "platform": "apns", "token": TOKEN,
            "topic": "dev.xenia.matrix", "environment": "sandbox", "priority": "high", "account": "acct-7", "count": 1,
        })
    );
    assert_eq!(body["id"].as_str().map(str::len), Some(32));
    let now = quark_testkit::quark_core::time::now_ms();
    assert!((now - body["ts"].as_i64().unwrap_or_default()).abs() < 60_000);
    let raw = body.to_string();
    assert!(!raw.contains("plan") && !raw.contains("alice") && !raw.contains(&secret), "{raw}");

    // A read marker is a quiet one.
    let marker = Element::new("message", ns::CLIENT)
        .attr_set("to", format!("bob@{DOMAIN}"))
        .attr_set("type", "chat")
        .child(Element::new("displayed", ns::CHAT_MARKERS).attr_set("id", "m1"));
    alice.send(&marker).await?;
    assert_eq!(gw.nth(2).await?["priority"], "normal");

    // Registering again keeps the node and changes the secret; the old one stops working.
    let mut bob = s.login_as("bob", "password-b", "phone2").await?;
    let (again, fresh) = register(&mut bob, &service, "ios-device-1", TOKEN).await?;
    assert_eq!(again, node);
    assert_ne!(fresh, secret);
    let e = s.srv.request(publish(&format!("bob@{DOMAIN}"), &service, &node, &secret), QUIET * 5).await.unwrap_err();
    assert_eq!(e.condition, Condition::Forbidden);
    s.srv.request(publish(&format!("bob@{DOMAIN}"), &service, &node, &fresh), QUIET * 5).await.expect("the new secret works");
    assert_eq!(gw.nth(3).await?["count"], 2, "the summary's count goes through, the sender and body don't");
    assert!(!gw.nth(3).await?.to_string().contains("mallory"));

    // Unregistering removes the device.
    let un = Element::new("command", ns::COMMANDS)
        .attr_set("node", "unregister-push-apns")
        .attr_set("action", "complete")
        .child(Element::new("x", ns::DATA_FORMS).attr_set("type", "submit").child(field("device-id", "ios-device-1")));
    let r = bob.iq_set(Some(&service), un.clone()).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    assert_eq!(nodes(&s).await?, 0);
    let r = bob.iq_set(Some(&service), un).await?;
    assert_eq!(condition(&r), "item-not-found");
    Ok(())
}

#[tokio::test]
async fn publishes_need_the_secret_the_owners_domain_and_a_bare_jid() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let (node, secret) = register(&mut bob, &service, "d1", TOKEN).await?;
    let bare = format!("bob@{DOMAIN}");
    let ask = |iq: Element| s.srv.request(iq, Duration::from_secs(5));

    let e = ask(publish(&bare, &service, &node, "not-the-secret")).await.unwrap_err();
    assert_eq!((e.condition, e.kind), (Condition::Forbidden, ErrorType::Auth));
    let e = ask(publish(&bare, &service, "no-such-node", &secret)).await.unwrap_err();
    assert_eq!(e.condition, Condition::ItemNotFound);
    // Another domain (here one served alongside, so the answer comes back) can't push to this
    // domain's nodes, even with the secret.
    s.change_config(|c| c.hosts.push(quark::config::HostConfig { domain: "other.test".into(), admins: Vec::new(), settings: None }))?;
    s.srv.accounts.create("other.test", "mallory", "password-m", quark::accounts::Role::Member).await?;
    let e = ask(publish("mallory@other.test", &service, &node, &secret)).await.unwrap_err();
    assert_eq!(e.condition, Condition::ItemNotFound);
    // Devices don't publish; their server does.
    let from_device = publish(&bare, &service, &node, &secret).first_child().cloned().unwrap();
    let r = bob.iq_set(Some(&service), from_device).await?;
    assert_eq!(condition(&r), "forbidden", "{r}");
    let mut no_options = publish(&bare, &service, &node, &secret);
    no_options.get_child_mut("pubsub", ns::PUBSUB).unwrap().remove_child("publish-options", ns::PUBSUB);
    assert_eq!(ask(no_options).await.unwrap_err().condition, Condition::Forbidden);
    assert_eq!(gw.count(), 0, "none of these reached the gateway");

    // A domain JID publishing for its accounts (older servers) is fine.
    ask(publish(DOMAIN, &service, &node, &secret)).await.expect("the account's server may publish as itself");
    assert_eq!(gw.count(), 1);

    // Malformed registrations get plain errors.
    for bad in [register_cmd("d2", "not-hex", "a"), register_cmd("d 2", TOKEN, "a"), register_cmd("d2", TOKEN, "a\nb")] {
        let r = bob.iq_set(Some(&service), bad).await?;
        assert_eq!(condition(&r), "bad-request", "{r}");
    }
    let r = bob.iq_set(Some(&service), Element::new("command", ns::COMMANDS).attr_set("node", "register-push-apns")).await?;
    let cmd = r.get_child("command", ns::COMMANDS).expect("executing without a form shows the form");
    assert_eq!(cmd.attr("status"), Some("executing"));
    let r = bob.iq_set(Some(&service), Element::new("command", ns::COMMANDS).attr_set("node", "format-disk")).await?;
    assert_eq!(condition(&r), "item-not-found");
    Ok(())
}

#[tokio::test]
async fn pushes_are_rate_limited_per_device_and_accounts_capped() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "pushes_per_minute = 2\nmax_devices = 2\n", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let (node, secret) = register(&mut bob, &service, "d1", TOKEN).await?;
    let bare = format!("bob@{DOMAIN}");
    for _ in 0..2 {
        s.srv.request(publish(&bare, &service, &node, &secret), Duration::from_secs(5)).await.expect("within the limit");
    }
    let e = s.srv.request(publish(&bare, &service, &node, &secret), Duration::from_secs(5)).await.unwrap_err();
    assert_eq!((e.condition, e.kind), (Condition::ResourceConstraint, ErrorType::Wait), "a wait error, so servers keep the registration");
    assert_eq!(gw.count(), 2);

    // Another device has its own allowance; a third one pushes out the least recently used.
    tokio::time::sleep(Duration::from_millis(5)).await;
    let (other, other_secret) = register(&mut bob, &service, "d2", &"ab".repeat(32)).await?;
    s.srv.request(publish(&bare, &service, &other, &other_secret), Duration::from_secs(5)).await.expect("its own bucket");
    tokio::time::sleep(Duration::from_millis(5)).await;
    register(&mut bob, &service, "d3", &"cd".repeat(32)).await?;
    assert_eq!(nodes(&s).await?, 2);
    let e = s.srv.request(publish(&bare, &service, &node, &secret), Duration::from_secs(5)).await.unwrap_err();
    assert_eq!(e.condition, Condition::ItemNotFound, "d1 was the least recently used");
    Ok(())
}

#[tokio::test]
async fn a_dead_token_removes_the_node_and_the_users_registration() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("alice", "password-a").await?;
    s.add_user("bob", "password-b").await?;
    let mut alice = s.online("alice", "password-a", "laptop").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let (node, secret) = register(&mut bob, &service, "d1", TOKEN).await?;
    bob.iq_set(None, enable(&service, &node, &secret)).await?;

    // A gateway failure is something to retry: nothing is removed.
    gw.answer(502);
    let e = s.srv.request(publish(&format!("bob@{DOMAIN}"), &service, &node, &secret), Duration::from_secs(5)).await.unwrap_err();
    assert_eq!(e.kind, ErrorType::Wait);
    assert_eq!(nodes(&s).await?, 1);

    // Apple says the app is gone: the node goes, and bob's server drops the registration.
    gw.answer(410);
    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/phone")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "hello?")).await?;
    gw.nth(2).await?;
    let regs = || async {
        s.srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM push_registrations", quark::db::params![], |r| r.get::<_, i64>(0))).await
    };
    for _ in 0..100 {
        if regs().await? == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(nodes(&s).await?, 0);
    assert_eq!(regs().await?, 0);
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "still there?")).await?;
    tokio::time::sleep(QUIET).await;
    assert_eq!(gw.count(), 2, "no more wake-ups for a dead token");
    Ok(())
}

#[tokio::test]
async fn a_gateway_refusing_the_device_removes_its_node_but_not_over_this_servers_setup() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let (node, secret) = register(&mut bob, &service, "d1", TOKEN).await?;
    let push = || s.srv.request(publish(&format!("bob@{DOMAIN}"), &service, &node, &secret), Duration::from_secs(5));

    // A wrong secret or clock, a firewall, a wrong URL: every device would go, so none does.
    for status in [401, 403, 404, 409, 415] {
        gw.answer(status);
        let e = push().await.unwrap_err();
        assert_eq!(e.kind, ErrorType::Wait, "{status}");
        assert_eq!(nodes(&s).await?, 1, "{status}");
    }

    // A platform the gateway doesn't serve will never work: the node goes, like a dead token.
    gw.answer(422);
    assert_eq!(push().await.unwrap_err().condition, Condition::ItemNotFound);
    assert_eq!(nodes(&s).await?, 0);
    assert_eq!(gw.count(), 6);
    Ok(())
}

#[tokio::test]
async fn accounts_on_another_server_register_and_get_pushes_over_federation() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let b = server("b.test", &url, "", true).await?;
    let a = TestServer::start_with(Options { domain: Some("a.test".into()), ..Default::default() }).await?;
    a.route("b.test", &b.s2s().to_string())?;
    a.route("push.b.test", &b.s2s().to_string())?;
    b.route("a.test", &a.s2s().to_string())?;
    a.add_user("alice", "password-a").await?;
    a.add_user("carol", "password-c").await?;
    let mut alice = a.login_as("alice", "password-a", "phone").await?;
    let mut carol = a.online("carol", "password-c", "laptop").await?;

    let (node, secret) = register(&mut alice, "push.b.test", "d1", TOKEN).await?;
    let r = alice.iq_set(None, enable("push.b.test", &node, &secret)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    alice.close().await?;
    wait_offline(&a, "alice@a.test/phone").await?;
    carol.send(&message("alice@a.test", "chat", "lunch?")).await?;
    let body = gw.nth(1).await?;
    assert_eq!((body["token"].as_str(), body["priority"].as_str()), (Some(TOKEN), Some("high")));

    // Closed to other servers, the same registration is refused and the node stops working.
    b.set_settings(|st| st.push_server.federated = false).await?;
    let mut alice = a.login_as("alice", "password-a", "phone").await?;
    let r = alice.iq_set(Some("push.b.test"), register_cmd("d2", TOKEN, "x")).await?;
    assert_eq!(condition(&r), "forbidden", "{r}");
    alice.close().await?;
    wait_offline(&a, "alice@a.test/phone").await?;
    carol.send(&message("alice@a.test", "chat", "hello?")).await?;
    tokio::time::sleep(QUIET * 2).await;
    assert_eq!(gw.count(), 1);
    Ok(())
}

#[tokio::test]
async fn the_push_server_is_off_by_default_and_follows_settings_and_config() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let items = bob.iq_get(Some(DOMAIN), Element::new("query", ns::DISCO_ITEMS)).await?;
    assert!(!items.to_xml().contains(&service), "{items}");

    // On without a gateway: listed, but registrations are refused, and the admin is told why.
    let mut settings = admin_ok(&s, json!({ "cmd": "settings.get", "args": { "host": DOMAIN } })).await;
    assert_eq!(settings["pushServer"], json!({ "on": false, "host": service, "federated": false }));
    settings["pushServer"]["on"] = json!(true);
    let r = admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": DOMAIN, "settings": settings } })).await;
    assert!(r["notes"].to_string().contains("[push_gateway]"), "{r}");
    let r = bob.iq_set(Some(&service), register_cmd("d1", TOKEN, "a")).await?;
    assert_eq!(condition(&r), "service-unavailable", "{r}");
    let snap = admin_ok(&s, json!({ "cmd": "snapshot", "args": {} })).await;
    assert_eq!(snap["hosts"][0]["pushHost"], service.as_str());
    assert!(snap["hosts"][0]["modules"].to_string().contains("push_appserver"));

    // Gluon's settings have no pushServer: saving them leaves it as it was.
    let mut gluon = settings.clone();
    gluon.as_object_mut().unwrap().remove("pushServer");
    gluon["signUp"] = json!("open");
    admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": DOMAIN, "settings": gluon } })).await;
    assert!(s.srv.host(DOMAIN).unwrap().settings().push_server.on);

    // It can't take an address something else uses.
    settings["pushServer"]["host"] = json!(format!("upload.{DOMAIN}"));
    let r = admin(&s, json!({ "cmd": "settings.set", "args": { "host": DOMAIN, "settings": settings } })).await;
    assert_eq!(r["code"], "invalid", "{r}");
    Ok(())
}

#[tokio::test]
async fn unused_devices_and_deleted_accounts_are_forgotten() -> anyhow::Result<()> {
    let (_gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "keep_days = 7\n", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    s.add_user("dan", "password-d").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let mut dan = s.login_as("dan", "password-d", "phone").await?;
    register(&mut bob, &service, "d1", TOKEN).await?;
    register(&mut dan, &service, "d1", TOKEN).await?;
    assert_eq!(nodes(&s).await?, 2);

    let now = quark_testkit::quark_core::time::now_ms();
    assert_eq!(quark::modules::push_server::sweep(&s.srv, now + 6 * 86_400_000).await, 0);
    dan.close().await?;
    admin_ok(&s, json!({ "cmd": "account.delete", "args": { "host": DOMAIN, "user": "dan" } })).await;
    assert_eq!(nodes(&s).await?, 1);
    assert_eq!(quark::modules::push_server::sweep(&s.srv, now + 8 * 86_400_000).await, 1);
    assert_eq!(nodes(&s).await?, 0);
    Ok(())
}
