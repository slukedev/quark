//! Wire-level behaviour real clients depend on, found by driving Quark with raw sockets:
//! stream headers (RFC 6120 §4), addressing errors (§8.3), stream management edge cases
//! (XEP-0198) and text that has to survive a round trip.

use std::time::Duration;

use crate::blind_common;

use blind_common::*;
use quark_testkit::quark_core::{ns, Element};
use quark_testkit::{message, Client, TestServer, DOMAIN};

async fn server() -> anyhow::Result<TestServer> {
    let s = TestServer::start().await?;
    s.add_user("alice", "password1").await?;
    s.add_user("bob", "password1").await?;
    Ok(s)
}

/// The server's header and features (or stream error) for a header written by the test.
async fn open_raw(s: &TestServer, header: &str) -> anyhow::Result<(Client, Element)> {
    let mut c = Client::connect_raw(s.c2s(), DOMAIN).await?;
    c.open_with(header).await?;
    let first = c.recv().await?;
    Ok((c, first))
}

#[tokio::test]
async fn stream_headers_in_every_legal_style_are_accepted() -> anyhow::Result<()> {
    let s = server().await?;
    // A prefix-free header with no default namespace (RFC 6120 §4.8.2's second example).
    let (_, f) = open_raw(&s, &format!("<stream xmlns='{}' to='{DOMAIN}' version='1.0'>", ns::STREAM)).await?;
    assert!(f.is("features", ns::STREAM), "{f}");
    // A trailing dot is part of no domain (RFC 7622 §3.2); case doesn't matter.
    let (_, f) = open_raw(&s, &header("QUARK.test.")).await?;
    assert!(f.is("features", ns::STREAM), "{f}");
    // Our header goes back `to` the bare JID the client named (RFC 6120 §4.7.2).
    let h =
        format!("<stream:stream xmlns='{}' xmlns:stream='{}' from='alice@{DOMAIN}/x' to='{DOMAIN}' version='1.0'>", ns::CLIENT, ns::STREAM);
    let (c, _) = open_raw(&s, &h).await?;
    assert_eq!(c.header_attr("to"), Some(format!("alice@{DOMAIN}").as_str()));
    Ok(())
}

#[tokio::test]
async fn a_second_stream_header_ends_the_stream_instead_of_swallowing_it() -> anyhow::Result<()> {
    let s = server().await?;
    let mut a = s.login("alice", "password1").await?;
    a.send_raw(&header(DOMAIN)).await?;
    a.send_raw("<iq type='get' id='p'><ping xmlns='urn:xmpp:ping'/></iq>").await?;
    let e = a.expect(|e| e.is("error", ns::STREAM)).await?;
    assert!(stream_error_condition(&e).is_some(), "{e}");
    Ok(())
}

#[tokio::test]
async fn unaddressable_stanzas_are_answered_not_dropped() -> anyhow::Result<()> {
    let s = server().await?;
    let mut a = s.login("alice", "password1").await?;
    // A `to` that isn't a JID: jid-malformed back to the sender (RFC 6120 §8.3.3.8).
    a.send_raw("<iq type='get' id='bad' to='a@b@quark.test'><ping xmlns='urn:xmpp:ping'/></iq>").await?;
    let r = a.expect(|e| e.attr("id") == Some("bad")).await?;
    assert_eq!(stanza_error(&r), Some(("modify".into(), "jid-malformed".into())), "{r}");
    assert_eq!(r.attr("from"), None, "{r}");
    // An IQ without an id can't be matched to an answer (RFC 6120 §8.1.3).
    a.send_raw("<iq type='get'><ping xmlns='urn:xmpp:ping'/></iq>").await?;
    let r = a.expect(|e| e.name() == "iq").await?;
    assert_eq!(stanza_error(&r).map(|e| e.1), Some("bad-request".into()), "{r}");
    Ok(())
}

