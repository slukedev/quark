//! XEP-0280 (Message Carbons), XEP-0191 (Blocking) and XEP-0313 (Message
//! Archive Management).

use anyhow::{Context, bail, ensure};
use xmpp_conformance::im;
use xmpp_conformance::session::{message_with_body, presence_from};
use xmpp_conformance::{Element, Session, area, conformance_test, disco, ns, require_area, stanza};

async fn server_has(s: &mut Session, var: &str) -> anyhow::Result<bool> {
    let domain = s.cfg.domain.clone();
    Ok(disco::info(s, Some(&domain), None).await?.has_feature(var))
}

async fn account_has(s: &mut Session, var: &str) -> anyhow::Result<bool> {
    let bare = s.bare();
    Ok(disco::info(s, Some(&bare), None).await.map(|i| i.has_feature(var)).unwrap_or(false))
}

fn carbon_of<'a>(el: &'a Element, kind: &str) -> Option<&'a Element> {
    el.find(kind, ns::CARBONS)?.find("forwarded", ns::FORWARD)?.find("message", ns::CLIENT)
}

async fn enable_carbons(s: &mut Session) -> anyhow::Result<()> {
    s.iq_ok(stanza::iq_set(None, Element::new("enable", ns::CARBONS))).await.context("XEP-0280 4: enabling carbons")?;
    Ok(())
}

conformance_test!(xep0280_received_and_sent_carbons, accounts = 2, |ctx| {
    let mut r1 = ctx.online(0, 0).await?;
    require_area!(ctx, area::CARBONS, server_has(&mut r1, ns::CARBONS).await?);
    let mut r2 = ctx.online(0, 0).await?;
    enable_carbons(&mut r1).await?;
    enable_carbons(&mut r2).await?;
    let mut b = ctx.online(1, 0).await?;
    let bare = r1.bare();

    b.send(&stanza::message(&r1.full(), "chat", "to r1")).await?;
    r1.recv_matching("direct", message_with_body("to r1")).await?;
    let carbon = r2
        .recv_matching("received carbon", |e| carbon_of(e, "received").is_some_and(|m| stanza::body(m).as_deref() == Some("to r1")))
        .await
        .context("XEP-0280 5: other carbons-enabled resources MUST get a <received/> copy")?;
    ensure!(
        carbon.get_attr("from") == Some(bare.as_str()),
        "XEP-0280 11: a carbon MUST come from the user's bare JID, otherwise clients must ignore it: {carbon}"
    );
    let inner = carbon_of(&carbon, "received").context("checked")?;
    ensure!(inner.get_attr("from") == Some(b.full().as_str()), "forwarded message lost its original 'from': {carbon}");

    r1.send(&stanza::message(&b.full(), "chat", "from r1")).await?;
    b.recv_matching("message from r1", message_with_body("from r1")).await?;
    let sent = r2
        .recv_matching("sent carbon", |e| carbon_of(e, "sent").is_some_and(|m| stanza::body(m).as_deref() == Some("from r1")))
        .await
        .context("XEP-0280 6: outbound messages MUST be copied as <sent/>")?;
    ensure!(sent.get_attr("from") == Some(bare.as_str()), "sent carbon must come from the bare JID: {sent}");
    let echoed = r1.expect_none("a carbon of its own outbound message", |e| carbon_of(e, "sent").is_some()).await;
    ctx.should(echoed.is_ok(), format!("XEP-0280 8: the server SHOULD NOT copy a message back to the sending resource: {:?}", echoed.err()))
});

