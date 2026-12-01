//! RFC 6120 section 8 (XML stanzas): addressing, IQ semantics, errors and
//! extended content.

use anyhow::{Context, ensure};
use xmpp_conformance::session::message_with_body;
use xmpp_conformance::xml::parse_fragment;
use xmpp_conformance::{Element, Error, conformance_test, ns, stanza};

fn unknown_payload() -> Element {
    Element::new("query", "urn:example:conformance:unknown")
}

conformance_test!(from_is_stamped_by_the_server, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let mut b = ctx.online(1, 0).await?;
    a.send(&stanza::message(&b.full(), "chat", "no from")).await?;
    let got = b.recv_matching("message", message_with_body("no from")).await?;
    ensure!(
        got.get_attr("from") == Some(a.full().as_str()),
        "RFC 6120 8.1.2.1: server MUST add 'from' with the sender's full JID; got {got}"
    );
    Ok(())
});

conformance_test!(spoofed_from_is_overridden_or_rejected, accounts = 3, |ctx| {
    let mut a = ctx.login(0).await?;
    let mut b = ctx.online(1, 0).await?;
    let victim = format!("{}/spoofed", ctx.account(2).bare());
    let msg = stanza::message(&b.full(), "chat", "spoof").attr("from", victim.as_str());
    a.send(&msg).await?;
    match b.recv_matching("message", message_with_body("spoof")).await {
        Ok(got) => ensure!(
            got.get_attr("from") == Some(a.full().as_str()),
            "SECURITY / RFC 6120 8.1.2.1: server MUST override a client-supplied 'from'; recipient saw {got}"
        ),
        Err(_) => {
            // The only other acceptable outcome is an <invalid-from/> stream error.
            let report = a.stream.expect_stream_error().await.context("message was neither delivered nor rejected")?;
            ensure!(report.error.condition == "invalid-from", "expected <invalid-from/>, got <{}/>", report.error.condition);
        }
    }
    Ok(())
});

conformance_test!(server_replies_from_its_domain, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let domain = ctx.cfg.domain.clone();
    let resp = a.iq_ok(stanza::iq_get(Some(&domain), stanza::query(ns::DISCO_INFO))).await?;
    ensure!(
        resp.get_attr("from") == Some(domain.as_str()),
        "RFC 6120 8.1.2.1 rule 2: a stanza the server generates on its own behalf MUST have from='{domain}'; got {resp}"
    );
    if let Some(to) = resp.get_attr("to") {
        ensure!(to == a.full(), "RFC 6120 8.1.1.1: a 'to' on a server reply MUST be the client's full JID; got {resp}");
    }
    Ok(())
});

conformance_test!(iq_without_to_is_answered_for_the_account, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let resp = a.iq_ok(stanza::iq_get(None, stanza::query(ns::ROSTER))).await?;
    if let Some(from) = resp.get_attr("from") {
        ensure!(from == a.bare(), "RFC 6120 8.1.2.1 rule 3: replies on behalf of the account have no 'from' or the bare JID; got {resp}");
    }
    Ok(())
});

conformance_test!(iq_response_preserves_id, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let odd_id = "id with spaces & <markup> \u{e9}";
    let req = stanza::iq_get(Some(&ctx.cfg.domain), stanza::query(ns::DISCO_INFO)).attr("id", odd_id);
    let resp = a.iq(req).await?;
    ensure!(resp.get_attr("id") == Some(odd_id), "RFC 6120 8.2.3: response MUST preserve the id; got {resp}");
    let req = stanza::iq_get(Some(&ctx.cfg.domain), unknown_payload()).attr("id", "err-id");
    let resp = a.iq(req).await?;
    ensure!(resp.get_attr("id") == Some("err-id"), "RFC 6120 8.3.1 rule 3: error MUST carry the request id; got {resp}");
    Ok(())
});

conformance_test!(unknown_iq_namespace_gets_service_unavailable, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let resp = a.iq(stanza::iq_get(Some(&ctx.cfg.domain), unknown_payload())).await?;
    stanza::expect_error(&resp, "service-unavailable").context("RFC 6120 8.4")?;
    let resp = a.iq(stanza::iq_set(Some(&ctx.cfg.domain), unknown_payload())).await?;
    stanza::expect_error(&resp, "service-unavailable").context("RFC 6120 8.4")?;
    Ok(())
});