#[tokio::test]
async fn carriage_returns_survive_delivery() -> anyhow::Result<()> {
    let s = server().await?;
    let mut a = s.online("alice", "password1", "a").await?;
    let mut b = s.online("bob", "password1", "b").await?;
    a.send(&message(&format!("bob@{DOMAIN}"), "chat", "one\r\ntwo")).await?;
    let m = b.expect(|e| e.name() == "message").await?;
    assert_eq!(m.child_text("body", ns::CLIENT).as_deref(), Some("one\r\ntwo"));
    Ok(())
}

#[tokio::test]
async fn a_stale_ack_is_ignored() -> anyhow::Result<()> {
    let s = server().await?;
    let mut a = s.online("alice", "password1", "a").await?;
    drain(&mut a).await?;
    assert!(sm_enable(&mut a, false).await?.is("enabled", SM));
    let mut b = s.online("bob", "password1", "b").await?;
    for i in 0..3 {
        b.send(&message(&format!("alice@{DOMAIN}"), "chat", &format!("m{i}"))).await?;
    }
    for _ in 0..3 {
        a.expect(|e| e.name() == "message").await?;
    }
    // XEP-0198 §6 only forbids acking more than was sent; going back confirms nothing new.
    a.send_raw("<a xmlns='urn:xmpp:sm:3' h='3'/><a xmlns='urn:xmpp:sm:3' h='2'/>").await?;
    let r = a.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    Ok(())
}

#[tokio::test]
async fn a_resume_claiming_too_much_fails_softly_and_the_client_can_bind() -> anyhow::Result<()> {
    let s = server().await?;
    let mut a = s.online("alice", "password1", "phone").await?;
    drain(&mut a).await?;
    let en = sm_enable(&mut a, true).await?;
    let previd = en.attr("id").unwrap_or_default().to_string();
    a.drop_connection();

    let mut c = authed_client(&s, "alice", "password1").await?;
    c.send(&Element::new("resume", SM).attr_set("previd", &previd).attr_set("h", "10")).await?;
    let f = c.expect(|e| e.ns() == SM).await?;
    assert!(f.is("failed", SM) && f.has_child("handled-count-too-high", SM), "{f}");
    assert!(f.attr("h").is_some(), "the client should learn what we handled: {f}");
    // XEP-0198 §5: the server SHOULD allow binding a resource after a failed resume.
    c.bind(Some("phone")).await?;
    let r = c.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    c.expect_silence(Duration::from_millis(200)).await?;
    Ok(())
}

#[tokio::test]
async fn probing_channel_binding_types_is_not_a_failed_sign_in() -> anyhow::Result<()> {
    let s = server().await?;
    // Clients without tls-exporter try tls-unique on every -PLUS mechanism before falling back.
    // Ten of those a minute used to lock the address out, correct passwords and all.
    for _ in 0..6 {
        let mut c = tls_client(&s).await?;
        for m in ["SCRAM-SHA-512-PLUS", "SCRAM-SHA-256-PLUS", "SCRAM-SHA-1-PLUS"] {
            let first = b64("p=tls-unique,,n=alice,r=abcdefghijklmnop");
            c.send(&Element::new("auth", ns::SASL).attr_set("mechanism", m).text(first)).await?;
            let f = c.expect(|e| e.ns() == ns::SASL).await?;
            assert_eq!(sasl_failure_condition(&f).as_deref(), Some("not-authorized"), "{f}");
        }
        c.auth_scram("SCRAM-SHA-256", "alice", "password1").await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_newline_after_starttls_is_tolerated() -> anyhow::Result<()> {
    // go-xmpp writes one (against RFC 6120 §5.3.3); whitespace can't be a TLS record.
    let s = server().await?;
    for trailer in ["\n", " \r\n"] {
        let mut c = Client::connect(s.c2s(), DOMAIN).await?;
        c.starttls_raw(&format!("<starttls xmlns='{}'/>{trailer}", ns::TLS)).await?;
        c.auth_scram("SCRAM-SHA-256", "alice", "password1").await?;
    }
    Ok(())
}

#[tokio::test]
async fn tls_1_2_clients_are_not_offered_plus_mechanisms_they_cannot_use() -> anyhow::Result<()> {
    // Without tls-exporter, -PLUS clients default to tls-unique, which we can't do; offering it
    // turned their fallback into a downgrade and locked out libstrophe and mellium.
    let s = server().await?;
    let mut c = Client::connect_tls12(s.c2s_tls(), DOMAIN).await?;
    assert!(!c.mechanisms().iter().any(|m| m.ends_with("-PLUS")), "{:?}", c.mechanisms());
    let first = b64("y,,n=alice,r=abcdefghijklmnop");
    c.send(&Element::new("auth", ns::SASL).attr_set("mechanism", "SCRAM-SHA-256").text(first)).await?;
    let r = c.recv().await?;
    assert!(r.is("challenge", ns::SASL), "a 'y' flag is no downgrade here: {r}");
    Ok(())
}

#[tokio::test]
async fn sasl2_success_is_followed_by_features() -> anyhow::Result<()> {
    // XEP-0388 §2.6.1, with Bind2 too: go-xmpp waits for them.
    let s = server().await?;
    let mut c = tls_client(&s).await?;
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&agent_id()), bind2("go", vec![])]).await?;
    assert!(matches!(end, SaslEnd::Success(_)));
    let f = c.recv().await?;
    assert!(f.is("features", ns::STREAM), "{f}");
    assert!(!f.has_child("bind", ns::BIND), "already bound: {f}");
    let r = c.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    Ok(())
}

