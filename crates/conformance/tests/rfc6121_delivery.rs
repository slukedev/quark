//! RFC 6121 section 8 (server delivery rules), RFC 7622 (address
//! preparation and comparison) and XEP-0160 (offline messages).

use anyhow::{Context, ensure};
use xmpp_conformance::session::message_with_body;
use xmpp_conformance::{Element, Session, area, conformance_test, disco, ns, require_area, stanza};

fn custom_get(to: &str) -> Element {
    stanza::iq_get(Some(to), Element::new("query", "urn:example:conformance:probe"))
}

fn unique(tag: &str) -> String {
    format!("{tag} {}", xmpp_conformance::random_token(8))
}

/// Answers the next custom IQ with a result.
async fn answer_custom_iq(s: &mut Session) -> anyhow::Result<Element> {
    let req = s.recv_matching("custom iq", |e| e.name() == "iq" && e.find("query", "urn:example:conformance:probe").is_some()).await?;
    let reply = Element::new("iq", ns::CLIENT)
        .attr("type", "result")
        .attr("id", req.get_attr("id").unwrap_or_default())
        .attr_opt("to", req.get_attr("from"));
    s.send(&reply).await?;
    Ok(req)
}

conformance_test!(iq_to_nonexistent_account_gets_service_unavailable, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let ghost = format!("ghost{}@{}", xmpp_conformance::random_token(8), ctx.cfg.domain);
    let resp = a.iq(stanza::iq_get(Some(&ghost), stanza::query(ns::DISCO_INFO))).await?;
    stanza::expect_error(&resp, "service-unavailable").context("RFC 6121 8.5.1")?;
    Ok(())
});

conformance_test!(message_to_nonexistent_account_is_dropped_or_bounced, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let ghost = format!("ghost{}@{}", xmpp_conformance::random_token(8), ctx.cfg.domain);
    let msg = stanza::message(&ghost, "chat", "hello?").attr("id", "to-ghost");
    a.send(&msg).await?;
    a.barrier().await?;
    if let Some(err) = a.queued().find(|e| e.get_attr("id") == Some("to-ghost")).cloned() {
        stanza::expect_error(&err, "service-unavailable").context("RFC 6121 8.5.1: the only allowed error is <service-unavailable/>")?;
    }
    Ok(())
});

conformance_test!(iq_to_bare_jid_is_handled_by_the_server, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut b = ctx.online(1, 0).await?;
    let resp = a.iq(custom_get(&b.bare())).await?;
    stanza::expect_error(&resp, "service-unavailable")
        .context("RFC 6121 8.5.2.1.3: the server answers IQs to a bare JID itself; unknown payloads get <service-unavailable/>")?;
    b.expect_none("an IQ addressed to the bare JID (RFC 6121 8.5.2.1.3 MUST NOT deliver)", |e| {
        e.name() == "iq" && e.find("query", "urn:example:conformance:probe").is_some()
    })
    .await
});

conformance_test!(iq_to_unknown_resource_gets_service_unavailable, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let _b = ctx.online(1, 0).await?;
    let target = format!("{}/no-such-resource", ctx.account(1).bare());
    let resp = a.iq(custom_get(&target)).await?;
    stanza::expect_error(&resp, "service-unavailable").context("RFC 6121 8.5.3.2.3")?;
    Ok(())
});

conformance_test!(iq_between_own_resources_round_trips, accounts = 1, |ctx| {
    let mut r1 = ctx.online(0, 0).await?;
    let mut r2 = ctx.online(0, 0).await?;
    let target = r2.full();
    let id = "between-resources";
    r1.send(&custom_get(&target).attr("id", id)).await?;
    let req = answer_custom_iq(&mut r2).await.context("RFC 6121 8.5.3.1: IQ to a connected full JID is delivered")?;
    ensure!(req.get_attr("from") == Some(r1.full().as_str()), "from not stamped: {req}");
    let resp = r1.recv_matching("result", |e| e.get_attr("id") == Some(id)).await?;
    stanza::expect_result(&resp)?;
    ensure!(resp.get_attr("from") == Some(target.as_str()), "RFC 6121 8.5.3.1: result must come from the answering resource: {resp}");
    Ok(())
});

conformance_test!(resourcepart_comparison_is_case_sensitive, accounts = 1, |ctx| {
    let mut asker = ctx.online(0, 0).await?;
    let mut target = ctx.login_with(0, &xmpp_conformance::LoginOptions::resource("Mobile")).await?;
    target.go_online(0).await?;
    if target.jid.resource.as_deref() != Some("Mobile") {
        eprintln!("SKIP {}: server replaced the requested resource", ctx.name);
        return Ok(());
    }
    let wrong_case = format!("{}/mobile", asker.bare());
    let resp = asker.iq(custom_get(&wrong_case)).await?;
    stanza::expect_error(&resp, "service-unavailable")
        .context("RFC 7622 3.4: resourceparts compare case-sensitively, so /mobile is not /Mobile")?;
    let right = format!("{}/Mobile", asker.bare());
    asker.send(&custom_get(&right).attr("id", "exact-case")).await?;
    answer_custom_iq(&mut target).await?;
    Ok(())
});

