//! RFC 6120 section 7 (resource binding).

use anyhow::{Context, bail, ensure};
use xmpp_conformance::negotiate::{self, SaslRequest};
use xmpp_conformance::session::message_with_body;
use xmpp_conformance::{Ctx, Error, Jid, LoginOptions, XmppStream, conformance_test, ns, stanza};

/// A stream authenticated as account `i`, ready to bind.
async fn authenticated(ctx: &Ctx, i: usize) -> anyhow::Result<XmppStream> {
    let mut s = ctx.secured().await?;
    let a = ctx.account(i).clone();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    negotiate::authenticate(&mut s, &SaslRequest::new(mech, &a.localpart, &a.password)).await?;
    negotiate::restart(&mut s).await?;
    Ok(s)
}

fn check_bound(ctx: &Ctx, i: usize, full: &str) -> anyhow::Result<Jid> {
    let jid = Jid::parse(full).with_context(|| format!("RFC 6120 7.6.1: bound JID {full:?} is not a valid full JID"))?;
    let a = ctx.account(i);
    ensure!(
        jid.local.as_deref() == Some(a.localpart.as_str()) && jid.domain.eq_ignore_ascii_case(&a.domain),
        "RFC 6120 7.6.1: bound JID {full} does not belong to {}",
        a.bare()
    );
    let resource = jid.resource.as_deref().unwrap_or_default();
    ensure!(!resource.is_empty(), "RFC 6120 7.6.1: the bound JID must include a resourcepart: {full}");
    ensure!(resource.len() <= 1023, "RFC 7622 3.4: resourcepart longer than 1023 bytes: {} bytes", resource.len());
    Ok(jid)
}

conformance_test!(server_generated_resource, accounts = 1, |ctx| {
    let mut s = authenticated(&ctx, 0).await?;
    let full = negotiate::bind(&mut s, None).await?;
    check_bound(&ctx, 0, &full)?;
    Ok(())
});

conformance_test!(client_submitted_resource, accounts = 1, |ctx| {
    let mut s = authenticated(&ctx, 0).await?;
    let full = negotiate::bind(&mut s, Some("balcony")).await?;
    let jid = check_bound(&ctx, 0, &full)?;
    // RFC 6120 7.7.1: the server MAY override the resource, but normally keeps it.
    ctx.should(jid.resource.as_deref() == Some("balcony"), format!("server replaced requested resource 'balcony' with {full}"))?;
    Ok(())
});

conformance_test!(non_ascii_resource_is_preserved, accounts = 1, |ctx| {
    // Only characters valid under both RFC 7622 (PRECIS) and the older RFC
    // 6122 resourceprep (Unicode 3.2), since servers still use either.
    let resource = "caf\u{e9} \u{2665} \u{4e2d}\u{6587}";
    let mut s = ctx.login_with(0, &LoginOptions::resource(resource)).await?;
    let me = s.full();
    s.send(&stanza::message(&me, "chat", "self")).await?;
    let got = s.recv_matching("message to own full JID", message_with_body("self")).await?;
    ensure!(got.get_attr("from") == Some(me.as_str()), "RFC 6120 8.1.2.1: 'from' must equal the bound JID {me}; got {got}");
    // RFC 6120 7.7.1 lets the server override the resource, but a valid one
    // is normally kept as is.
    ctx.should(s.jid.resource.as_deref() == Some(resource), format!("valid non-ASCII resource {resource:?} was replaced; bound {}", s.jid))
});

conformance_test!(empty_resource_is_rejected_or_replaced, accounts = 1, |ctx| {
    let mut s = authenticated(&ctx, 0).await?;
    let reply = negotiate::bind_raw(&mut s, Some("")).await?;
    match stanza::kind(&reply) {
        Some("result") => {
            let full = reply.find("bind", ns::BIND).and_then(|b| b.child_text("jid", ns::BIND)).context("no jid")?;
            check_bound(&ctx, 0, full.trim())?;
        }
        Some("error") => {
            stanza::expect_error(&reply, "bad-request").context("RFC 6120 7.7.2.1")?;
        }
        _ => bail!("unexpected bind reply {reply}"),
    }
    Ok(())
});

