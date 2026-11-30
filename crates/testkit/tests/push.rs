//! Push Notifications (XEP-0357), end to end. The "app server" is another account's device: the
//! server publishes to whatever JID the app registered.

use std::time::Duration;

use quark_testkit::quark_core::stanza::iq_result;
use quark_testkit::quark_core::{ns, Element, Jid};
use quark_testkit::{message, Client, TestServer, DOMAIN};

const QUIET: Duration = Duration::from_millis(400);
const PRIORITY: &str = "tigase:push:priority:0";

fn field(var: &str, value: &str) -> Element {
    Element::new("field", ns::DATA_FORMS).attr_set("var", var).text_child("value", ns::DATA_FORMS, value)
}

fn form_value(x: &Element, var: &str) -> Option<String> {
    x.children().find(|f| f.attr("var") == Some(var)).and_then(|f| f.child_text("value", ns::DATA_FORMS))
}

fn enable(service: &str, node: &str, secret: &str) -> Element {
    Element::new("enable", ns::PUSH).attr_set("jid", service).attr_set("node", node).child(
        Element::new("x", ns::DATA_FORMS)
            .attr_set("type", "submit")
            .child(field("FORM_TYPE", "http://jabber.org/protocol/pubsub#publish-options"))
            .child(field("secret", secret)),
    )
}

fn is_publish(e: &Element) -> bool {
    e.name() == "iq" && e.attr("type") == Some("set") && e.has_child("pubsub", ns::PUBSUB)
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

async fn wait_hibernating(s: &TestServer, jid: &str) -> anyhow::Result<()> {
    let j = Jid::parse(jid)?;
    for _ in 0..100 {
        if s.srv.sessions.get(&j).is_some_and(|x| x.flags.lock().hibernating) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    anyhow::bail!("{jid} never started waiting for resumption")
}

async fn registrations(s: &TestServer) -> anyhow::Result<i64> {
    Ok(s.srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM push_registrations", quark::db::params![], |r| r.get(0))).await?)
}

struct Setup {
    s: TestServer,
    alice: Client,
    app: Client,
    app_jid: String,
}

async fn setup() -> anyhow::Result<Setup> {
    let s = TestServer::start().await?;
    for u in ["alice", "bob", "app"] {
        s.add_user(u, &format!("password-{u}")).await?;
    }
    let alice = s.online("alice", "password-alice", "laptop").await?;
    let app = s.login_as("app", "password-app", "svc").await?;
    Ok(Setup { s, alice, app, app_jid: format!("app@{DOMAIN}/svc") })
}

#[tokio::test]
async fn an_offline_device_is_woken_without_revealing_the_message() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    let mut bob = s.online("bob", "password-bob", "phone").await?;

    let info = bob.iq_get(Some(&format!("bob@{DOMAIN}")), Element::new("query", ns::DISCO_INFO)).await?;
    let features: Vec<_> =
        info.get_child("query", ns::DISCO_INFO).unwrap().children().filter_map(|c| c.attr("var")).map(String::from).collect();
    assert!(features.iter().any(|f| f == ns::PUSH) && features.iter().any(|f| f == PRIORITY), "{features:?}");
    let info = bob.iq_get(Some(DOMAIN), Element::new("query", ns::DISCO_INFO)).await?;
    assert!(info.to_xml().contains(ns::PUSH), "the server lists push too, for clients that only ask it: {info}");

    let r = bob.iq_set(None, enable(&app_jid, "node-1", "s3cret")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    // While the phone is connected, nothing is pushed.
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "are you there?")).await?;
    bob.expect(|e| e.name() == "message").await?;
    app.expect_silence(QUIET).await?;

    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/phone")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "the secret plan is…")).await?;
    let iq = app.expect(is_publish).await?;
    assert_eq!(iq.attr("from"), Some(&*format!("bob@{DOMAIN}")));
    let pubsub = iq.get_child("pubsub", ns::PUBSUB).unwrap();
    let publish = pubsub.get_child("publish", ns::PUBSUB).unwrap();
    assert_eq!(publish.attr("node"), Some("node-1"));
    let note = publish.get_child("item", ns::PUBSUB).unwrap().get_child("notification", ns::PUSH).unwrap();
    assert_eq!(note.child_text("priority", PRIORITY).as_deref(), Some("high"));
    assert!(!iq.to_xml().contains("secret plan"), "{iq}");
    assert!(!iq.to_xml().contains("alice"), "{iq}");
    let opts = pubsub.get_child("publish-options", ns::PUBSUB).unwrap().get_child("x", ns::DATA_FORMS).unwrap();
    assert_eq!(form_value(opts, "secret").as_deref(), Some("s3cret"));
    app.send(&iq_result(&iq)).await?;

    // Read markers wake the app quietly; typing notifications don't wake it at all.
    let marker = Element::new("message", ns::CLIENT)
        .attr_set("to", format!("bob@{DOMAIN}"))
        .attr_set("type", "chat")
        .child(Element::new("displayed", ns::CHAT_MARKERS).attr_set("id", "m1"));
    alice.send(&marker).await?;
    let iq = app.expect(is_publish).await?;
    assert!(iq.to_xml().contains(">normal<"), "{iq}");
    app.send(&iq_result(&iq)).await?;
    let typing = Element::new("message", ns::CLIENT)
        .attr_set("to", format!("bob@{DOMAIN}"))
        .attr_set("type", "chat")
        .child(Element::new("composing", ns::CHAT_STATES));
    alice.send(&typing).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

#[tokio::test]
async fn a_dropped_connection_waiting_to_resume_is_woken() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    let mut bob = s.online("bob", "password-bob", "phone").await?;
    bob.iq_set(None, enable(&app_jid, "node-1", "x")).await?;
    bob.send_raw("<enable xmlns='urn:xmpp:sm:3' resume='true'/>").await?;
    bob.expect(|e| e.is("enabled", ns::SM)).await?;
    bob.drop_connection();
    wait_hibernating(&s, &format!("bob@{DOMAIN}/phone")).await?;

    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "wake up")).await?;
    let iq = app.expect(is_publish).await?;
    app.send(&iq_result(&iq)).await?;
    Ok(())
}