conformance_test!(xep0280_private_and_disabled, accounts = 2, |ctx| {
    let mut r1 = ctx.online(0, 0).await?;
    require_area!(ctx, area::CARBONS, server_has(&mut r1, ns::CARBONS).await?);
    let mut r2 = ctx.online(0, 0).await?;
    let mut never = ctx.online(0, 0).await?;
    enable_carbons(&mut r1).await?;
    enable_carbons(&mut r2).await?;
    let mut b = ctx.online(1, 0).await?;

    let private =
        stanza::message(&b.full(), "chat", "private").child(Element::new("private", ns::CARBONS)).child(Element::new("no-copy", ns::HINTS));
    r1.send(&private).await?;
    b.recv_matching("private message", message_with_body("private")).await?;
    r2.expect_none("a carbon of a <private/> message (XEP-0280 7)", |e| {
        carbon_of(e, "sent").is_some_and(|m| stanza::body(m).as_deref() == Some("private"))
    })
    .await?;
    b.send(&stanza::message(&r1.full(), "chat", "not for never")).await?;
    r1.recv_matching("direct", message_with_body("not for never")).await?;
    never
        .expect_none("carbons on a resource that never enabled them", |e| {
            carbon_of(e, "received").is_some_and(|m| stanza::body(m).as_deref() == Some("not for never"))
        })
        .await?;

    r2.iq_ok(stanza::iq_set(None, Element::new("disable", ns::CARBONS))).await.context("XEP-0280 4: disable")?;
    b.send(&stanza::message(&r1.full(), "chat", "after disable")).await?;
    r1.recv_matching("direct", message_with_body("after disable")).await?;
    r2.expect_none("carbons after disabling", |e| {
        carbon_of(e, "received").is_some_and(|m| stanza::body(m).as_deref() == Some("after disable"))
    })
    .await
});

conformance_test!(xep0280_carbon_spoofing_from_other_user_is_not_trusted, accounts = 2, |ctx| {
    // A carbon-looking message from another user must not be given the
    // user's bare JID as sender; the server stamps the real sender.
    let mut r1 = ctx.online(0, 0).await?;
    require_area!(ctx, area::CARBONS, server_has(&mut r1, ns::CARBONS).await?);
    enable_carbons(&mut r1).await?;
    let mut evil = ctx.online(1, 0).await?;
    let fake_inner = stanza::message(&r1.full(), "chat", "forged").attr("from", "someone@example.org/x");
    let fake = Element::new("message", ns::CLIENT)
        .attr("to", r1.full())
        .attr("type", "chat")
        .child(Element::new("received", ns::CARBONS).child(Element::new("forwarded", ns::FORWARD).child(fake_inner)));
    evil.send(&fake).await?;
    let got = r1.recv_matching("forged carbon", |e| carbon_of(e, "received").is_some()).await?;
    ensure!(
        got.get_attr("from") == Some(evil.full().as_str()),
        "SECURITY: a carbon-shaped message from another user was not stamped with its real sender: {got}"
    );
    Ok(())
});

async fn blocklist(s: &mut Session) -> anyhow::Result<Vec<String>> {
    let resp = s.iq_ok(stanza::iq_get(None, Element::new("blocklist", ns::BLOCKING))).await?;
    let list = resp.find("blocklist", ns::BLOCKING).context("XEP-0191 3.2: result must contain <blocklist/>")?;
    Ok(list.find_all("item", ns::BLOCKING).filter_map(|i| i.get_attr("jid").map(str::to_owned)).collect())
}

fn block_item(jid: &str) -> Element {
    Element::new("item", ns::BLOCKING).attr("jid", jid)
}