conformance_test!(iq_with_undefined_type_gets_bad_request, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let req = stanza::iq("query", Some(&ctx.cfg.domain), stanza::query(ns::DISCO_INFO)).attr("id", "badtype");
    a.send(&req).await?;
    let resp = a.recv_matching("reply to iq type='query'", |e| e.get_attr("id") == Some("badtype")).await?;
    stanza::expect_error(&resp, "bad-request").context("RFC 6120 8.2.3 rule 2: invalid IQ type MUST get <bad-request/>")?;
    Ok(())
});

conformance_test!(iq_get_without_payload_is_an_error, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let req = Element::new("iq", ns::CLIENT).attr("type", "get").attr("to", ctx.cfg.domain.as_str()).attr("id", "empty");
    let resp = a.iq(req).await?;
    ensure!(
        stanza::kind(&resp) == Some("error"),
        "RFC 6120 8.2.3 rule 5: an IQ get MUST contain exactly one child; the server answered {resp}"
    );
    let err = stanza::stanza_error(&resp)?;
    ctx.should(err.condition == "bad-request", format!("an empty IQ is a bad request, got <{}/>", err.condition))
});

conformance_test!(iq_set_with_two_payloads_is_an_error, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let req = stanza::iq_set(None, stanza::query(ns::ROSTER)).child(stanza::query(ns::DISCO_INFO));
    let resp = a.iq(req).await?;
    ensure!(
        stanza::kind(&resp) == Some("error"),
        "RFC 6120 8.2.3 rule 5: an IQ set MUST contain exactly one child; the server answered {resp}"
    );
    let err = stanza::stanza_error(&resp)?;
    ctx.should(err.condition == "bad-request", format!("two payloads is a bad request, got <{}/>", err.condition))
});

conformance_test!(result_and_error_iqs_are_never_answered, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let domain = ctx.cfg.domain.clone();
    a.send(&Element::new("iq", ns::CLIENT).attr("type", "result").attr("to", domain.as_str()).attr("id", "unsolicited-result")).await?;
    let err = parse_fragment(
        "<iq xmlns='jabber:client' type='error' id='unsolicited-error'><error type='cancel'>\
         <service-unavailable xmlns='urn:ietf:params:xml:ns:xmpp-stanzas'/></error></iq>",
    )?
    .attr("to", domain.as_str());
    a.send(&err).await?;
    a.barrier().await?;
    a.expect_none("a reply to an IQ result/error (RFC 6120 8.2.3 rule 4, 8.3.1 rule 8)", |e| {
        matches!(e.get_attr("id"), Some("unsolicited-result" | "unsolicited-error"))
    })
    .await
});

conformance_test!(error_stanzas_follow_the_syntax_rules, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let req = stanza::iq_get(Some(&ctx.cfg.domain), unknown_payload());
    let resp = a.iq(req).await?;
    let err = stanza::stanza_error(&resp)?;
    ctx.should(
        err.error_type == "cancel",
        format!("RFC 6120 8.3.3.19: <service-unavailable/> SHOULD have type 'cancel', got {}", err.error_type),
    )?;
    ctx.should(
        resp.get_attr("from").is_none_or(|f| f == ctx.cfg.domain),
        format!("RFC 6120 8.3.1 rule 2: the error SHOULD swap 'to' and 'from'; got {resp}"),
    )
});

conformance_test!(extension_elements_are_delivered_unmodified, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let mut b = ctx.online(1, 0).await?;
    let ext = parse_fragment(
        "<payload xmlns='urn:example:conformance:ext' version='2' xmlns:o='urn:example:other' o:flag='on'>\
         <item key='a&amp;b'>value &lt;1&gt;</item><item key='c'/><nested><o:deep>text</o:deep></nested></payload>",
    )?;
    let msg = stanza::message(&b.full(), "normal", "with extension").child(ext.clone());
    a.send(&msg).await?;
    let got = b.recv_matching("message with extension", message_with_body("with extension")).await?;
    let delivered = got.find("payload", "urn:example:conformance:ext").context("RFC 6120 8.4: unknown extension element was dropped")?;
    ensure!(*delivered == ext, "RFC 6120 8.4: server MUST deliver unknown extensions unmodified\nsent: {ext}\n got: {delivered}");
    ensure!(got.get_attr("id") == msg.get_attr("id"), "message id changed in transit: {got}");
    ensure!(stanza::kind(&got) == Some("normal") || stanza::kind(&got).is_none(), "message type changed: {got}");
    Ok(())
});

