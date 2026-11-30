//! RFC 6120 section 6 (SASL), RFC 4616 (PLAIN), RFC 5802 and RFC 7677
//! (SCRAM).

use anyhow::{Context, bail, ensure};
use xmpp_conformance::negotiate::{self, SaslRequest};
use xmpp_conformance::sasl::{self, Mechanism};
use xmpp_conformance::{Error, XmppStream, area, conformance_test, ns, require_area, should_level};

fn is_valid_mechanism_name(name: &str) -> bool {
    // RFC 4422 3.1: 1 to 20 characters from [A-Z0-9-_].
    (1..=20).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

async fn expect_sasl_failure(s: &mut XmppStream, req: &SaslRequest<'_>) -> anyhow::Result<String> {
    match negotiate::authenticate(s, req).await {
        Ok(_) => bail!("authentication unexpectedly succeeded"),
        Err(Error::SaslFailure { condition, .. }) => Ok(condition),
        Err(e) => Err(anyhow::Error::new(e).context("expected a SASL <failure/>")),
    }
}

async fn raw_reply(s: &mut XmppStream, raw: &str) -> anyhow::Result<xmpp_conformance::Element> {
    s.send_raw(raw).await?;
    Ok(s.next_element().await?)
}

fn failure_condition(el: &xmpp_conformance::Element) -> anyhow::Result<String> {
    ensure!(el.is("failure", ns::SASL), "expected SASL <failure/>, got {el}");
    el.elements()
        .find(|c| c.ns() == ns::SASL && c.name() != "text")
        .map(|c| c.name().to_owned())
        .context("RFC 6120 6.4.5: <failure/> must contain a defined condition")
}

conformance_test!(offered_mechanism_names_are_valid, accounts = 0, |ctx| {
    let s = ctx.secured().await?;
    let mechs = s.mechanisms();
    ensure!(!mechs.is_empty(), "no SASL mechanisms offered");
    for m in &mechs {
        ensure!(is_valid_mechanism_name(m), "RFC 4422 3.1: invalid mechanism name {m:?}");
    }
    let unique: std::collections::BTreeSet<_> = mechs.iter().collect();
    ensure!(unique.len() == mechs.len(), "duplicate mechanisms offered: {mechs:?}");
    Ok(())
});

conformance_test!(scram_sha1_is_offered, accounts = 0, |ctx| {
    let s = ctx.secured().await?;
    ensure!(
        s.mechanisms().iter().any(|m| m == "SCRAM-SHA-1"),
        "RFC 6120 13.8.3: servers MUST support SCRAM-SHA-1; offered {:?}",
        s.mechanisms()
    );
    Ok(())
});

conformance_test!(scram_sha1_login_verifies_server_signature, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let ok = negotiate::authenticate(&mut s, &SaslRequest::new(Mechanism::ScramSha1, &a.localpart, &a.password))
        .await
        .context("SCRAM-SHA-1 with correct credentials must succeed and the server-final signature must verify")?;
    let iterations = ok.iterations.unwrap_or(0);
    ctx.should(iterations >= 4096, format!("RFC 7677 / RFC 5802: iteration count SHOULD be at least 4096, got {iterations}"))?;
    Ok(())
});

conformance_test!(scram_sha256_login_verifies_server_signature, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    require_area!(ctx, area::SCRAM_SHA256, s.mechanisms().iter().any(|m| m == "SCRAM-SHA-256"));
    let a = ctx.account(0).clone();
    let ok = negotiate::authenticate(&mut s, &SaslRequest::new(Mechanism::ScramSha256, &a.localpart, &a.password)).await?;
    let iterations = ok.iterations.unwrap_or(0);
    ctx.should(iterations >= 4096, format!("RFC 7677 4: iteration count SHOULD be at least 4096, got {iterations}"))?;
    Ok(())
});

conformance_test!(plain_login_over_tls_succeeds_when_offered, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    if !s.mechanisms().iter().any(|m| m == "PLAIN") {
        eprintln!("SKIP {}: PLAIN is not offered", ctx.name);
        return Ok(());
    }
    let a = ctx.account(0).clone();
    negotiate::authenticate(&mut s, &SaslRequest::new(Mechanism::Plain, &a.localpart, &a.password)).await?;
    Ok(())
});

conformance_test!(wrong_password_fails_with_not_authorized, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    let cond = expect_sasl_failure(&mut s, &SaslRequest::new(mech, &a.localpart, "definitely-wrong")).await?;
    ensure!(cond == "not-authorized", "RFC 6120 6.5.10: bad credentials get <not-authorized/>, got <{cond}/>");
    Ok(())
});