conformance_test!(localpart_and_domain_compare_case_insensitively, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut b = ctx.login(1).await?;
    let upper = format!("{}@{}", ctx.account(0).localpart.to_uppercase(), ctx.cfg.domain.to_uppercase());
    let body = unique("case");
    b.send(&stanza::message(&upper, "chat", &body)).await?;
    a.recv_matching("message to uppercased JID", message_with_body(&body))
        .await
        .context("RFC 7622 3.2/3.3: localpart and domainpart are case-mapped before comparison")?;
    Ok(())
});

conformance_test!(fullwidth_localpart_is_width_mapped, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut b = ctx.login(1).await?;
    // U+FF41.. are FULLWIDTH LATIN SMALL LETTER forms; digits U+FF10...
    let fullwidth: String = ctx
        .account(0)
        .localpart
        .chars()
        .map(|c| match c {
            'a'..='z' => char::from_u32(0xFF41 + (c as u32 - 'a' as u32)).unwrap_or(c),
            '0'..='9' => char::from_u32(0xFF10 + (c as u32 - '0' as u32)).unwrap_or(c),
            _ => c,
        })
        .collect();
    let to = format!("{fullwidth}@{}", ctx.cfg.domain);
    let body = unique("width");
    b.send(&stanza::message(&to, "chat", &body).attr("id", "fullwidth")).await?;
    let delivered = a.recv_matching("message to fullwidth JID", message_with_body(&body)).await;
    ensure!(
        delivered.is_ok(),
        "RFC 7622 3.3.1 (width mapping) / RFC 6122 nodeprep (NFKC): fullwidth letters must map to the ASCII account"
    );
    Ok(())
});

conformance_test!(trailing_dot_in_domain_is_stripped, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut b = ctx.login(1).await?;
    let to = format!("{}.", ctx.account(0).bare());
    let body = unique("dot");
    b.send(&stanza::message(&to, "chat", &body)).await?;
    a.recv_matching("message to domain with trailing dot", message_with_body(&body))
        .await
        .context("RFC 7622 3.2: a trailing dot MUST be stripped before routing")?;
    Ok(())
});

conformance_test!(invalid_localpart_gets_jid_malformed, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let bad = format!("has space@{}", ctx.cfg.domain);
    let resp = a.iq(stanza::iq_get(Some(&bad), stanza::query(ns::DISCO_INFO))).await?;
    stanza::expect_error(&resp, "jid-malformed").context("RFC 7622 3.3 / 3.8: space is disallowed in a localpart")?;
    Ok(())
});

conformance_test!(oversized_localpart_gets_jid_malformed, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let bad = format!("{}@{}", "l".repeat(1024), ctx.cfg.domain);
    let resp = a.iq(stanza::iq_get(Some(&bad), stanza::query(ns::DISCO_INFO))).await?;
    stanza::expect_error(&resp, "jid-malformed").context("RFC 7622 3.3: a localpart is limited to 1023 bytes")?;
    Ok(())
});

conformance_test!(chat_to_bare_jid_reaches_a_nonnegative_resource, accounts = 2, |ctx| {
    // RFC 6121 8.5.2.1.1 leaves "most available" to the server, so any
    // non-negative resource (or all of them) may receive it.
    let mut high = ctx.online(0, 10).await?;
    let mut low = ctx.online(0, 1).await?;
    let mut sender = ctx.login(1).await?;
    let body = unique("priority");
    let to = ctx.account(0).bare();
    sender.send(&stanza::message(&to, "chat", &body)).await?;
    sender.barrier().await?;
    let got = match high.recv_matching("message on r1", message_with_body(&body)).await {
        Ok(m) => m,
        Err(_) => low
            .recv_matching("message on r2", message_with_body(&body))
            .await
            .context("RFC 6121 8.5.2.1.1: a chat message to the bare JID MUST reach a non-negative resource")?,
    };
    ensure!(got.get_attr("to") == Some(to.as_str()), "RFC 6121 8.5.2.1.1: server MUST NOT rewrite 'to': {got}");
    Ok(())
});

