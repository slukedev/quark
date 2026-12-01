//! Small server services: XEP-0199 (ping), XEP-0092 (version), XEP-0054
//! (vcard-temp), XEP-0077 (registration), XEP-0215 (external services) and
//! XEP-0352 (client state indication).

use anyhow::{Context, ensure};
use xmpp_conformance::accounts::{self, Account};
use xmpp_conformance::negotiate::{self, SaslRequest};
use xmpp_conformance::session::message_with_body;
use xmpp_conformance::{Element, Error, area, conformance_test, disco, ns, require_area, stanza};

conformance_test!(xep0199_server_answers_ping, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let info = disco::info(&mut a, Some(&ctx.cfg.domain), None).await?;
    require_area!(ctx, area::PING, info.has_feature(ns::PING));
    let domain = ctx.cfg.domain.clone();
    let resp = a.iq_ok(stanza::iq_get(Some(&domain), Element::new("ping", ns::PING))).await.context("XEP-0199 4.2")?;
    ensure!(resp.elements().next().is_none(), "XEP-0199 4.2: a pong is an empty result: {resp}");
    ensure!(resp.get_attr("from") == Some(domain.as_str()), "pong must come from the server: {resp}");
    Ok(())
});

conformance_test!(xep0092_version_has_name_and_version, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let info = disco::info(&mut a, Some(&ctx.cfg.domain), None).await?;
    require_area!(ctx, area::VERSION, info.has_feature(ns::VERSION));
    let resp = a.iq_ok(stanza::iq_get(Some(&ctx.cfg.domain), stanza::query(ns::VERSION))).await?;
    let q = resp.find("query", ns::VERSION).context("no query")?;
    ensure!(q.child_text("name", ns::VERSION).is_some_and(|n| !n.is_empty()), "XEP-0092: <name/> is REQUIRED: {resp}");
    ensure!(q.child_text("version", ns::VERSION).is_some_and(|n| !n.is_empty()), "XEP-0092: <version/> is REQUIRED: {resp}");
    Ok(())
});

conformance_test!(xep0054_vcard_set_and_get, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let info = disco::info(&mut a, Some(&ctx.cfg.domain), None).await?;
    require_area!(ctx, area::VCARD, info.has_feature(ns::VCARD));
    let card = Element::new("vCard", ns::VCARD)
        .child(Element::new("FN", ns::VCARD).text("Conformance \u{e9}"))
        .child(Element::new("NICKNAME", ns::VCARD).text("tester"));
    a.iq_ok(stanza::iq_set(None, card)).await.context("XEP-0054 3.2: publishing own vCard")?;
    let own = a.iq_ok(stanza::iq_get(None, Element::new("vCard", ns::VCARD))).await?;
    let v = own.find("vCard", ns::VCARD).context("XEP-0054 3.1: result must contain <vCard/>")?;
    ensure!(v.child_text("FN", ns::VCARD).as_deref() == Some("Conformance \u{e9}"), "FN not stored: {own}");
    let mut b = ctx.login(1).await?;
    let other = b.iq_ok(stanza::iq_get(Some(&a.bare()), Element::new("vCard", ns::VCARD))).await.context("XEP-0054 3.3")?;
    let v = other.find("vCard", ns::VCARD).context("no vCard in result")?;
    ensure!(v.child_text("NICKNAME", ns::VCARD).as_deref() == Some("tester"), "another user's view differs: {other}");
    Ok(())
});