conformance_test!(presence_extensions_are_delivered_unmodified, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let mut b = ctx.online(1, 0).await?;
    let ext = parse_fragment("<mood xmlns='urn:example:conformance:mood'><happy/><text>ok</text></mood>")?;
    a.send(&stanza::presence_to(&b.full(), None).child(ext.clone())).await?;
    let from = a.full();
    let got = b.recv_matching("directed presence", |e| e.name() == "presence" && e.get_attr("from") == Some(from.as_str())).await?;
    ensure!(got.find("mood", "urn:example:conformance:mood") == Some(&ext), "RFC 6120 8.4: presence extension changed in transit: {got}");
    Ok(())
});

conformance_test!(body_text_survives_escaping_and_unicode, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let mut b = ctx.online(1, 0).await?;
    let body = "<tag> & \"quotes\" 'apos' ]]> \u{e9}\u{4e2d}\u{1F600} \u{10FFFD}\ttab\nnewline";
    a.send(&stanza::message(&b.full(), "chat", body).attr("xml:lang", "fr")).await?;
    let from = a.full();
    let got = b.recv_matching("message", |e| e.name() == "message" && e.get_attr("from") == Some(from.as_str())).await?;
    ensure!(stanza::body(&got).as_deref() == Some(body), "body changed in transit: {got}");
    if let Some(lang) = got.get_attr("xml:lang") {
        ensure!(lang == "fr", "RFC 6120 8.1.5: xml:lang changed from fr to {lang}");
    }
    Ok(())
});

conformance_test!(large_stanza_is_delivered_intact, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let mut b = ctx.online(1, 0).await?;
    // 10,000 code points, about 30 KB: well under any sane stanza limit
    // (RFC 6120 13.12 suggests at least 10,000 bytes).
    let body: String = "\u{263A}\u{4e2d}a<&>".chars().cycle().take(10_000).collect();
    a.send(&stanza::message(&b.full(), "chat", &body)).await?;
    let from = a.full();
    let got = b.recv_matching("large message", |e| e.name() == "message" && e.get_attr("from") == Some(from.as_str())).await?;
    ensure!(stanza::body(&got).as_deref() == Some(body.as_str()), "large body was altered or truncated");
    Ok(())
});

conformance_test!(error_messages_are_not_answered_with_errors, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let nobody = format!("nobody{}@{}", xmpp_conformance::random_token(8), ctx.cfg.domain);
    let err = parse_fragment(
        "<message xmlns='jabber:client' type='error' id='loop'><error type='cancel'>\
         <service-unavailable xmlns='urn:ietf:params:xml:ns:xmpp-stanzas'/></error></message>",
    )?
    .attr("to", nobody.as_str());
    a.send(&err).await?;
    a.barrier().await?;
    a.expect_none("an error in reply to an error (RFC 6120 8.3.1 rule 8)", |e| e.get_attr("id") == Some("loop")).await
});

conformance_test!(stream_survives_many_rapid_stanzas, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let mut b = ctx.online(1, 0).await?;
    let to = b.full();
    let mut batch = String::new();
    for i in 0..200 {
        batch.push_str(&stanza::message(&to, "chat", &format!("burst {i}")).to_xml_in(ns::CLIENT));
    }
    a.send_raw(batch).await?;
    for i in 0..200 {
        let want = format!("burst {i}");
        let got = b.recv_matching(&want, |e| e.name() == "message" && stanza::body(e).is_some_and(|x| x.starts_with("burst "))).await?;
        ensure!(stanza::body(&got).as_deref() == Some(want.as_str()), "RFC 6120 10.1: messages reordered, expected {want:?}, got {got}");
    }
    match a.barrier().await {
        Ok(()) => Ok(()),
        Err(e) if e.downcast_ref::<Error>().is_some_and(|x| x.stream_condition() == Some("policy-violation")) => {
            eprintln!("NOTE {}: server rate-limited the burst with policy-violation", ctx.name);
            Ok(())
        }
        Err(e) => Err(e),
    }
});
