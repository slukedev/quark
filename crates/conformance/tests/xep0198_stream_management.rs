//! XEP-0198 (Stream Management): acks, h counting and resumption.

use anyhow::{Context, bail, ensure};
use xmpp_conformance::negotiate::{self, SaslRequest};
use xmpp_conformance::session::message_with_body;
use xmpp_conformance::{Ctx, Element, Session, XmppStream, area, conformance_test, ns, require_area, stanza};

async fn enable(s: &mut Session, resume: bool) -> anyhow::Result<Element> {
    let req = if resume { format!("<enable xmlns='{}' resume='true'/>", ns::SM) } else { format!("<enable xmlns='{}'/>", ns::SM) };
    s.sm_auto_ack = false;
    s.send_raw(req).await?;
    let reply = s.recv_matching("<enabled/> or <failed/>", |e| e.ns() == ns::SM && matches!(e.name(), "enabled" | "failed")).await?;
    ensure!(reply.name() == "enabled", "XEP-0198 3: enabling stream management failed: {reply}");
    s.sm_inbound = Some(0);
    Ok(reply)
}

async fn request_ack(s: &mut Session) -> anyhow::Result<u32> {
    // XEP-0198 4: either side MAY send <a/> at any time, so ignore stale ones.
    s.discard_queued(|e| e.is("a", ns::SM));
    s.send_raw(format!("<r xmlns='{}'/>", ns::SM)).await?;
    let a = s.recv_matching("<a/>", |e| e.is("a", ns::SM)).await?;
    a.get_attr("h").context("XEP-0198 4: <a/> MUST carry 'h'")?.parse::<u32>().context("XEP-0198 4: 'h' must be an unsigned integer")
}

fn sm_offered(s: &Session) -> bool {
    s.stream.feature("sm", ns::SM).is_some()
}

/// Authenticates account `i` on a fresh stream without binding.
async fn authenticated(ctx: &Ctx, i: usize) -> anyhow::Result<XmppStream> {
    let mut s = ctx.secured().await?;
    let a = ctx.account(i).clone();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    negotiate::authenticate(&mut s, &SaslRequest::new(mech, &a.localpart, &a.password)).await?;
    negotiate::restart(&mut s).await?;
    Ok(s)
}

conformance_test!(enable_is_acknowledged, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::SM, sm_offered(&a));
    enable(&mut a, false).await?;
    ensure!(request_ack(&mut a).await? == 0, "XEP-0198 4: nothing handled yet, so h must be 0");
    Ok(())
});

conformance_test!(h_counts_every_handled_stanza, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::SM, sm_offered(&a));
    enable(&mut a, false).await?;
    let domain = ctx.cfg.domain.clone();
    for _ in 0..3 {
        a.iq_ok(stanza::iq_get(Some(&domain), stanza::query(ns::DISCO_INFO))).await?;
    }
    a.send(&stanza::presence()).await?;
    let me = a.full();
    a.send(&stanza::message(&me, "chat", "counted")).await?;
    a.recv_matching("own message", message_with_body("counted")).await?;
    let h = request_ack(&mut a).await?;
    ensure!(h == 5, "XEP-0198 4: h must count all 5 stanzas (3 iq, 1 presence, 1 message), got {h}");
    Ok(())
});

conformance_test!(server_requests_are_answered_and_counted, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::SM, sm_offered(&a));
    enable(&mut a, false).await?;
    a.sm_auto_ack = true;
    let me = a.full();
    for i in 0..3 {
        a.send(&stanza::message(&me, "chat", &format!("n{i}"))).await?;
        a.recv_matching("echo", message_with_body(&format!("n{i}"))).await?;
    }
    ensure!(a.sm_inbound == Some(3), "client-side count should be 3, got {:?}", a.sm_inbound);
    a.send_raw(format!("<a xmlns='{}' h='3'/>", ns::SM)).await?;
    a.barrier().await.context("XEP-0198 4: a correct <a/> must be accepted")?;
    Ok(())
});

conformance_test!(resumption_redelivers_unacknowledged_stanzas, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::SM, sm_offered(&a));
    a.go_online(0).await?;
    let enabled = enable(&mut a, true).await?;
    if !matches!(enabled.get_attr("resume"), Some("true" | "1")) {
        eprintln!("SKIP {}: server does not offer resumption", ctx.name);
        return Ok(());
    }
    let previd = enabled.get_attr("id").context("XEP-0198 5: resumable <enabled/> MUST carry 'id'")?.to_owned();
    let full = a.full();

    let mut b = ctx.login(1).await?;
    b.send(&stanza::message(&full, "chat", "before drop")).await?;
    a.recv_matching("first message", message_with_body("before drop")).await?;
    // Do not ack, then vanish.
    a.abort();
    b.send(&stanza::message(&full, "chat", "while away")).await?;
    b.barrier().await?;

    let mut s = authenticated(&ctx, 0).await?;
    s.send_raw(format!("<resume xmlns='{}' previd='{previd}' h='0'/>", ns::SM)).await?;
    let mut redelivered = Vec::new();
    let resumed = loop {
        let el = s.next_element().await?;
        if el.ns() == ns::SM && el.name() == "failed" {
            bail!("XEP-0198 5: resumption failed: {el}");
        }
        if el.is("resumed", ns::SM) {
            break el;
        }
    };
    ensure!(resumed.get_attr("previd") == Some(previd.as_str()), "XEP-0198 5: <resumed/> MUST echo previd: {resumed}");
    ensure!(resumed.get_attr("h").is_some(), "XEP-0198 5: <resumed/> MUST carry 'h': {resumed}");
    let deadline = tokio::time::Instant::now() + ctx.cfg.timeout;
    while redelivered.len() < 2 {
        let el = match s.next_element_until(deadline).await {
            Ok(el) => el,
            Err(_) => break,
        };
        if let Some(body) = stanza::body(&el) {
            redelivered.push(body);
        }
    }
    ensure!(
        redelivered.iter().any(|b| b == "before drop") && redelivered.iter().any(|b| b == "while away"),
        "XEP-0198 5: unacknowledged stanzas must be retransmitted after resumption, got {redelivered:?}"
    );
    Ok(())
});

conformance_test!(resume_with_unknown_id_fails_cleanly, accounts = 1, |ctx| {
    let a = ctx.login(0).await?;
    require_area!(ctx, area::SM, sm_offered(&a));
    drop(a);
    let mut s = authenticated(&ctx, 0).await?;
    s.send_raw(format!("<resume xmlns='{}' previd='no-such-session' h='0'/>", ns::SM)).await?;
    let reply = s.next_element().await?;
    ensure!(reply.is("failed", ns::SM), "XEP-0198 5: an unknown previd MUST get <failed/>: {reply}");
    ctx.should(
        reply.find("item-not-found", ns::STANZA_ERRORS).is_some(),
        format!("XEP-0198 5: <failed/> SHOULD carry <item-not-found/>: {reply}"),
    )?;
    let bound = negotiate::bind(&mut s, None).await;
    ctx.should(bound.is_ok(), format!("XEP-0198 5: after a failed resume the server SHOULD allow binding: {bound:?}"))
});