conformance_test!(xep0054_another_user_cannot_set_my_vcard, accounts = 2, |ctx| {
    let mut a = ctx.login(0).await?;
    let info = disco::info(&mut a, Some(&ctx.cfg.domain), None).await?;
    require_area!(ctx, area::VCARD, info.has_feature(ns::VCARD));
    let mut b = ctx.login(1).await?;
    let forged = Element::new("vCard", ns::VCARD).child(Element::new("FN", ns::VCARD).text("forged"));
    let resp = b.iq(stanza::iq_set(Some(&a.bare()), forged)).await?;
    ensure!(stanza::kind(&resp) == Some("error"), "SECURITY: setting another user's vCard succeeded: {resp}");
    let own = a.iq_ok(stanza::iq_get(None, Element::new("vCard", ns::VCARD))).await?;
    ensure!(
        own.find("vCard", ns::VCARD).and_then(|v| v.child_text("FN", ns::VCARD)).as_deref() != Some("forged"),
        "SECURITY: vCard was overwritten by another user"
    );
    Ok(())
});

async fn registration_offered(ctx: &xmpp_conformance::Ctx) -> anyhow::Result<bool> {
    let s = ctx.secured().await?;
    Ok(s.feature("register", ns::REGISTER_FEATURE).is_some() || ctx.cfg.provisioning.is_in_band())
}

conformance_test!(xep0077_registration_form_lists_fields, accounts = 0, |ctx| {
    require_area!(ctx, area::REGISTER, registration_offered(&ctx).await?);
    let mut s = ctx.secured().await?;
    let iq = Element::new("iq", ns::CLIENT).attr("type", "get").attr("id", "reg1").child(stanza::query(ns::REGISTER));
    s.send(&iq).await?;
    let resp = s.next_element().await?;
    stanza::expect_result(&resp).context("XEP-0077 3.1")?;
    let q = resp.find("query", ns::REGISTER).context("no query")?;
    let has_legacy = q.find("username", ns::REGISTER).is_some() && q.find("password", ns::REGISTER).is_some();
    let has_form = q.find("x", ns::DATA_FORMS).is_some();
    ensure!(has_legacy || has_form, "XEP-0077 3.1: the form must ask for username and password: {resp}");
    Ok(())
});

conformance_test!(xep0077_duplicate_username_gets_conflict, accounts = 1, |ctx| {
    require_area!(ctx, area::REGISTER, registration_offered(&ctx).await?);
    let mut taken = ctx.account(0).clone();
    taken.password = "another-password".into();
    let resp = accounts::register_in_band(ctx.cfg.clone(), &taken).await?;
    stanza::expect_error(&resp, "conflict").context("XEP-0077 3.1: registering an existing username gets <conflict/>")?;
    let mut s = ctx.secured().await?;
    let mech = negotiate::default_mechanism(&s.mechanisms()).context("no mechanism")?;
    let r = negotiate::authenticate(&mut s, &SaslRequest::new(mech, &taken.localpart, "another-password")).await;
    ensure!(matches!(r, Err(Error::SaslFailure { .. })), "SECURITY: re-registration changed the existing password");
    Ok(())
});

conformance_test!(xep0077_cancel_removes_the_account, accounts = 0, |ctx| {
    require_area!(ctx, area::REGISTER, registration_offered(&ctx).await?);
    let acct = Account::random(&ctx.cfg.domain);
    let created = accounts::register_in_band(ctx.cfg.clone(), &acct).await?;
    stanza::expect_result(&created).context("XEP-0077 3.1: registration")?;
    let mut s = xmpp_conformance::Session::login(ctx.cfg.clone(), &acct, &Default::default()).await?;
    let remove = stanza::iq_set(None, Element::new("query", ns::REGISTER).child(Element::new("remove", ns::REGISTER)));
    let _ = s.iq(remove).await;
    let mut fresh = ctx.secured().await?;
    let mech = negotiate::default_mechanism(&fresh.mechanisms()).context("no mechanism")?;
    let r = negotiate::authenticate(&mut fresh, &SaslRequest::new(mech, &acct.localpart, &acct.password)).await;
    ensure!(matches!(r, Err(Error::SaslFailure { .. })), "XEP-0077 3.2: the account must be gone after <remove/>: {r:?}");
    Ok(())
});