conformance_test!(failed_authentication_can_be_retried, accounts = 1, |ctx| {
    should_level!(ctx);
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    expect_sasl_failure(&mut s, &SaslRequest::new(mech, &a.localpart, "wrong")).await?;
    negotiate::authenticate(&mut s, &SaslRequest::new(mech, &a.localpart, &a.password))
        .await
        .context("RFC 6120 6.4.5: the server SHOULD allow at least 2 attempts on the same stream")?;
    Ok(())
});

conformance_test!(repeated_failures_eventually_close_the_stream, accounts = 1, |ctx| {
    // RFC 6120 6.4.5: the retry limit itself is a SHOULD (2 to 5 retries),
    // but once the server gives up it MUST close with a stream error.
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    for attempt in 1..=7 {
        match negotiate::authenticate(&mut s, &SaslRequest::new(mech, &a.localpart, "wrong")).await {
            Err(Error::SaslFailure { .. }) => {}
            Err(Error::Stream(e)) => {
                return ctx.should(
                    ["policy-violation", "not-authorized"].contains(&e.condition.as_str()),
                    format!("RFC 6120 6.4.5: the stream error SHOULD be <policy-violation/>, got <{}/>", e.condition),
                );
            }
            Err(Error::ConnectionClosed | Error::StreamClosed) => {
                bail!("RFC 6120 6.4.5: after attempt {attempt} the server closed the stream without a stream error")
            }
            other => bail!("attempt {attempt}: unexpected outcome {other:?}"),
        }
    }
    ctx.should(false, "RFC 6120 6.4.5: the server SHOULD allow no more than 5 retries (6 attempts) before closing the stream")
});

conformance_test!(unknown_user_is_indistinguishable_from_wrong_password, accounts = 1, |ctx| {
    should_level!(ctx);
    let mut s1 = ctx.secured().await?;
    let mech = negotiate::default_mechanism(&s1.mechanisms()).context("no mechanism")?;
    let a = ctx.account(0).clone();
    let wrong_pw = expect_sasl_failure(&mut s1, &SaslRequest::new(mech, &a.localpart, "wrong")).await?;
    let mut s2 = ctx.secured().await?;
    let nobody = format!("nobody{}", xmpp_conformance::random_token(10));
    let no_user = expect_sasl_failure(&mut s2, &SaslRequest::new(mech, &nobody, "wrong")).await?;
    ctx.should(
        wrong_pw == no_user,
        format!("RFC 6120 13.8: failures must not reveal whether an account exists (<{wrong_pw}/> vs <{no_user}/>)"),
    )
});

conformance_test!(corrupted_scram_proof_is_rejected, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let mut req = SaslRequest::new(Mechanism::ScramSha1, &a.localpart, &a.password);
    req.corrupt_proof = true;
    let cond = expect_sasl_failure(&mut s, &req).await?;
    ensure!(cond == "not-authorized", "RFC 5802 / RFC 6120 6.5.10: a bad proof gets <not-authorized/>, got <{cond}/>");
    Ok(())
});

conformance_test!(unknown_mechanism_gets_invalid_mechanism, accounts = 0, |ctx| {
    let mut s = ctx.secured().await?;
    let reply = raw_reply(&mut s, &format!("<auth xmlns='{}' mechanism='X-NOT-A-MECH'>AAAA</auth>", ns::SASL)).await?;
    let cond = failure_condition(&reply)?;
    ensure!(cond == "invalid-mechanism", "RFC 6120 6.5.5: expected <invalid-mechanism/>, got <{cond}/>");
    Ok(())
});

conformance_test!(bad_base64_gets_incorrect_encoding, accounts = 0, |ctx| {
    let mut s = ctx.secured().await?;
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    let reply = raw_reply(&mut s, &format!("<auth xmlns='{}' mechanism='{}'>!!!not*base64!!!</auth>", ns::SASL, mech.name())).await?;
    let cond = failure_condition(&reply)?;
    ensure!(cond == "incorrect-encoding", "RFC 6120 6.4.2 / 6.5.2: undecodable base64 gets <incorrect-encoding/>, got <{cond}/>");
    Ok(())
});

conformance_test!(abort_gets_aborted, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let mut scram = sasl::Scram::new(sasl::Hash::Sha1, &a.localpart, &a.password, sasl::ChannelBinding::None)?;
    let first = scram.client_first();
    let challenge =
        raw_reply(&mut s, &format!("<auth xmlns='{}' mechanism='SCRAM-SHA-1'>{}</auth>", ns::SASL, sasl::b64(first.as_bytes()))).await?;
    ensure!(challenge.is("challenge", ns::SASL), "expected a SCRAM challenge, got {challenge}");
    let reply = raw_reply(&mut s, &format!("<abort xmlns='{}'/>", ns::SASL)).await?;
    let cond = failure_condition(&reply)?;
    ensure!(cond == "aborted", "RFC 6120 6.4.4: <abort/> gets <failure><aborted/></failure>, got <{cond}/>");
    Ok(())
});

