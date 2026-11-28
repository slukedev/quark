//! The push app server (XEP-0357) on push.<domain>: devices register with an ad-hoc command,
//! servers publish to it, and it signs a content-free wake-up for an HTTPS gateway, here a stand-in
//! on this machine.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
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

#[derive(Clone, Copy)]
enum Answer {
    Status(u16),
    /// 200 and then a body that never ends.
    Flood,
}

/// A gateway that records what it gets and answers, after `delay`, with `answer`.
#[derive(Clone)]
struct Gateway {
    got: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    answer: Arc<Mutex<Answer>>,
    delay: Arc<Mutex<Duration>>,
}

impl Gateway {
    async fn start() -> anyhow::Result<(Gateway, String)> {
        let gw =
            Gateway { got: Arc::default(), answer: Arc::new(Mutex::new(Answer::Status(200))), delay: Arc::new(Mutex::new(Duration::ZERO)) };
        let app = Router::new()
            .route(
                "/xmpp",
                post(|State(gw): State<Gateway>, headers: HeaderMap, body: String| async move {
                    let v = serde_json::from_str(&body).unwrap_or(Value::Null);
                    gw.got.lock().expect("the lock").push((headers, v));
                    let (answer, delay) = (*gw.answer.lock().expect("the lock"), *gw.delay.lock().expect("the lock"));
                    tokio::time::sleep(delay).await;
                    match answer {
                        Answer::Status(s) => StatusCode::from_u16(s).unwrap_or(StatusCode::OK).into_response(),
                        Answer::Flood => {
                            let chunk = || Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![b'x'; 64 * 1024]));
                            Response::new(Body::from_stream(futures_util::stream::repeat_with(chunk)))
                        }
                    }
                }),
            )
            .with_state(gw.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/xmpp", listener.local_addr()?);
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok((gw, url))
    }

    fn answer(&self, status: u16) {
        self.set(Answer::Status(status));
    }

    fn set(&self, answer: Answer) {
        *self.answer.lock().expect("the lock") = answer;
    }

    fn delay(&self, d: Duration) {
        *self.delay.lock().expect("the lock") = d;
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

fn error_type(iq: &Element) -> Option<String> {
    iq.get_child("error", ns::CLIENT).and_then(|e| e.attr("type")).map(str::to_string)
}

/// Stores `n` devices with `service` straight in the database, the `i`th owned by `who(i)`
/// (domain, bare JID), each with device id `x`.
async fn fill(s: &TestServer, service: &str, who: impl Fn(usize) -> (String, String) + Send + 'static, n: usize) -> anyhow::Result<()> {
    let service = service.to_string();
    s.srv
        .db
        .write(move |t| {
            let mut q = t.prepare(
                "INSERT INTO push_server_nodes (service, node, owner, owner_domain, platform, device, token, secret_hash, created, used)
                 VALUES (?1, ?2, ?3, ?4, 'apns', 'x', ?2, zeroblob(32), ?5, ?5)",
            )?;
            let now = quark_testkit::quark_core::time::now_ms();
            for i in 0..n {
                let (domain, owner) = who(i);
                q.execute(quark::db::params![service, format!("filler-{i}"), owner, domain, now])?;
            }
            Ok(())
        })
        .await?;
    Ok(())
}

fn other_token(i: u32) -> String {
    format!("{i:064x}")
}

#[tokio::test]
async fn registering_again_replaces_and_registrations_are_checked_and_rate_limited() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    s.add_user("dan", "password-d").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let bare = format!("bob@{DOMAIN}");
    let ask = |iq: Element| s.srv.request(iq, Duration::from_secs(5));

    let fcm = |device: &str, token: &str| {
        Element::new("command", ns::COMMANDS).attr_set("node", "register-push-fcm").attr_set("action", "complete").child(
            Element::new("x", ns::DATA_FORMS).attr_set("type", "submit").child(field("token", token)).child(field("android-id", device)),
        )
    };
    let oversized = [
        register_cmd("d1", &"ab".repeat(101), "a"),
        register_cmd("d1", &TOKEN[1..], "a"),
        register_cmd(&"d".repeat(129), TOKEN, "a"),
        register_cmd("d1", TOKEN, &"a".repeat(129)),
        fcm("d1", &"a".repeat(4097)),
        fcm("d1", "spaces are not in tokens, whatever their length"),
    ];
    for bad in oversized {
        let r = bob.iq_set(Some(&service), bad).await?;
        assert_eq!(condition(&r), "bad-request", "{r}");
    }
    assert_eq!(nodes(&s).await?, 0);

    // The same device registering again is one device, with the latest token and secret.
    let (node, first) = register(&mut bob, &service, "d1", TOKEN).await?;
    let (again, secret) = register(&mut bob, &service, "d1", &other_token(1)).await?;
    assert_eq!((again.as_str(), nodes(&s).await?), (node.as_str(), 1));
    assert_eq!(ask(publish(&bare, &service, &node, &first)).await.unwrap_err().condition, Condition::Forbidden);
    ask(publish(&bare, &service, &node, &secret)).await.expect("the latest secret works");
    assert_eq!(gw.nth(1).await?["token"], other_token(1));
    // The token showing up under another device id (the app was reinstalled) moves it there.
    let (moved, moved_secret) = register(&mut bob, &service, "d2", &other_token(1)).await?;
    assert_ne!(moved, node);
    assert_eq!(nodes(&s).await?, 1);
    assert_eq!(ask(publish(&bare, &service, &node, &secret)).await.unwrap_err().condition, Condition::ItemNotFound);
    ask(publish(&bare, &service, &moved, &moved_secret)).await.expect("the new entry works");

    // The malformed ones above didn't count; three registrations did, so seven more fit this minute.
    for i in 0..7 {
        register(&mut bob, &service, &format!("e{i}"), &other_token(10 + i)).await?;
    }
    let r = bob.iq_set(Some(&service), register_cmd("e9", &other_token(99), "a")).await?;
    assert_eq!((condition(&r).as_str(), error_type(&r)), ("resource-constraint", Some("wait".into())), "{r}");
    let un = Element::new("command", ns::COMMANDS)
        .attr_set("node", "unregister-push-apns")
        .attr_set("action", "complete")
        .child(Element::new("x", ns::DATA_FORMS).attr_set("type", "submit").child(field("device-id", "e0")));
    assert_eq!(condition(&bob.iq_set(Some(&service), un).await?), "resource-constraint", "unregistering counts too");
    assert_eq!(nodes(&s).await?, 8);
    let mut dan = s.login_as("dan", "password-d", "phone").await?;
    register(&mut dan, &service, "e9", &other_token(99)).await.expect("each account has its own allowance");
    Ok(())
}