#[tokio::test]
async fn acks_before_stream_management_is_on_are_ignored() -> anyhow::Result<()> {
    let s = server().await?;
    let mut c = authed_client(&s, "alice", "password1").await?;
    c.send_raw("<r xmlns='urn:xmpp:sm:3'/><a xmlns='urn:xmpp:sm:3' h='0'/>").await?;
    c.bind(None).await?;
    Ok(())
}

/// Fails unless the features of a bound stream are what the modules offer, and nothing that
/// binding or stream management would need.
fn assert_bound_features(f: &Element) {
    assert!(f.is("features", ns::STREAM), "{f}");
    // CSI, roster versioning and pre-approval: without them Conversations and Monal never send
    // <inactive/> and download the whole roster each time.
    for (name, namespace) in [("csi", CSI), ("ver", ns::ROSTER_VER), ("sub", ns::PRE_APPROVAL)] {
        assert!(f.has_child(name, namespace), "no {name}: {f}");
    }
    assert!(!f.has_child("bind", ns::BIND) && !f.has_child("session", ns::SESSION) && !f.has_child("sm", SM), "{f}");
}

#[tokio::test]
async fn bound_sasl2_streams_offer_what_the_modules_do() -> anyhow::Result<()> {
    // XEP-0388 §2.6.1: the features of the new stream follow <success/>, Bind2 or resume.
    let s = server().await?;
    let mut c = tls_client(&s).await?;
    let sm = Element::new("enable", SM).attr_set("resume", "true");
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&agent_id()), bind2("phone", vec![sm])]).await?;
    let SaslEnd::Success(ok) = end else { anyhow::bail!("{end:?}") };
    assert_bound_features(&c.recv().await?);
    let previd = find_deep(&ok, "enabled", SM).and_then(|e| e.attr("id")).expect("resumable").to_string();
    c.drop_connection();
    let mut c = tls_client(&s).await?;
    let resume = Element::new("resume", SM).attr_set("previd", &previd).attr_set("h", "0");
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&agent_id()), resume]).await?;
    let SaslEnd::Success(ok) = end else { anyhow::bail!("{end:?}") };
    assert!(ok.has_child("resumed", SM), "{ok}");
    assert_bound_features(&c.recv().await?);
    Ok(())
}

#[tokio::test]
async fn carbons_enabled_inline_are_confirmed_in_bound() -> anyhow::Result<()> {
    // XEP-0386 §3.2.1 allows it, and Monal drops carbons until it sees one.
    let s = server().await?;
    for carbons in [true, false] {
        let mut c = tls_client(&s).await?;
        let inline = if carbons { vec![Element::new("enable", ns::CARBONS)] } else { vec![] };
        let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&agent_id()), bind2("phone", inline)]).await?;
        let SaslEnd::Success(ok) = end else { anyhow::bail!("{end:?}") };
        let bound = ok.get_child("bound", BIND2).expect("bound");
        assert_eq!(bound.has_child("enabled", ns::CARBONS), carbons, "{ok}");
    }
    Ok(())
}