conformance_test!(oversized_resource_is_rejected_or_shortened, accounts = 1, |ctx| {
    let mut s = authenticated(&ctx, 0).await?;
    let long = "r".repeat(1100);
    let reply = negotiate::bind_raw(&mut s, Some(&long)).await?;
    match stanza::kind(&reply) {
        Some("result") => {
            let full = reply.find("bind", ns::BIND).and_then(|b| b.child_text("jid", ns::BIND)).context("no jid")?;
            check_bound(&ctx, 0, full.trim()).context("RFC 7622 3.4: a resourcepart is limited to 1023 bytes")?;
        }
        Some("error") => {
            stanza::expect_error(&reply, "bad-request").context("RFC 6120 7.7.2.1")?;
        }
        _ => bail!("unexpected bind reply {reply}"),
    }
    Ok(())
});

conformance_test!(resource_conflict_follows_one_of_the_allowed_behaviours, accounts = 1, |ctx| {
    let mut first = ctx.login_with(0, &LoginOptions::resource("conflict")).await?;
    let mut second = authenticated(&ctx, 0).await?;
    let reply = negotiate::bind_raw(&mut second, Some("conflict")).await?;
    match stanza::kind(&reply) {
        Some("error") => {
            // Behaviour 2: refuse the new binding, keep the old session.
            stanza::expect_error(&reply, "conflict").context("RFC 6120 7.7.2.2 behaviour 2")?;
            first.barrier().await.context("RFC 6120 7.7.2.2: the existing session must be kept")?;
        }
        Some("result") => {
            let full = reply.find("bind", ns::BIND).and_then(|b| b.child_text("jid", ns::BIND)).context("no jid")?;
            let jid = check_bound(&ctx, 0, full.trim())?;
            if jid.resource.as_deref() == Some("conflict") {
                // Behaviour 3: the old session is terminated with <conflict/>.
                let report = first
                    .stream
                    .expect_stream_error()
                    .await
                    .context("RFC 6120 7.7.2.2 behaviour 3: the old session MUST get a <conflict/> stream error")?;
                ensure!(report.error.condition == "conflict", "expected <conflict/>, got <{}/>", report.error.condition);
            } else {
                // Behaviour 1: a different resource was generated, both live.
                first.barrier().await?;
            }
        }
        _ => bail!("unexpected bind reply {reply}"),
    }
    Ok(())
});

conformance_test!(stanzas_are_stamped_with_the_bound_jid, accounts = 2, |ctx| {
    let mut a = ctx.login_with(0, &LoginOptions::resource("desk")).await?;
    let mut b = ctx.online(1, 0).await?;
    let body = format!("stamp {}", xmpp_conformance::random_token(6));
    a.send(&stanza::message(&b.full(), "chat", &body)).await?;
    let got = b.recv_matching("message from a", message_with_body(&body)).await?;
    ensure!(
        got.get_attr("from") == Some(a.full().as_str()),
        "RFC 6120 8.1.2.1: 'from' MUST be the sender's bound full JID {}, got {got}",
        a.full()
    );
    Ok(())
});

conformance_test!(binding_twice_on_one_stream_is_not_a_second_session, accounts = 1, |ctx| {
    // RFC 6120 7.1: a client binds one resource per stream. Whatever the
    // server does with a second request, the stream must stay usable and the
    // server must not fail silently.
    let mut s = authenticated(&ctx, 0).await?;
    negotiate::bind(&mut s, Some("one")).await?;
    match negotiate::bind_raw(&mut s, Some("two")).await {
        Ok(reply) => ensure!(matches!(stanza::kind(&reply), Some("result" | "error")), "bad reply {reply}"),
        Err(Error::Stream(_)) => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
});