#[tokio::test]
async fn disabling_or_a_refusing_app_server_stops_pushes() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    let mut bob = s.login_as("bob", "password-bob", "phone").await?;
    bob.iq_set(None, enable(&app_jid, "node-1", "x")).await?;
    bob.iq_set(None, enable(&app_jid, "node-2", "y")).await?;
    assert_eq!(registrations(&s).await?, 2);

    // Disabling one node leaves the other.
    let r = bob.iq_set(None, Element::new("disable", ns::PUSH).attr_set("jid", &*app_jid).attr_set("node", "node-1")).await?;
    assert_eq!(r.attr("type"), Some("result"));
    assert_eq!(registrations(&s).await?, 1);
    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/phone")).await?;

    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "one")).await?;
    let iq = app.expect(is_publish).await?;
    assert!(iq.to_xml().contains("node-2"));
    app.expect_silence(QUIET).await?;

    // The app was uninstalled: the app server says the node is gone, and the server forgets it.
    let err = Element::new("iq", ns::CLIENT)
        .attr_set("type", "error")
        .attr_set("id", iq.attr("id").unwrap_or_default())
        .attr_set("to", iq.attr("from").unwrap_or_default())
        .child(Element::new("error", ns::CLIENT).attr_set("type", "cancel").child(Element::new("item-not-found", ns::STANZAS)));
    app.send(&err).await?;
    for _ in 0..100 {
        if registrations(&s).await? == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(registrations(&s).await?, 0);
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "two")).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