#[tokio::test]
async fn a_dead_token_only_removes_the_node_while_it_still_holds_that_token() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let bare = format!("bob@{DOMAIN}");
    let (node, secret) = register(&mut bob, &service, "d1", TOKEN).await?;

    // The gateway takes its time to say the old token is dead; meanwhile the app registers a new one.
    gw.answer(410);
    gw.delay(Duration::from_millis(600));
    let srv = s.srv.clone();
    let pending = tokio::spawn({
        let (bare, service, node) = (bare.clone(), service.clone(), node.clone());
        async move { srv.request(publish(&bare, &service, &node, &secret), Duration::from_secs(5)).await }
    });
    assert_eq!(gw.nth(1).await?["token"], TOKEN);
    let (again, fresh) = register(&mut bob, &service, "d1", &other_token(5)).await?;
    assert_eq!(again, node);
    assert_eq!(pending.await?.unwrap_err().condition, Condition::ItemNotFound, "the old registration is told it's gone");
    assert_eq!(nodes(&s).await?, 1, "the device with its new token stays");

    gw.answer(200);
    gw.delay(Duration::ZERO);
    s.srv.request(publish(&bare, &service, &node, &fresh), Duration::from_secs(5)).await.expect("and gets its pushes");
    assert_eq!(gw.nth(2).await?["token"], other_token(5));
    Ok(())
}