/// A FAST sign-in (XEP-0484) as alice with `mechanism`, binding to `cb`, with `extra` children
/// in `<authenticate/>`: the `<success/>` or `<failure/>`.
async fn fast_sign_in(c: &mut Client, mechanism: &str, token: &str, cb: &[u8], extra: Vec<Element>) -> anyhow::Result<Element> {
    let mut ir = b"alice\0".to_vec();
    ir.extend(hmac_sha256(token.as_bytes(), &[b"Initiator".as_slice(), cb].concat()));
    let mut auth = Element::new("authenticate", SASL2)
        .attr_set("mechanism", mechanism)
        .text_child("initial-response", SASL2, b64(ir))
        .child(Element::new("fast", FAST));
    for e in extra {
        auth.append(e);
    }
    c.send(&auth).await?;
    c.recv().await
}

#[tokio::test]
async fn fast_tokens_bind_to_tls_1_3_with_the_exporter() -> anyhow::Result<()> {
    // Monal only does the EXPR variants; Conversations won't take a token weaker than its
    // tls-exporter sign-in.
    let s = server().await?;
    let ua = agent_id();
    let mut c = tls_client(&s).await?;
    let fast = find_deep(c.features.as_ref().expect("features"), "fast", FAST).expect("FAST offered").clone();
    assert_eq!(fast.children().next().map(|m| m.text_content()).as_deref(), Some("HT-SHA-256-EXPR"), "{fast}");
    let req = Element::new("request-token", FAST).attr_set("mechanism", "HT-SHA-256-EXPR");
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&ua), bind2("phone", vec![]), req]).await?;
    let SaslEnd::Success(ok) = end else { anyhow::bail!("{end:?}") };
    let token = ok.get_child("token", FAST).and_then(|t| t.attr("token")).expect("a token").to_string();

    let mut c = tls_client(&s).await?;
    let exporter = c.exporter.clone().expect("TLS 1.3");
    let ok = fast_sign_in(&mut c, "HT-SHA-256-EXPR", &token, &exporter, vec![user_agent(&ua), bind2("phone", vec![])]).await?;
    assert!(ok.is("success", SASL2), "{ok}");
    let proof = unb64(&ok.child_text("additional-data", SASL2).unwrap_or_default())?;
    assert_eq!(proof, hmac_sha256(token.as_bytes(), &[b"Responder".as_slice(), &exporter].concat()), "the server proves it too");
    // Bound to that TLS session: replayed on another, the proof fails.
    let mut other = tls_client(&s).await?;
    let f = fast_sign_in(&mut other, "HT-SHA-256-EXPR", &token, &exporter, vec![user_agent(&ua)]).await?;
    assert_eq!(sasl_failure_condition(&f).as_deref(), Some("credentials-expired"), "{f}");

    // TLS 1.2 has no exporter: EXPR is neither offered nor issued there.
    let mut old = Client::connect_tls12(s.c2s_tls(), DOMAIN).await?;
    let fast = find_deep(old.features.as_ref().expect("features"), "fast", FAST).expect("FAST offered").clone();
    assert!(fast.children().all(|m| m.text_content() != "HT-SHA-256-EXPR"), "{fast}");
    let req = Element::new("request-token", FAST).attr_set("mechanism", "HT-SHA-256-EXPR");
    let end = sasl2_scram(&mut old, "alice", "password1", vec![user_agent(&ua), req]).await?;
    assert_eq!(end.failure_condition().as_deref(), Some("invalid-mechanism"), "{end:?}");
    Ok(())
}