#[tokio::test]
async fn push_can_be_turned_off_for_the_domain() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    let mut bob = s.login_as("bob", "password-bob", "phone").await?;
    bob.iq_set(None, enable(&app_jid, "node-1", "x")).await?;
    s.set_settings(|st| st.push = false).await?;

    let r = bob.iq_set(None, enable(&app_jid, "node-2", "x")).await?;
    assert_eq!(r.attr("type"), Some("error"));
    let info = bob.iq_get(Some(&format!("bob@{DOMAIN}")), Element::new("query", ns::DISCO_INFO)).await?;
    assert!(!info.to_xml().contains(ns::PUSH), "{info}");
    let info = bob.iq_get(Some(DOMAIN), Element::new("query", ns::DISCO_INFO)).await?;
    assert!(!info.to_xml().contains(ns::PUSH), "{info}");

    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/phone")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "hi")).await?;
    app.expect_silence(QUIET).await?;

    // Bad requests: no node, someone else's account.
    s.set_settings(|st| st.push = true).await?;
    let r = alice.iq_set(None, Element::new("enable", ns::PUSH).attr_set("jid", &*app_jid)).await?;
    assert_eq!(r.attr("type"), Some("error"));
    let r = alice.iq_set(Some(&format!("bob@{DOMAIN}")), enable(&app_jid, "n", "x")).await?;
    assert_eq!(r.attr("type"), Some("error"));
    Ok(())
}

// ---------------------------------------------------------------- Tigase's extensions (Siskin)

const KEY: [u8; 16] = [9; 16];
const ROOMS: &str = "rooms.quark.test";
const OFFLINE: &str = "{http://tigase.org/protocol/muc}offline";

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// An `<enable/>` as Siskin sends it (Martin's TigasePushNotificationsModule), with `extra`
/// extension elements.
fn tigase_enable(service: &str, node: &str, extra: Vec<Element>) -> Element {
    let mut e = enable(service, node, "s");
    for x in extra {
        e.append(x);
    }
    e
}

fn encrypt_el() -> Element {
    use base64::Engine;
    Element::new("encrypt", "tigase:push:encrypt:0").attr_set("alg", "aes-128-gcm").text(b64().encode(KEY))
}

fn room_rule(room: &str, allow: &str, nick: Option<&str>) -> Element {
    Element::new("groupchat", "tigase:push:filter:groupchat:0")
        .child(Element::new("room", "tigase:push:filter:groupchat:0").attr_set("jid", room).attr_set("allow", allow).attr_opt("nick", nick))
}

fn notification_of(iq: &Element) -> Element {
    iq.get_child("pubsub", ns::PUBSUB)
        .and_then(|p| p.get_child("publish", ns::PUBSUB))
        .and_then(|p| p.get_child("item", ns::PUBSUB))
        .and_then(|i| i.get_child("notification", ns::PUSH))
        .cloned()
        .unwrap_or_else(|| panic!("no notification in {iq}"))
}

/// Opens an `<encrypted/>` notification the way Siskin's notification extension does.
fn open(note: &Element) -> anyhow::Result<serde_json::Value> {
    use base64::Engine;
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
    let enc = note.get_child("encrypted", "tigase:push:encrypt:0").ok_or_else(|| anyhow::anyhow!("not encrypted: {note}"))?;
    let iv = b64().decode(enc.attr("iv").unwrap_or_default())?;
    let iv: [u8; 12] = iv.try_into().map_err(|_| anyhow::anyhow!("the IV isn't 12 bytes"))?;
    let mut data = b64().decode(enc.text_content())?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &KEY).map_err(|_| anyhow::anyhow!("bad key"))?);
    let plain =
        key.open_in_place(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data).map_err(|_| anyhow::anyhow!("doesn't decrypt"))?;
    Ok(serde_json::from_slice(plain)?)
}