conformance_test!(xep0191_block_and_unblock, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    require_area!(ctx, area::BLOCKING, server_has(&mut a, ns::BLOCKING).await?);
    let mut a2 = ctx.online(0, 0).await?;
    ensure!(blocklist(&mut a).await?.is_empty(), "a new account must have an empty blocklist");
    blocklist(&mut a2).await?;
    let mut b = ctx.online(1, 0).await?;
    im::befriend(&mut a, &mut b).await?;
    let b_bare = b.bare();

    a.iq_ok(stanza::iq_set(None, Element::new("block", ns::BLOCKING).child(block_item(&b_bare)))).await.context("XEP-0191 3.3")?;
    a2.recv_matching("block push", |e| e.find("block", ns::BLOCKING).is_some())
        .await
        .context("XEP-0191 3.3: the server MUST push the change to all resources that requested the blocklist")?;
    let a_full = a.full();
    b.recv_matching("unavailable from blocker", presence_from(&a_full, Some("unavailable")))
        .await
        .context("XEP-0191 3.3: blocking MUST send unavailable presence to the blocked JID")?;
    ensure!(blocklist(&mut a).await? == [b_bare.clone()], "blocklist does not contain the blocked JID");

    b.send(&stanza::message(&a.full(), "chat", "blocked?").attr("id", "blk-msg")).await?;
    b.barrier().await?;
    a.expect_none("a message from a blocked JID (XEP-0191 3.5)", message_with_body("blocked?")).await?;
    let bounce = b.queued().find(|e| e.get_attr("id") == Some("blk-msg")).cloned();
    ctx.should(bounce.is_some(), "XEP-0191 3.5: the server SHOULD return an error for a blocked message")?;
    if let Some(err) = bounce {
        let e = stanza::stanza_error(&err)?;
        ctx.should(
            e.condition == "service-unavailable",
            format!("XEP-0191 3.5: the error SHOULD be <service-unavailable/>, got <{}/>", e.condition),
        )?;
    }
    let resp = b.iq(stanza::iq_get(Some(&a.full()), stanza::query("urn:example:conformance:probe"))).await?;
    let e = stanza::stanza_error(&resp).context("XEP-0191 3.5: IQ get/set from a blocked JID MUST get an error")?;
    ctx.should(e.condition == "service-unavailable", format!("XEP-0191 3.5: SHOULD be <service-unavailable/>, got <{}/>", e.condition))?;

    a.send(&stanza::message(&b.full(), "chat", "outbound").attr("id", "blk-out")).await?;
    let err = a.recv_matching("outbound block error", |e| e.get_attr("id") == Some("blk-out")).await?;
    stanza::expect_error(&err, "not-acceptable").context("XEP-0191 3.6: outbound to a blocked JID MUST be <not-acceptable/>")?;
    ensure!(
        err.find("error", ns::CLIENT).and_then(|e| e.find("blocked", ns::BLOCKING_ERRORS)).is_some(),
        "XEP-0191 3.6: the error MUST contain <blocked xmlns='{}'/>: {err}",
        ns::BLOCKING_ERRORS
    );
    b.expect_none("a message from someone who blocked us", message_with_body("outbound")).await?;

    a.iq_ok(stanza::iq_set(None, Element::new("unblock", ns::BLOCKING).child(block_item(&b_bare)))).await.context("XEP-0191 3.4")?;
    a2.recv_matching("unblock push", |e| e.find("unblock", ns::BLOCKING).is_some()).await?;
    b.send(&stanza::message(&a.full(), "chat", "unblocked")).await?;
    a.recv_matching("message after unblock", message_with_body("unblocked")).await?;
    Ok(())
});

conformance_test!(xep0191_empty_block_is_bad_request, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::BLOCKING, server_has(&mut a, ns::BLOCKING).await?);
    let resp = a.iq(stanza::iq_set(None, Element::new("block", ns::BLOCKING))).await?;
    stanza::expect_error(&resp, "bad-request").context("XEP-0191 3.3: <block/> without items MUST get <bad-request/>")?;
    Ok(())
});

conformance_test!(xep0191_unblock_all, accounts = 3, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::BLOCKING, server_has(&mut a, ns::BLOCKING).await?);
    let block = Element::new("block", ns::BLOCKING).child(block_item(&ctx.account(1).bare())).child(block_item(&ctx.account(2).bare()));
    a.iq_ok(stanza::iq_set(None, block)).await?;
    ensure!(blocklist(&mut a).await?.len() == 2, "XEP-0191 3.3: <block/> may carry several items");
    a.iq_ok(stanza::iq_set(None, Element::new("unblock", ns::BLOCKING))).await.context("XEP-0191 3.4: empty <unblock/> clears the list")?;
    ensure!(blocklist(&mut a).await?.is_empty(), "XEP-0191 3.4: blocklist not cleared");
    Ok(())
});

async fn mam_query(s: &mut Session, query_id: &str, with: Option<&str>, rsm: Option<Element>) -> anyhow::Result<(Vec<Element>, Element)> {
    let mut q = Element::new("query", ns::MAM).attr("queryid", query_id);
    if let Some(with) = with {
        let form = Element::new("x", ns::DATA_FORMS)
            .attr("type", "submit")
            .child(
                Element::new("field", ns::DATA_FORMS)
                    .attr("var", "FORM_TYPE")
                    .attr("type", "hidden")
                    .child(Element::new("value", ns::DATA_FORMS).text(ns::MAM)),
            )
            .child(Element::new("field", ns::DATA_FORMS).attr("var", "with").child(Element::new("value", ns::DATA_FORMS).text(with)));
        q = q.child(form);
    }
    if let Some(rsm) = rsm {
        q = q.child(rsm);
    }
    let id = xmpp_conformance::random_token(10);
    s.send(&stanza::iq_set(None, q).attr("id", id.as_str())).await?;
    let mut results = Vec::new();
    loop {
        let el = s
            .recv_matching("MAM result or fin", |e| {
                e.get_attr("id") == Some(id.as_str()) || e.find("result", ns::MAM).is_some_and(|r| r.get_attr("queryid") == Some(query_id))
            })
            .await?;
        if el.name() == "iq" {
            stanza::expect_result(&el)?;
            let fin = el.find("fin", ns::MAM).context("XEP-0313 4.3: the final IQ MUST contain <fin/>")?.clone();
            return Ok((results, fin));
        }
        let result = el.find("result", ns::MAM).context("checked")?;
        ensure!(result.get_attr("id").is_some(), "XEP-0313 4.2: each <result/> MUST have the archive id: {el}");
        result.find("forwarded", ns::FORWARD).context("XEP-0313 4.2: <result/> wraps a <forwarded/>")?;
        if let Some(from) = el.get_attr("from") {
            ensure!(from == s.bare(), "XEP-0313 4.2: results from the user's archive come from the bare JID: {el}");
        }
        results.push(el);
    }
}

