//! RFC 6121 section 4 (presence).

use std::time::Duration;

use anyhow::{Context, ensure};
use xmpp_conformance::im;
use xmpp_conformance::session::presence_from;
use xmpp_conformance::{Element, conformance_test, ns, stanza};

fn available(show: Option<&str>, status: &str, priority: i8) -> Element {
    let mut p = stanza::presence();
    if let Some(show) = show {
        p = p.child(Element::new("show", ns::CLIENT).text(show));
    }
    p.child(Element::new("status", ns::CLIENT).text(status)).child(Element::new("priority", ns::CLIENT).text(priority.to_string()))
}

conformance_test!(initial_presence_reaches_all_own_resources, accounts = 1, |ctx| {
    let mut r1 = ctx.online(0, 0).await?;
    let mut r2 = ctx.login(0).await?;
    r2.roster().await?;
    r2.send(&available(None, "second", 1)).await?;
    let r2_full = r2.full();
    r2.recv_matching("own presence", presence_from(&r2_full, None))
        .await
        .context("RFC 6121 4.2.2: initial presence MUST be reflected to the sending resource")?;
    r1.recv_matching("sibling presence", presence_from(&r2_full, None))
        .await
        .context("RFC 6121 4.2.2: initial presence MUST reach the user's other available resources")?;
    Ok(())
});

conformance_test!(presence_is_broadcast_to_subscribers_only, accounts = 3, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut friend = ctx.online(1, 0).await?;
    let mut stranger = ctx.online(2, 0).await?;
    im::subscribe(&mut friend, &mut a).await?;
    friend.clear_queue();
    let a_full = a.full();
    a.send(&available(Some("away"), "lunch \u{1F35C}", 5)).await?;
    // The subscription handshake already delivered an earlier presence, so
    // match on the new <show/> rather than the first presence from a.
    let got = friend
        .recv_matching("broadcast", |e| {
            e.name() == "presence"
                && e.get_attr("from") == Some(a_full.as_str())
                && e.child_text("show", ns::CLIENT).as_deref() == Some("away")
        })
        .await
        .context("RFC 6121 4.4.2: subsequent presence MUST go to subscribers")?;
    ensure!(got.child_text("show", ns::CLIENT).as_deref() == Some("away"), "show lost: {got}");
    ensure!(got.child_text("status", ns::CLIENT).as_deref() == Some("lunch \u{1F35C}"), "status lost: {got}");
    ensure!(got.child_text("priority", ns::CLIENT).as_deref() == Some("5"), "priority lost: {got}");
    stranger.expect_none("presence from a user it is not subscribed to (presence leak)", presence_from(&a_full, None)).await
});

conformance_test!(initial_presence_probes_contacts, accounts = 2, |ctx| {
    let mut contact = ctx.online(1, 0).await?;
    let mut user = ctx.online(0, 0).await?;
    im::subscribe(&mut user, &mut contact).await?;
    contact.send(&available(Some("dnd"), "busy", 0)).await?;
    contact.barrier().await?;
    drop(user);

    let mut fresh = ctx.login(0).await?;
    fresh.roster().await?;
    fresh.send(&stanza::presence()).await?;
    let contact_full = contact.full();
    let got = fresh
        .recv_matching("probe result", presence_from(&contact_full, None))
        .await
        .context("RFC 6121 4.3: on initial presence the server MUST probe contacts and deliver their current presence")?;
    ensure!(got.child_text("show", ns::CLIENT).as_deref() == Some("dnd"), "probe returned stale presence: {got}");
    Ok(())
});

conformance_test!(explicit_unavailable_is_broadcast, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut b = ctx.online(1, 0).await?;
    im::subscribe(&mut b, &mut a).await?;
    b.clear_queue();
    let a_full = a.full();
    a.send(&stanza::presence().attr("type", "unavailable").child(Element::new("status", ns::CLIENT).text("bye"))).await?;
    let got = b.recv_matching("unavailable", presence_from(&a_full, Some("unavailable"))).await.context("RFC 6121 4.5.2")?;
    ensure!(got.child_text("status", ns::CLIENT).as_deref() == Some("bye"), "status of unavailable lost: {got}");
    Ok(())
});