#[tokio::test]
async fn siskin_gets_encrypted_notifications_it_can_read() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    let mut bob = s.online("bob", "password-bob", "iPhone").await?;
    let info = bob.iq_get(Some(&format!("bob@{DOMAIN}")), Element::new("query", ns::DISCO_INFO)).await?;
    for f in [
        "tigase:push:encrypt:0",
        "tigase:push:encrypt:aes-128-gcm",
        "tigase:push:filter:muted:0",
        "tigase:push:filter:groupchat:0",
        "tigase:push:jingle:0",
        PRIORITY,
    ] {
        assert!(info.to_xml().contains(&format!("var='{f}'")), "{f} in {info}");
    }
    let extra = vec![encrypt_el(), Element::new("priority", PRIORITY), Element::new("jingle", "tigase:push:jingle:0")];
    let r = bob.iq_set(None, tigase_enable(&app_jid, "node-1", extra)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/iPhone")).await?;

    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "the secret plan is…")).await?;
    let iq = app.expect(is_publish).await?;
    assert!(!iq.to_xml().contains("secret plan"), "the text only travels encrypted: {iq}");
    let note = notification_of(&iq);
    assert!(note.get_child("x", ns::DATA_FORMS).is_none(), "{note}");
    assert_eq!(note.child_text("priority", PRIORITY).as_deref(), Some("high"));
    assert_eq!(
        open(&note)?,
        serde_json::json!({"unread": 1, "sender": format!("alice@{DOMAIN}"), "type": "chat", "message": "the secret plan is…"})
    );
    app.send(&iq_result(&iq)).await?;

    // A call rings as a call (PushKit), with what the app needs to answer it.
    let propose = Element::new("message", ns::CLIENT).attr_set("to", format!("bob@{DOMAIN}")).child(
        Element::new("propose", "urn:xmpp:jingle-message:0")
            .attr_set("id", "call-1")
            .child(Element::new("description", "urn:xmpp:jingle:apps:rtp:1").attr_set("media", "audio")),
    );
    alice.send(&propose).await?;
    let iq = app.expect(is_publish).await?;
    let note = notification_of(&iq);
    assert_eq!(note.get_child("encrypted", "tigase:push:encrypt:0").and_then(|e| e.attr("type")), Some("voip"), "{note}");
    let p = open(&note)?;
    assert_eq!(p["type"], "call");
    assert_eq!(p["sender"], format!("alice@{DOMAIN}/laptop"));
    assert_eq!(p["sid"], "call-1");
    assert_eq!(p["media"], serde_json::json!(["audio"]));
    app.send(&iq_result(&iq)).await?;
    // Hanging up before an answer doesn't ring again.
    let retract = Element::new("message", ns::CLIENT)
        .attr_set("to", format!("bob@{DOMAIN}"))
        .child(Element::new("retract", "urn:xmpp:jingle-message:0").attr_set("id", "call-1"));
    alice.send(&retract).await?;
    app.expect_silence(QUIET).await?;

    // What only changes what's shown comes as Tigase's `low`, never `normal`.
    let marker = Element::new("message", ns::CLIENT)
        .attr_set("to", format!("bob@{DOMAIN}"))
        .attr_set("type", "chat")
        .child(Element::new("displayed", ns::CHAT_MARKERS).attr_set("id", "m1"));
    alice.send(&marker).await?;
    let iq = app.expect(is_publish).await?;
    assert_eq!(notification_of(&iq).child_text("priority", PRIORITY).as_deref(), Some("low"));
    Ok(())
}

#[tokio::test]
async fn muted_chats_wake_nothing() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    s.add_user("carol", "password-carol").await?;
    let mut carol = s.online("carol", "password-carol", "desk").await?;
    let mut bob = s.login_as("bob", "password-bob", "iPhone").await?;
    let muted = Element::new("muted", "tigase:push:filter:muted:0")
        .child(Element::new("item", "tigase:push:filter:muted:0").attr_set("jid", format!("alice@{DOMAIN}")));
    bob.iq_set(None, tigase_enable(&app_jid, "node-1", vec![muted])).await?;
    bob.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/iPhone")).await?;

    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "muted")).await?;
    app.expect_silence(QUIET).await?;
    carol.send(&message(&format!("bob@{DOMAIN}"), "chat", "not muted")).await?;
    let iq = app.expect(is_publish).await?;
    // Without a key, nothing of the message either; and no priorities asked for, so Prosody's.
    assert!(!iq.to_xml().contains("not muted") && !iq.to_xml().contains("carol"), "{iq}");
    assert_eq!(notification_of(&iq).child_text("priority", PRIORITY).as_deref(), Some("high"));
    app.send(&iq_result(&iq)).await?;

    // An app that uses Tigase's extensions but didn't ask for calls isn't woken by them.
    let propose = Element::new("message", ns::CLIENT)
        .attr_set("to", format!("bob@{DOMAIN}"))
        .child(Element::new("propose", "urn:xmpp:jingle-message:0").attr_set("id", "call-1"));
    carol.send(&propose).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