fn mam_body(el: &Element) -> Option<String> {
    el.find("result", ns::MAM)?.find("forwarded", ns::FORWARD)?.find("message", ns::CLIENT).and_then(stanza::body)
}

conformance_test!(xep0313_archive_query_and_paging, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    require_area!(ctx, area::MAM, account_has(&mut a, ns::MAM).await?);
    let mut b = ctx.online(1, 0).await?;
    let bodies = ["mam one", "mam two", "mam three"];
    for body in bodies {
        b.send(&stanza::message(&a.full(), "chat", body)).await?;
        let got = a.recv_matching(body, message_with_body(body)).await?;
        let sid = got.find("stanza-id", ns::STANZA_ID);
        ensure!(
            sid.is_some_and(|s| s.get_attr("by") == Some(a.bare().as_str())),
            "XEP-0313 3.5: archived messages MUST carry <stanza-id by='{}'/>: {got}",
            a.bare()
        );
    }
    let b_bare = b.bare();
    let (all, fin) = mam_query(&mut a, "q1", Some(&b_bare), None).await.context("XEP-0313 4")?;
    let all_delayed = all.iter().all(|r| {
        r.find("result", ns::MAM).and_then(|x| x.find("forwarded", ns::FORWARD)).is_some_and(|f| f.find("delay", ns::DELAY).is_some())
    });
    ctx.should(all_delayed, "XEP-0313 4.2: <forwarded/> SHOULD carry <delay/> with the original time")?;
    let got: Vec<_> = all.iter().filter_map(mam_body).collect();
    ensure!(got == bodies, "XEP-0313 4.1: archive must return the messages in order, got {got:?}");
    ensure!(fin.get_attr("complete") == Some("true"), "XEP-0313 4.3: a complete result set MUST say complete='true': {fin}");

    let page1 = Element::new("set", ns::RSM).child(Element::new("max", ns::RSM).text("2"));
    let (first, fin1) = mam_query(&mut a, "q2", Some(&b_bare), Some(page1)).await?;
    ensure!(first.len() == 2, "XEP-0059: max=2 must return two results, got {}", first.len());
    ensure!(fin1.get_attr("complete") != Some("true"), "XEP-0313 4.3: a partial page MUST NOT claim complete: {fin1}");
    let last =
        fin1.find("set", ns::RSM).and_then(|s| s.child_text("last", ns::RSM)).context("XEP-0313 4.3: <fin/> MUST include RSM <last/>")?;
    let page2 =
        Element::new("set", ns::RSM).child(Element::new("max", ns::RSM).text("2")).child(Element::new("after", ns::RSM).text(&last));
    let (second, fin2) = mam_query(&mut a, "q3", Some(&b_bare), Some(page2)).await?;
    let rest: Vec<_> = second.iter().filter_map(mam_body).collect();
    ensure!(rest == ["mam three"], "XEP-0059 paging must continue after <last/>, got {rest:?}");
    ensure!(fin2.get_attr("complete") == Some("true"), "last page must be complete: {fin2}");
    Ok(())
});

conformance_test!(xep0313_archive_is_private, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    require_area!(ctx, area::MAM, account_has(&mut a, ns::MAM).await?);
    let mut b = ctx.login(1).await?;
    let q = Element::new("query", ns::MAM).attr("queryid", "peek");
    let resp = b.iq(stanza::iq_set(Some(&a.bare()), q)).await?;
    match stanza::kind(&resp) {
        Some("error") => Ok(()),
        _ => bail!("SECURITY / XEP-0313 7: querying another user's archive must fail: {resp}"),
    }
});