#[tokio::test]
async fn a_gateway_that_floods_or_hangs_holds_a_publish_up_for_seconds_at_most() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let bare = format!("bob@{DOMAIN}");
    let (node, secret) = register(&mut bob, &service, "d1", TOKEN).await?;
    let ask = || s.srv.request(publish(&bare, &service, &node, &secret), Duration::from_secs(30));

    gw.set(Answer::Flood);
    let t = Instant::now();
    ask().await.expect("a 200 is delivered, however much text follows it");
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());

    gw.answer(200);
    gw.delay(Duration::from_secs(60));
    let t = Instant::now();
    let e = ask().await.unwrap_err();
    assert_eq!((e.condition, e.kind), (Condition::InternalServerError, ErrorType::Wait));
    assert!((Duration::from_secs(7)..Duration::from_secs(12)).contains(&t.elapsed()), "{:?}", t.elapsed());
    assert_eq!(gw.count(), 2, "a request that timed out isn't sent again");

    // Meanwhile the server answers everything else at once.
    let t = Instant::now();
    bob.iq_get(Some(&service), Element::new("query", ns::DISCO_INFO)).await?;
    assert!(t.elapsed() < Duration::from_secs(1));

    gw.delay(Duration::ZERO);
    ask().await.expect("one timeout doesn't put the gateway aside");
    assert_eq!(nodes(&s).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_failing_gateway_is_tried_twice_then_rested_and_a_refusing_one_once() -> anyhow::Result<()> {
    let (gw, url) = Gateway::start().await?;
    let s = server(DOMAIN, &url, "pushes_per_minute = 600\n", false).await?;
    let service = format!("push.{DOMAIN}");
    s.add_user("bob", "password-b").await?;
    let mut bob = s.login_as("bob", "password-b", "phone").await?;
    let bare = format!("bob@{DOMAIN}");
    let (node, secret) = register(&mut bob, &service, "d1", TOKEN).await?;
    let ask = || s.srv.request(publish(&bare, &service, &node, &secret), Duration::from_secs(10));

    // A wrong signature or an unknown key won't get better by asking again.
    gw.answer(401);
    assert_eq!(ask().await.unwrap_err().kind, ErrorType::Wait, "the registration is kept");
    assert_eq!(gw.count(), 1);

    // A 503 gets a second try, each a request of its own; five failures in a row and it rests.
    gw.answer(503);
    for (n, expect) in [(1, 3), (2, 5), (3, 6)] {
        assert_eq!(ask().await.unwrap_err().kind, ErrorType::Wait);
        assert_eq!(gw.count(), expect, "after publish {n}");
    }
    let (a, b) = (gw.nth(2).await?, gw.nth(3).await?);
    assert_ne!(a["id"], b["id"], "a second try is a new request, which the gateway's replay check lets through");
    let t = Instant::now();
    assert_eq!(ask().await.unwrap_err().kind, ErrorType::Wait);
    assert!(t.elapsed() < Duration::from_millis(500));
    assert_eq!(gw.count(), 6, "while it rests, nothing is sent");

    gw.answer(200);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    ask().await.expect("after its rest it is used again");
    ask().await.expect("and stays in use");
    assert_eq!(gw.count(), 8);
    Ok(())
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
    assert_eq!(gw.count(), 2, "a 502 is tried once more");

    // Apple says the app is gone: the node goes, and bob's server drops the registration.
    gw.answer(410);
    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/phone")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "hello?")).await?;
    gw.nth(3).await?;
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
    assert_eq!(gw.count(), 3, "no more wake-ups for a dead token");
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

    // One server can't fill the table: past its share, its new devices wait, its known ones don't.
    fill(&b, "push.b.test", |i| ("a.test".to_string(), format!("u{i}@a.test")), 999).await?;
    let mut alice = a.login_as("alice", "password-a", "phone").await?;
    let r = alice.iq_set(Some("push.b.test"), register_cmd("d9", &"cd".repeat(32), "x")).await?;
    assert_eq!((condition(&r).as_str(), error_type(&r)), ("resource-constraint", Some("wait".into())), "{r}");
    let (again, _) = register(&mut alice, "push.b.test", "d1", TOKEN).await?;
    assert_eq!(again, node);
    // Nor can it by spreading devices over many names of its own.
    b.srv
        .db
        .write(|t| t.execute("DELETE FROM push_server_nodes WHERE owner_domain = 'a.test' AND device = 'x'", quark::db::params![]))
        .await?;
    fill(&b, "push.b.test", |i| (format!("s{}.evil.test", i / 500), format!("u{i}@s{}.evil.test", i / 500)), 50_000).await?;
    let r = alice.iq_set(Some("push.b.test"), register_cmd("d9", &"cd".repeat(32), "x")).await?;
    assert_eq!(condition(&r), "resource-constraint", "{r}");
    b.srv.db.write(|t| t.execute("DELETE FROM push_server_nodes WHERE device = 'x'", quark::db::params![])).await?;
    alice.close().await?;
    wait_offline(&a, "alice@a.test/phone").await?;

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
    assert_eq!(snap["hosts"][0]["pushGateway"], false, "no [push_gateway] here");
    assert!(snap["hosts"][0]["modules"].to_string().contains("push_appserver"));

    // Gluon's settings have no pushServer: saving them leaves it as it was.
    let mut gluon = settings.clone();
    gluon.as_object_mut().unwrap().remove("pushServer");
    gluon["signUp"] = json!("open");
    admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": DOMAIN, "settings": gluon } })).await;
    assert!(s.srv.host(DOMAIN).unwrap().settings().push_server.on);
    // Only some of its fields: the rest take their defaults.
    let mut partial = settings.clone();
    partial["pushServer"] = json!({ "on": true });
    admin_ok(&s, json!({ "cmd": "settings.set", "args": { "host": DOMAIN, "settings": partial } })).await;
    assert_eq!(s.srv.host(DOMAIN).unwrap().settings().push_server.host, service);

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
    let snap = admin_ok(&s, json!({ "cmd": "snapshot", "args": {} })).await;
    assert_eq!(snap["hosts"][0]["pushGateway"], true);
    assert!(!snap.to_string().contains(SECRET) && !snap.to_string().contains(&url), "never the secret or the address");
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