#[tokio::test]
async fn fetching_offline_messages_clears_the_other_devices() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    let mut iphone = s.login_as("bob", "password-bob", "iPhone").await?;
    iphone.iq_set(None, tigase_enable(&app_jid, "node-siskin", vec![Element::new("priority", PRIORITY)])).await?;
    iphone.close().await?;
    let mut android = s.login_as("bob", "password-bob", "android").await?;
    android.iq_set(None, enable(&app_jid, "node-plain", "s")).await?;
    android.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/iPhone")).await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/android")).await?;

    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "while you were out")).await?;
    for _ in 0..2 {
        let iq = app.expect(is_publish).await?;
        app.send(&iq_result(&iq)).await?;
    }

    // A third device fetches the offline message: the Siskin registration hears it's been read,
    // the plain one isn't woken for nothing.
    let mut ipad = s.online("bob", "password-bob", "iPad").await?;
    ipad.expect(|e| e.name() == "message" && e.child_text("body", ns::CLIENT).as_deref() == Some("while you were out")).await?;
    let iq = app.expect(is_publish).await?;
    assert!(iq.to_xml().contains("node-siskin"), "{iq}");
    let note = notification_of(&iq);
    let summary = note.get_child("x", ns::DATA_FORMS).unwrap();
    assert_eq!(form_value(summary, "message-count").as_deref(), Some("0"));
    assert_eq!(note.child_text("priority", PRIORITY).as_deref(), Some("low"));
    app.send(&iq_result(&iq)).await?;
    app.expect_silence(QUIET).await?;

    // Another fetch within the minute: the message wakes them, the clearing doesn't again.
    ipad.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/iPad")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "and again")).await?;
    for _ in 0..2 {
        let iq = app.expect(is_publish).await?;
        app.send(&iq_result(&iq)).await?;
    }
    let mut mac = s.online("bob", "password-bob", "mac").await?;
    mac.expect(|e| e.name() == "message" && e.child_text("body", ns::CLIENT).as_deref() == Some("and again")).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

#[tokio::test]
async fn the_fetching_device_is_not_told_to_clear() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    let mut iphone = s.login_as("bob", "password-bob", "iPhone").await?;
    iphone.iq_set(None, tigase_enable(&app_jid, "node-siskin", vec![Element::new("priority", PRIORITY)])).await?;
    iphone.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/iPhone")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "while you were out")).await?;
    let iq = app.expect(is_publish).await?;
    app.send(&iq_result(&iq)).await?;

    // The same phone comes back (Siskin doesn't enable push again) and fetches it.
    let mut iphone = s.online("bob", "password-bob", "iPhone").await?;
    iphone.expect(|e| e.name() == "message" && e.child_text("body", ns::CLIENT).as_deref() == Some("while you were out")).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