conformance_test!(negative_priority_resource_never_gets_bare_jid_messages, accounts = 2, |ctx| {
    let mut positive = ctx.online(0, 0).await?;
    let mut negative = ctx.online(0, -5).await?;
    let mut sender = ctx.login(1).await?;
    let to = ctx.account(0).bare();
    for kind in ["chat", "normal", "headline"] {
        let body = unique(kind);
        sender.send(&stanza::message(&to, kind, &body)).await?;
        positive.recv_matching(&format!("{kind} on the non-negative resource"), message_with_body(&body)).await?;
        negative
            .expect_none(&format!("{kind} message on a negative-priority resource (RFC 6121 8.5.2.1.1)"), message_with_body(&body))
            .await?;
    }
    Ok(())
});

conformance_test!(headline_to_bare_jid_reaches_all_nonnegative_resources, accounts = 2, |ctx| {
    let mut r1 = ctx.online(0, 3).await?;
    let mut r2 = ctx.online(0, 0).await?;
    let mut sender = ctx.login(1).await?;
    let body = unique("headline");
    sender.send(&stanza::message(&ctx.account(0).bare(), "headline", &body)).await?;
    r1.recv_matching("headline on r1", message_with_body(&body)).await.context("RFC 6121 8.5.2.1.1")?;
    r2.recv_matching("headline on r2", message_with_body(&body))
        .await
        .context("RFC 6121 8.5.2.1.1: headlines MUST go to all non-negative resources")?;
    Ok(())
});

conformance_test!(groupchat_to_bare_jid_is_bounced, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut sender = ctx.login(1).await?;
    let body = unique("groupchat");
    sender.send(&stanza::message(&a.bare(), "groupchat", &body).attr("id", "gc-bare")).await?;
    let err = sender
        .recv_matching("bounce", |e| e.get_attr("id") == Some("gc-bare"))
        .await
        .context("RFC 6121 8.5.2.1.1: MUST return an error")?;
    let e = stanza::stanza_error(&err)?;
    ctx.should(e.condition == "service-unavailable", format!("bounce SHOULD be <service-unavailable/>, got <{}/>", e.condition))?;
    a.expect_none("a groupchat message to the bare JID (MUST NOT deliver)", message_with_body(&body)).await
});

conformance_test!(error_message_to_bare_jid_is_silently_dropped, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut sender = ctx.login(1).await?;
    let err = stanza::message(&a.bare(), "error", "err-body")
        .child(Element::new("error", ns::CLIENT).attr("type", "cancel").child(Element::new("undefined-condition", ns::STANZA_ERRORS)));
    sender.send(&err).await?;
    sender.barrier().await?;
    a.expect_none("an error message addressed to the bare JID (RFC 6121 8.5.2.1.1)", message_with_body("err-body")).await
});

conformance_test!(chat_to_unknown_resource_falls_back_to_available_resource, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut sender = ctx.login(1).await?;
    let body = unique("fallback");
    sender.send(&stanza::message(&format!("{}/gone", a.bare()), "chat", &body)).await?;
    a.recv_matching("chat via fallback", message_with_body(&body))
        .await
        .context("RFC 6121 8.5.3.2.1: chat to a missing resource MUST reach the one non-negative resource")?;
    Ok(())
});

conformance_test!(normal_message_to_unknown_resource_is_not_delivered, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut sender = ctx.login(1).await?;
    let body = unique("normal-miss");
    sender.send(&stanza::message(&format!("{}/gone", a.bare()), "normal", &body).attr("id", "nm")).await?;
    sender.barrier().await?;
    a.expect_none("a normal message for another resource (RFC 6121 8.5.3.2.1: ignore or bounce)", message_with_body(&body)).await?;
    if let Some(err) = sender.queued().find(|e| e.get_attr("id") == Some("nm")).cloned() {
        stanza::stanza_error(&err)?;
    }
    Ok(())
});

conformance_test!(offline_chat_is_stored_and_delivered_with_delay, accounts = 2, |ctx| {
    let mut sender = ctx.login(1).await?;
    let info = disco::info(&mut sender, Some(&ctx.cfg.domain), None).await?;
    require_area!(ctx, area::OFFLINE, info.has_feature(ns::OFFLINE));
    let body = unique("offline");
    sender.send(&stanza::message(&ctx.account(0).bare(), "chat", &body)).await?;
    sender.barrier().await?;
    let mut a = ctx.login(0).await?;
    a.send(&stanza::presence()).await?;
    let got = a.recv_matching("offline message", message_with_body(&body)).await.context("XEP-0160: stored message on login")?;
    let delay = got.find("delay", ns::DELAY);
    ctx.should(delay.is_some(), format!("XEP-0160 2: stored messages SHOULD carry <delay/>: {got}"))?;
    if let Some(delay) = delay {
        ensure!(
            delay.get_attr("stamp").is_some_and(|s| s.ends_with('Z') && s.contains('T')),
            "XEP-0203 / XEP-0082: <delay/> MUST have a UTC 'stamp': {delay}"
        );
    }
    ensure!(got.get_attr("from") == Some(sender.full().as_str()), "original sender lost: {got}");
    Ok(())
});