conformance_test!(dropped_connection_produces_unavailable, accounts = 2, |ctx| {
    let a = ctx.online(0, 0).await?;
    let mut b = ctx.online(1, 0).await?;
    let mut a = a;
    im::subscribe(&mut b, &mut a).await?;
    b.clear_queue();
    let a_full = a.full();
    a.abort();
    // Detecting a reset connection can take a moment longer than a reply.
    let deadline = tokio::time::Instant::now() + ctx.cfg.timeout * 2;
    loop {
        let el = b
            .recv_until(deadline)
            .await
            .context("RFC 6121 4.5.2: if a resource becomes unavailable ungracefully the server MUST broadcast unavailable presence")?;
        if el.name() == "presence" && el.get_attr("from") == Some(a_full.as_str()) && stanza::kind(&el) == Some("unavailable") {
            return Ok(());
        }
    }
});

conformance_test!(directed_presence_and_its_unavailable, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    let mut stranger = ctx.online(1, 0).await?;
    let a_full = a.full();
    a.send(&stanza::presence_to(&stranger.full(), None).child(Element::new("status", ns::CLIENT).text("hi"))).await?;
    stranger
        .recv_matching("directed presence", presence_from(&a_full, None))
        .await
        .context("RFC 6121 8.5.3.1: presence to a connected full JID MUST be delivered")?;
    a.send(&available(Some("xa"), "later", 0)).await?;
    a.barrier().await?;
    // RFC 6121 4.6.3 is introduced with "SHOULD process it according to the
    // following rules", so the remaining checks are SHOULD-level.
    let leaked = stranger
        .expect_none("broadcast presence after directed presence (RFC 6121 4.6.3 rule 2)", |e| {
            e.name() == "presence"
                && e.get_attr("from") == Some(a_full.as_str())
                && e.child_text("show", ns::CLIENT).as_deref() == Some("xa")
        })
        .await;
    ctx.should(leaked.is_ok(), format!("{:?}", leaked.err()))?;
    a.abort();
    let deadline = tokio::time::Instant::now() + ctx.cfg.timeout * 2;
    let got = loop {
        match stranger.recv_until(deadline).await {
            Ok(el)
                if el.name() == "presence" && el.get_attr("from") == Some(a_full.as_str()) && stanza::kind(&el) == Some("unavailable") =>
            {
                break true;
            }
            Ok(_) => {}
            Err(_) => break false,
        }
    };
    ctx.should(got, "RFC 6121 4.6.3 rule 2: when the resource goes away, the server MUST route unavailable to directed-presence recipients")
});

conformance_test!(presence_to_bare_jid_reaches_every_resource, accounts = 2, |ctx| {
    let mut r1 = ctx.online(0, 1).await?;
    let mut r2 = ctx.online(0, -1).await?;
    let mut sender = ctx.online(1, 0).await?;
    let from = sender.full();
    sender.send(&stanza::presence_to(&ctx.account(0).bare(), None)).await?;
    r1.recv_matching("presence on r1", presence_from(&from, None)).await.context("RFC 6121 8.5.2.1.2")?;
    r2.recv_matching("presence on negative-priority r2", presence_from(&from, None))
        .await
        .context("RFC 6121 8.5.2.1.2: presence to the bare JID MUST reach all available resources")?;
    Ok(())
});

conformance_test!(presence_probe_from_stranger_reveals_nothing, accounts = 2, |ctx| {
    let a = ctx.online(0, 0).await?;
    let mut stranger = ctx.online(1, 0).await?;
    let a_bare = a.bare();
    let a_full = a.full();
    stranger.send(&stanza::presence_to(&a_bare, Some("probe"))).await?;
    stranger.barrier().await?;
    stranger
        .expect_none_within(
            "available presence in answer to an unauthorized probe (RFC 6121 4.3.2)",
            Duration::from_millis(ctx.cfg.silence.as_millis() as u64),
            |e| e.name() == "presence" && e.get_attr("from") == Some(a_full.as_str()) && stanza::kind(e).is_none(),
        )
        .await?;
    drop(a);
    Ok(())
});