#[tokio::test]
async fn nothing_to_clear_when_the_archive_had_it_all() -> anyhow::Result<()> {
    use crate::blind_common::{agent_id, bind2, sasl2_scram, tls_client, user_agent, SaslEnd};
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    // An iPad that has signed in before, so it catches up from the archive; a device signing in
    // for the first time gets the stored messages instead (and the others are told to clear).
    let ipad = agent_id();
    let mut c = tls_client(&s).await?;
    let end = sasl2_scram(&mut c, "bob", "password-bob", vec![user_agent(&ipad), bind2("ipad", vec![])]).await?;
    assert!(matches!(end, SaslEnd::Success(_)), "{end:?}");
    c.send(&Element::new("presence", ns::CLIENT)).await?;
    c.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    c.close().await?;
    let mut iphone = s.login_as("bob", "password-bob", "iPhone").await?;
    iphone.iq_set(None, tigase_enable(&app_jid, "node-siskin", vec![Element::new("priority", PRIORITY)])).await?;
    iphone.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/iPhone")).await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "archived")).await?;
    let iq = app.expect(is_publish).await?;
    app.send(&iq_result(&iq)).await?;

    // A Bind2 device catches up from the archive (XEP-0386 §3.2): no offline message is handed
    // over, so there's nothing to say about them.
    let mut c = tls_client(&s).await?;
    let end = sasl2_scram(&mut c, "bob", "password-bob", vec![user_agent(&ipad), bind2("ipad", vec![])]).await?;
    assert!(matches!(end, SaslEnd::Success(_)), "{end:?}");
    c.send(&Element::new("presence", ns::CLIENT)).await?;
    c.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

#[tokio::test]
async fn after_a_restart_the_newest_registration_is_the_connected_phone() -> anyhow::Result<()> {
    let Setup { mut s, alice, app, app_jid } = setup().await?;
    drop((alice, app));
    // One phone whose push token changed: an old registration and a new one, same resource.
    let mut phone = s.login_as("bob", "password-bob", "iPhone").await?;
    phone.iq_set(None, enable(&app_jid, "node-old", "s")).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    phone.iq_set(None, enable(&app_jid, "node-new", "s")).await?;
    phone.drop_connection();
    s.restart().await?;

    let mut app = s.login_as("app", "password-app", "svc").await?;
    let mut alice = s.online("alice", "password-alice", "laptop").await?;
    let mut phone = s.online("bob", "password-bob", "iPhone").await?;
    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "hi")).await?;
    phone.expect(|e| e.name() == "message" && e.child_text("body", ns::CLIENT).as_deref() == Some("hi")).await?;
    // The phone that's chatting isn't woken; only the old registration is (and its app server
    // will say the token's gone).
    let iq = app.expect(is_publish).await?;
    assert!(iq.to_xml().contains("node-old"), "{iq}");
    app.send(&iq_result(&iq)).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

#[tokio::test]
async fn two_devices_with_the_same_resource_are_told_apart() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    // Every Siskin iPhone binds "iPhone": the second one replaces the first.
    let mut first = s.login_as("bob", "password-bob", "iPhone").await?;
    first.iq_set(None, enable(&app_jid, "node-first", "s")).await?;
    first.close().await?;
    wait_offline(&s, &format!("bob@{DOMAIN}/iPhone")).await?;
    let mut second = s.online("bob", "password-bob", "iPhone").await?;
    second.iq_set(None, enable(&app_jid, "node-second", "s")).await?;

    alice.send(&message(&format!("bob@{DOMAIN}"), "chat", "hi")).await?;
    second.expect(|e| e.name() == "message").await?;
    let iq = app.expect(is_publish).await?;
    assert!(iq.to_xml().contains("node-first"), "the iPhone that's away is woken: {iq}");
    app.send(&iq_result(&iq)).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}

/// Joins a room and waits for the subject that ends the join.
async fn join(c: &mut Client, room: &str, nick: &str) -> anyhow::Result<()> {
    c.send(&quark_testkit::presence(Some(&format!("{room}/{nick}")), None).child(Element::new("x", ns::MUC))).await?;
    c.expect(|e| e.name() == "message" && e.has_child("subject", ns::CLIENT)).await?;
    Ok(())
}

/// Siskin's per-room switch: the registration form sent back with Tigase's offline field set.
fn register_offline(nick: &str) -> Element {
    Element::new("query", ns::REGISTER).child(
        Element::new("x", ns::DATA_FORMS)
            .attr_set("type", "submit")
            .child(field("FORM_TYPE", "http://jabber.org/protocol/muc#register"))
            .child(field("muc#register_roomnick", nick))
            .child(field(OFFLINE, "1")),
    )
}