#[tokio::test]
async fn channel_binding_types_are_listed_only_with_plus_mechanisms() -> anyhow::Result<()> {
    // Monal disables an account that is offered channel binding without any -PLUS mechanism,
    // as a suspected man in the middle.
    let s = server().await?;
    let old = Client::connect_tls12(s.c2s_tls(), DOMAIN).await?;
    assert!(!has_feature(&old, "sasl-channel-binding", SASL_CB), "{:?}", old.features);
    let new = tls_client(&s).await?;
    let cb = feature(&new, "sasl-channel-binding", SASL_CB).expect("listed on TLS 1.3");
    assert!(cb.children().any(|t| t.attr("type") == Some("tls-exporter")), "{cb}");
    Ok(())
}

#[tokio::test]
async fn a_header_without_a_version_is_answered_without_one_then_refused() -> anyhow::Result<()> {
    // RFC 6120 §4.7.5: no version means 0.9, and the answer SHOULD NOT carry one.
    let s = server().await?;
    let (c, first) = open_raw(&s, &header_with(DOMAIN, ns::STREAM, ns::CLIENT, None)).await?;
    assert_eq!(c.header_attr("version"), None);
    assert_eq!(stream_error_condition(&first).as_deref(), Some("unsupported-version"), "{first}");
    let (c, _) = open_raw(&s, &header(DOMAIN)).await?;
    assert_eq!(c.header_attr("version"), Some("1.0"));
    Ok(())
}

#[tokio::test]
async fn a_new_bind2_device_gets_what_arrived_while_nobody_was_online() -> anyhow::Result<()> {
    // A fresh Monal install has no place in the archive to catch up from (XEP-0386 §3.2
    // assumes one), so offline messages are its only way to see these.
    let s = server().await?;
    let mut b = s.login("bob", "password1").await?;
    b.send(&message("alice@quark.test", "chat", "while away")).await?;
    b.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    let ua = agent_id();
    let mut c = tls_client(&s).await?;
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&ua), bind2("phone", vec![])]).await?;
    assert!(matches!(end, SaslEnd::Success(_)), "{end:?}");
    c.send(&Element::new("presence", ns::CLIENT)).await?;
    let m = c.expect(|e| e.name() == "message").await?;
    assert_eq!(m.child_text("body", ns::CLIENT).as_deref(), Some("while away"), "{m}");
    // Answered once the presence (and with it the offline messages) is handled.
    c.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    c.close().await?;
    // The same device next time catches up from the archive (XEP-0386 §3.2).
    b.send(&message("alice@quark.test", "chat", "archived")).await?;
    b.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    let mut c = tls_client(&s).await?;
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&ua), bind2("phone", vec![])]).await?;
    assert!(matches!(end, SaslEnd::Success(_)), "{end:?}");
    c.send(&Element::new("presence", ns::CLIENT)).await?;
    let got = drain(&mut c).await?;
    assert!(got.iter().all(|m| m.child_text("body", ns::CLIENT).is_none()), "{got:?}");
    Ok(())
}

#[tokio::test]
async fn a_new_bind2_device_that_drops_before_presence_still_gets_them_next_time() -> anyhow::Result<()> {
    // A device counts as known only once its offline messages were handed to it: a first
    // connection lost between Bind2 and initial presence mustn't make the next one skip them.
    let s = server().await?;
    let mut b = s.login("bob", "password1").await?;
    b.send(&message("alice@quark.test", "chat", "while away")).await?;
    b.iq_get(Some(DOMAIN), Element::new("ping", ns::PING)).await?;
    let ua = agent_id();
    let mut c = tls_client(&s).await?;
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&ua), bind2("phone", vec![])]).await?;
    assert!(matches!(end, SaslEnd::Success(_)), "{end:?}");
    c.drop_connection();
    let mut c = tls_client(&s).await?;
    let end = sasl2_scram(&mut c, "alice", "password1", vec![user_agent(&ua), bind2("phone", vec![])]).await?;
    assert!(matches!(end, SaslEnd::Success(_)), "{end:?}");
    c.send(&Element::new("presence", ns::CLIENT)).await?;
    let m = c.expect(|e| e.name() == "message").await?;
    assert_eq!(m.child_text("body", ns::CLIENT).as_deref(), Some("while away"), "{m}");
    Ok(())
}