conformance_test!(authzid_of_another_user_is_refused, accounts = 2, |ctx| {
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let victim = ctx.account(1).bare();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    let mut req = SaslRequest::new(mech, &a.localpart, &a.password);
    req.authzid = Some(&victim);
    match negotiate::authenticate(&mut s, &req).await {
        Err(Error::SaslFailure { condition, .. }) => {
            ensure!(
                condition == "invalid-authzid",
                "RFC 6120 6.3.8: an authzid the user may not assume MUST get <invalid-authzid/>, got <{condition}/>"
            );
            Ok(())
        }
        Err(e) => return Err(anyhow::Error::new(e).context("expected a SASL <failure/>")),
        Ok(_) => {
            negotiate::restart(&mut s).await?;
            let bound = negotiate::bind(&mut s, None).await?;
            let bound_bare = bound.split('/').next().unwrap_or_default().to_ascii_lowercase();
            ensure!(
                bound_bare != victim.to_ascii_lowercase(),
                "SECURITY: authenticating as {} with authzid {victim} produced a session for {bound}",
                a.bare()
            );
            bail!(
                "RFC 6120 6.3.8: an authzid the user may not assume MUST get <invalid-authzid/>; \
                 the server accepted it and bound {bound} (the session is the caller's own, so this is not an escalation)"
            );
        }
    }
});

conformance_test!(authzid_equal_to_own_jid_is_accepted, accounts = 1, |ctx| {
    // RFC 6120 6.3.8 says clients SHOULD NOT send such an authzid, but an
    // authzid naming the authenticated identity is not a privilege change.
    should_level!(ctx);
    let mut s = ctx.secured().await?;
    let a = ctx.account(0).clone();
    let own = a.bare();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    let mut req = SaslRequest::new(mech, &a.localpart, &a.password);
    req.authzid = Some(&own);
    negotiate::authenticate(&mut s, &req).await.context("an authzid equal to the user's own bare JID should be accepted")?;
    Ok(())
});

conformance_test!(features_after_sasl_offer_bind, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let before = s.header.as_ref().and_then(|h| h.id()).map(str::to_owned);
    let a = ctx.account(0).clone();
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    negotiate::authenticate(&mut s, &SaslRequest::new(mech, &a.localpart, &a.password)).await?;
    negotiate::restart(&mut s).await?;
    ensure!(s.feature("bind", ns::BIND).is_some(), "RFC 6120 7.3.1: after SASL the server MUST offer resource binding: {:?}", s.features);
    ensure!(s.feature("starttls", ns::TLS).is_none(), "STARTTLS offered after authentication: {:?}", s.features);
    let after = s.header.as_ref().and_then(|h| h.id()).map(str::to_owned);
    ensure!(before != after, "RFC 6120 4.3.3: new stream id required after SASL restart");
    Ok(())
});

conformance_test!(scram_plus_with_tls_exporter_succeeds, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let plus = s.mechanisms().iter().find_map(|m| Mechanism::from_name(m).filter(|m| m.is_plus()));
    let usable = plus.is_some() && s.tls_exporter().is_some();
    require_area!(ctx, area::SCRAM_PLUS, usable);
    let mech = plus.context("checked above")?;
    if let Some(cb) = s.feature("sasl-channel-binding", ns::SASL_CB) {
        let types: Vec<_> = cb.elements().filter_map(|e| e.get_attr("type")).collect();
        if !types.contains(&"tls-exporter") {
            eprintln!("SKIP {}: server advertises channel binding types {types:?}, not tls-exporter", ctx.name);
            return Ok(());
        }
    }
    let a = ctx.account(0).clone();
    negotiate::authenticate(&mut s, &SaslRequest::new(mech, &a.localpart, &a.password))
        .await
        .context("RFC 9266 tls-exporter channel binding")?;
    Ok(())
});

conformance_test!(scram_downgrade_flag_is_rejected_when_plus_is_offered, accounts = 1, |ctx| {
    let mut s = ctx.secured().await?;
    let offers_plus = s.mechanisms().iter().any(|m| m.ends_with("-PLUS"));
    require_area!(ctx, area::SCRAM_PLUS, offers_plus);
    let a = ctx.account(0).clone();
    let mech = if s.mechanisms().iter().any(|m| m == "SCRAM-SHA-256") { Mechanism::ScramSha256 } else { Mechanism::ScramSha1 };
    let mut req = SaslRequest::new(mech, &a.localpart, &a.password);
    req.claim_no_server_binding = true;
    expect_sasl_failure(&mut s, &req)
        .await
        .context("RFC 5802 6: gs2 flag 'y' while the server supports channel binding MUST fail (downgrade attack)")?;
    Ok(())
});