conformance_test!(xep0077_password_change, accounts = 1, |ctx| {
    require_area!(ctx, area::REGISTER, registration_offered(&ctx).await?);
    let a = ctx.account(0).clone();
    let mut s = ctx.login(0).await?;
    let new_password = xmpp_conformance::random_token(20);
    let change = stanza::iq_set(
        Some(&ctx.cfg.domain),
        Element::new("query", ns::REGISTER)
            .child(Element::new("username", ns::REGISTER).text(&a.localpart))
            .child(Element::new("password", ns::REGISTER).text(&new_password)),
    );
    s.iq_ok(change).await.context("XEP-0077 3.3: password change")?;
    let mut fresh = ctx.secured().await?;
    let mech = negotiate::default_mechanism(&fresh.mechanisms()).context("no mechanism")?;
    negotiate::authenticate(&mut fresh, &SaslRequest::new(mech, &a.localpart, &new_password))
        .await
        .context("login with the new password")?;
    // Put the original password back so cleanup can log in.
    let restore = stanza::iq_set(
        Some(&ctx.cfg.domain),
        Element::new("query", ns::REGISTER)
            .child(Element::new("username", ns::REGISTER).text(&a.localpart))
            .child(Element::new("password", ns::REGISTER).text(&a.password)),
    );
    let _ = s.iq(restore).await;
    Ok(())
});

conformance_test!(xep0077_cannot_register_while_authenticated_as_someone_else, accounts = 2, |ctx| {
    require_area!(ctx, area::REGISTER, registration_offered(&ctx).await?);
    let mut s = ctx.login(0).await?;
    let victim = ctx.account(1).clone();
    let change = stanza::iq_set(
        Some(&ctx.cfg.domain),
        Element::new("query", ns::REGISTER)
            .child(Element::new("username", ns::REGISTER).text(&victim.localpart))
            .child(Element::new("password", ns::REGISTER).text("hijacked")),
    );
    let resp = s.iq(change).await?;
    ensure!(stanza::kind(&resp) == Some("error"), "SECURITY: changed another user's password: {resp}");
    let mut fresh = ctx.secured().await?;
    let mech = negotiate::default_mechanism(&fresh.mechanisms()).context("no mechanism")?;
    let r = negotiate::authenticate(&mut fresh, &SaslRequest::new(mech, &victim.localpart, "hijacked")).await;
    ensure!(matches!(r, Err(Error::SaslFailure { .. })), "SECURITY: another user's password was changed");
    Ok(())
});

conformance_test!(xep0215_external_services_query, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let info = disco::info(&mut a, Some(&ctx.cfg.domain), None).await?;
    require_area!(ctx, area::EXTDISCO, info.has_feature(ns::EXTDISCO));
    let resp = a.iq_ok(stanza::iq_get(Some(&ctx.cfg.domain), Element::new("services", ns::EXTDISCO))).await?;
    let services = resp.find("services", ns::EXTDISCO).context("XEP-0215: result must contain <services/>")?;
    for svc in services.find_all("service", ns::EXTDISCO) {
        for attr in ["host", "type"] {
            ensure!(svc.get_attr(attr).is_some(), "XEP-0215: <service/> requires '{attr}': {svc}");
        }
    }
    Ok(())
});

conformance_test!(xep0352_csi_states_are_accepted, accounts = 2, |ctx| {
    let mut a = ctx.online(0, 0).await?;
    require_area!(ctx, area::CSI, a.stream.feature("csi", ns::CSI).is_some());
    a.send_raw(format!("<inactive xmlns='{}'/>", ns::CSI)).await?;
    let mut b = ctx.login(1).await?;
    b.send(&stanza::message(&a.full(), "chat", "while inactive")).await?;
    a.send_raw(format!("<active xmlns='{}'/>", ns::CSI)).await?;
    a.recv_matching("message after becoming active", message_with_body("while inactive"))
        .await
        .context("XEP-0352: important stanzas must be delivered no later than the switch to active")?;
    a.barrier().await?;
    Ok(())
});