#[tokio::test]
async fn registered_offline_members_are_woken_for_the_room() -> anyhow::Result<()> {
    let Setup { s, mut alice, mut app, app_jid } = setup().await?;
    s.add_user("carol", "password-carol").await?;
    let room = format!("tea@{ROOMS}");
    join(&mut alice, &room, "alice").await?;
    let unlock =
        Element::new("query", "http://jabber.org/protocol/muc#owner").child(Element::new("x", ns::DATA_FORMS).attr_set("type", "submit"));
    let r = alice.iq_set(Some(&room), unlock).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    // Bob wants every message, Carol only mentions.
    for (user, allow, nick) in [("bob", "always", None), ("carol", "mentioned", Some("carol"))] {
        let mut c = s.online(user, &format!("password-{user}"), "iPhone").await?;
        join(&mut c, &room, user).await?;
        let form = c.iq_get(Some(&room), Element::new("query", ns::REGISTER)).await?;
        let x = form.get_child("query", ns::REGISTER).and_then(|q| q.get_child("x", ns::DATA_FORMS)).unwrap();
        assert_eq!(form_value(x, OFFLINE).as_deref(), Some("0"), "{form}");
        let r = c.iq_set(Some(&room), register_offline(user)).await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
        let form = c.iq_get(Some(&room), Element::new("query", ns::REGISTER)).await?;
        let q = form.get_child("query", ns::REGISTER).unwrap();
        assert!(q.has_child("registered", ns::REGISTER), "{form}");
        let x = q.get_child("x", ns::DATA_FORMS).unwrap();
        assert_eq!(form_value(x, OFFLINE).as_deref(), Some("1"), "{form}");
        assert_eq!(form_value(x, "muc#register_roomnick").as_deref(), Some(user));
        let extra = vec![room_rule(&room, allow, nick), encrypt_el()];
        c.iq_set(None, tigase_enable(&app_jid, &format!("node-{user}"), extra)).await?;
        // The app closes: its occupant leaves the room.
        c.close().await?;
        wait_offline(&s, &format!("{user}@{DOMAIN}/iPhone")).await?;
    }

    let say = |body: &str| {
        Element::new("message", ns::CLIENT).attr_set("to", &*room).attr_set("type", "groupchat").text_child("body", ns::CLIENT, body)
    };
    alice.send(&say("tea is ready")).await?;
    let iq = app.expect(is_publish).await?;
    assert_eq!(iq.attr("from"), Some(&*format!("bob@{DOMAIN}")), "{iq}");
    let p = open(&notification_of(&iq))?;
    assert_eq!(p["type"], "groupchat");
    assert_eq!(p["sender"], *room);
    assert_eq!(p["nickname"], "alice");
    assert_eq!(p["message"], "tea is ready");
    app.send(&iq_result(&iq)).await?;
    app.expect_silence(QUIET).await?;

    alice.send(&say("carol, milk?")).await?;
    let mut from = Vec::new();
    for _ in 0..2 {
        let iq = app.expect(is_publish).await?;
        from.push(iq.attr("from").unwrap_or_default().to_string());
        app.send(&iq_result(&iq)).await?;
    }
    from.sort();
    assert_eq!(from, vec![format!("bob@{DOMAIN}"), format!("carol@{DOMAIN}")]);
    app.expect_silence(QUIET).await?;

    // Back in the room, a member's phone isn't woken.
    let mut bob = s.online("bob", "password-bob", "iPhone").await?;
    join(&mut bob, &room, "bob").await?;
    alice.send(&say("welcome back")).await?;
    bob.expect(|e| e.name() == "message" && e.child_text("body", ns::CLIENT).as_deref() == Some("welcome back")).await?;
    app.expect_silence(QUIET).await?;
    Ok(())
}
