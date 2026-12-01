//! In-band registration (XEP-0077): sign-up modes, invites with `<preauth/>` (XEP-0401),
//! limits, and changing or deleting an account once signed in.

use crate::common;

use common::*;
use quark::settings::SignUp;
use quark_testkit::quark_core::{ns, Element};
use quark_testkit::{Options, TestServer};
use serde_json::json;

async fn invite(s: &TestServer, username: Option<&str>, role: &str, reusable: bool) -> String {
    let v = admin_ok(s, json!({ "cmd": "invite.create", "args": { "host": s.domain(), "username": username, "role": role, "days": 1, "reusable": reusable } })).await;
    v["token"].as_str().unwrap_or_default().to_string()
}

fn preauth(token: &str) -> Element {
    Element::new("preauth", ns::PARS).attr_set("token", token)
}

#[tokio::test]
async fn registration_is_offered_with_invites() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let c = unauthenticated(&s).await?;
    let f = c.features.clone().unwrap_or_else(|| Element::new("none", ""));
    for n in [ns::REGISTER_FEATURE, ns::INVITE, ns::IBR_TOKEN] {
        assert!(f.has_child("register", n), "no <register xmlns='{n}'/> in {f}");
    }
    Ok(())
}

#[tokio::test]
async fn sign_up_follows_the_setting() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    // Invite only (the default): no form without an invite, and a plain sign-up is refused.
    let mut c = unauthenticated(&s).await?;
    let r = c.iq_get(None, Element::new("query", ns::REGISTER)).await?;
    assert_eq!(condition(&r), "forbidden", "{r}");
    assert_eq!(r.get_child("error", ns::CLIENT).and_then(|e| e.attr("type")), Some("auth"));
    assert!(r.to_xml().contains("by invitation only"), "{r}");
    let r = c.iq_set(None, register_query("sam", "password-1")).await?;
    assert_eq!(condition(&r), "not-allowed");

    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    let r = c.iq_set(None, register_query("Sam", "password-1")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    assert!(can_sign_in(&s, "sam", "password-1").await);
    let r = c.iq_set(None, register_query("sam", "password-2")).await?;
    assert_eq!(condition(&r), "conflict");
    for (user, pw) in [("admin", "password-1"), ("bad name", "password-1"), ("kim", ""), ("kim", "a\tb"), ("", "password-1")] {
        let r = c.iq_set(None, register_query(user, pw)).await?;
        assert_eq!(condition(&r), "not-acceptable", "{user}/{pw}: {r}");
    }
    assert!(!s.srv.accounts.exists(s.domain(), "kim").await?);
    // No minimum length unless the setting asks for one.
    assert_eq!(c.iq_set(None, register_query("kim", "k")).await?.attr("type"), Some("result"));
    assert!(can_sign_in(&s, "kim", "k").await);
    s.set_settings(|st| st.min_password = quark::settings::MinPassword { on: true, length: 6 }).await?;
    let r = c.iq_set(None, register_query("lee", "short")).await?;
    assert_eq!(condition(&r), "not-acceptable", "{r}");
    assert!(r.to_xml().contains("at least 6 characters"), "{r}");
    assert_eq!(c.iq_set(None, register_query("lee", "longer")).await?.attr("type"), Some("result"));
    assert!(can_sign_in(&s, "kim", "k").await, "passwords already set keep working");

    s.set_settings(|st| st.sign_up = SignUp::Closed).await?;
    let r = c.iq_set(None, register_query("kim", "password-1")).await?;
    assert_eq!(condition(&r), "not-allowed");
    let r = c.iq_get(None, Element::new("query", ns::REGISTER)).await?;
    assert_eq!(condition(&r), "forbidden", "{r}");
    assert!(r.to_xml().contains("closed"), "{r}");
    Ok(())
}

fn form_field<'a>(form: &'a Element, var: &str) -> Option<&'a Element> {
    form.get_child("query", ns::REGISTER)?.get_child("x", ns::DATA_FORMS)?.children().find(|f| f.attr("var") == Some(var))
}

#[tokio::test]
async fn the_form_has_an_invite_field_kaidan_can_fill_in() -> anyhow::Result<()> {
    // Kaidan has no `<preauth/>` but shows (and submits) the data form's other fields.
    let s = TestServer::start().await?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    s.add_user("sam", "password-1").await?;
    let t = invite(&s, None, "admin", false).await;
    let mut c = unauthenticated(&s).await?;
    let form = c.iq_get(None, Element::new("query", ns::REGISTER)).await?;
    assert!(form_field(&form, "token").is_some(), "{form}");
    // Legacy fields stay, so Conversations still sees a plain username and password form.
    let q = form.get_child("query", ns::REGISTER).unwrap();
    assert!(q.has_child("username", ns::REGISTER) && q.has_child("password", ns::REGISTER), "{form}");
    let field = |var: &str, v: &str| Element::new("field", ns::DATA_FORMS).attr_set("var", var).text_child("value", ns::DATA_FORMS, v);
    let submit = |user: &str, token: &str| {
        Element::new("query", ns::REGISTER).child(
            Element::new("x", ns::DATA_FORMS)
                .attr_set("type", "submit")
                .child(field("FORM_TYPE", ns::REGISTER))
                .child(field("username", user))
                .child(field("password", "password-2"))
                .child(field("token", token)),
        )
    };
    assert_eq!(c.iq_set(None, submit("kim", &t)).await?.attr("type"), Some("result"));
    assert_eq!(s.srv.accounts.info(s.domain(), "kim").await?.map(|i| i.role), Some(quark::accounts::Role::Admin));
    // Left empty, it's an ordinary open sign-up.
    let mut c = unauthenticated(&s).await?;
    assert_eq!(c.iq_set(None, submit("lee", "")).await?.attr("type"), Some("result"));
    assert_eq!(s.srv.accounts.info(s.domain(), "lee").await?.map(|i| i.role), Some(quark::accounts::Role::Member));

    // Invite only: the form comes after `<preauth/>` (Conversations), or with the token in the
    // request, and then needs no invite field.
    s.set_settings(|st| st.sign_up = SignUp::Invite).await?;
    let t = invite(&s, None, "member", true).await;
    let mut c = unauthenticated(&s).await?;
    assert_eq!(c.iq_set(None, preauth(&t)).await?.attr("type"), Some("result"));
    let form = c.iq_get(None, Element::new("query", ns::REGISTER)).await?;
    assert_eq!(form.attr("type"), Some("result"), "{form}");
    assert!(form_field(&form, "username").is_some() && form_field(&form, "token").is_none(), "{form}");
    let mut c = unauthenticated(&s).await?;
    let form = c.iq_get(None, Element::new("query", ns::REGISTER).child(preauth(&t))).await?;
    assert_eq!(form.attr("type"), Some("result"), "{form}");
    assert_eq!(c.iq_set(None, register_query("max", "password-3")).await?.attr("type"), Some("result"));
    let mut c = unauthenticated(&s).await?;
    let r = c.iq_get(None, Element::new("query", ns::REGISTER).child(preauth("AAAAAAAAAAAAAAAAAAAAAAAA"))).await?;
    assert_eq!(condition(&r), "item-not-found", "{r}");
    Ok(())
}

#[tokio::test]
async fn sign_ups_per_address_are_limited() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { extra_config: "[limits]\nregistrations_per_hour = 2\n".into(), ..Default::default() }).await?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    let mut c = unauthenticated(&s).await?;
    for u in ["a1", "a2"] {
        assert_eq!(c.iq_set(None, register_query(u, "password-1")).await?.attr("type"), Some("result"));
    }
    let r = c.iq_set(None, register_query("a3", "password-1")).await?;
    assert_eq!(condition(&r), "policy-violation");
    // An invite isn't counted against the address.
    let t = invite(&s, None, "member", false).await;
    assert_eq!(c.iq_set(None, preauth(&t)).await?.attr("type"), Some("result"));
    assert_eq!(c.iq_set(None, register_query("a3", "password-1")).await?.attr("type"), Some("result"));
    Ok(())
}

#[tokio::test]
async fn invites_let_people_in_once() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.set_settings(|st| st.sign_up = SignUp::Closed).await?;
    let t = invite(&s, None, "admin", false).await;

    let mut c = unauthenticated(&s).await?;
    assert_eq!(condition(&c.iq_set(None, preauth("not-a-real-token-at-all")).await?), "item-not-found");
    assert_eq!(c.iq_set(None, preauth(&t)).await?.attr("type"), Some("result"));
    let form = c.iq_get(None, Element::new("query", ns::REGISTER)).await?;
    assert!(form.to_xml().contains("Choose a username"), "{form}");
    assert_eq!(c.iq_set(None, register_query("kim", "password-1")).await?.attr("type"), Some("result"));
    assert_eq!(s.srv.accounts.info(s.domain(), "kim").await?.map(|i| i.role), Some(quark::accounts::Role::Admin));

    // Used up, also when sent inside the registration itself.
    let mut c = unauthenticated(&s).await?;
    let r = c.iq_set(None, register_query("lee", "password-1").child(preauth(&t))).await?;
    assert_eq!(condition(&r), "item-not-found");

    // A reusable one, inside the query, works twice; a reserved name is still refused.
    let t = invite(&s, None, "member", true).await;
    for u in ["lee", "max"] {
        let mut c = unauthenticated(&s).await?;
        assert_eq!(c.iq_set(None, register_query(u, "password-1").child(preauth(&t))).await?.attr("type"), Some("result"));
    }
    let mut c = unauthenticated(&s).await?;
    assert_eq!(condition(&c.iq_set(None, register_query("root", "password-1").child(preauth(&t))).await?), "not-acceptable");
    Ok(())
}

#[tokio::test]
async fn named_and_reset_invites() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let t = invite(&s, Some("support"), "member", false).await;
    let mut c = unauthenticated(&s).await?;
    c.iq_set(None, preauth(&t)).await?;
    let form = c.iq_get(None, Element::new("query", ns::REGISTER)).await?;
    assert!(form.to_xml().contains("<username>support</username>"), "{form}");
    assert_eq!(condition(&c.iq_set(None, register_query("someone", "password-1")).await?), "not-allowed");
    // Named by the invite, so a reserved name is fine.
    assert_eq!(c.iq_set(None, register_query("support", "password-1")).await?.attr("type"), Some("result"));

    let mut old = s.login_as("support", "password-1", "phone").await?;
    let reset = admin_ok(
        &s,
        json!({ "cmd": "invite.create", "args": { "host": s.domain(), "username": "support", "role": "member", "days": 1, "reusable": false, "reset": true } }),
    )
    .await;
    let mut c = unauthenticated(&s).await?;
    c.iq_set(None, preauth(reset["token"].as_str().unwrap_or_default())).await?;
    assert_eq!(c.iq_set(None, register_query("support", "password-2")).await?.attr("type"), Some("result"));
    assert_eq!(stream_error(&mut old).await, "reset");
    assert!(can_sign_in(&s, "support", "password-2").await);
    assert!(!can_sign_in(&s, "support", "password-1").await);
    Ok(())
}

#[tokio::test]
async fn people_change_their_password_and_delete_their_account() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.add_user("sam", "password-1").await?;
    // Not the resource `can_sign_in` uses, which would take this session over.
    let mut sam = s.login_as("sam", "password-1", "phone").await?;
    let r = sam.iq_get(None, Element::new("query", ns::REGISTER)).await?;
    assert!(r.to_xml().contains("<registered/>") || r.to_xml().contains("registered"), "{r}");
    let other = register_query("kim", "password-2");
    assert_eq!(condition(&sam.iq_set(None, other).await?), "not-allowed");
    assert_eq!(condition(&sam.iq_set(None, register_query("sam", "")).await?), "not-acceptable");
    assert_eq!(sam.iq_set(None, register_query("sam", "s")).await?.attr("type"), Some("result"), "no minimum length by default");
    assert!(can_sign_in(&s, "sam", "s").await);
    s.set_settings(|st| st.min_password = quark::settings::MinPassword { on: true, length: 8 }).await?;
    assert_eq!(condition(&sam.iq_set(None, register_query("sam", "short")).await?), "not-acceptable");
    assert!(can_sign_in(&s, "sam", "s").await, "a refused change leaves the password as it was");
    assert_eq!(sam.iq_set(None, register_query("sam", "password-2")).await?.attr("type"), Some("result"));
    assert!(can_sign_in(&s, "sam", "password-2").await);

    let r = sam.iq_set(None, Element::new("query", ns::REGISTER).child(Element::new("remove", ns::REGISTER))).await?;
    assert_eq!(r.attr("type"), Some("result"));
    assert_eq!(stream_error(&mut sam).await, "not-authorized");
    assert!(!s.srv.accounts.exists(s.domain(), "sam").await?);

    // Not before signing in.
    let mut c = unauthenticated(&s).await?;
    let r = c.iq_set(None, Element::new("query", ns::REGISTER).child(Element::new("remove", ns::REGISTER))).await?;
    assert_eq!(condition(&r), "not-authorized");
    Ok(())
}

#[tokio::test]
async fn a_password_change_to_ones_own_full_jid_reaches_the_server() -> anyhow::Result<()> {
    // TigaseSwift (Beagle IM, Siskin) addresses it to its bound JID and matches the reply's `from`.
    let s = TestServer::start().await?;
    s.add_user("sam", "password-1").await?;
    let mut sam = s.login_as("sam", "password-1", "phone").await?;
    let full = sam.jid.clone().unwrap_or_default();
    let r = sam.iq_set(Some(&full), register_query("sam", "password-2")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    assert_eq!(r.attr("from"), Some(full.as_str()));
    assert!(can_sign_in(&s, "sam", "password-2").await);
    // To the bare JID too.
    let bare = format!("sam@{}", s.domain());
    assert_eq!(sam.iq_set(Some(&bare), register_query("sam", "password-3")).await?.attr("type"), Some("result"));
    assert!(can_sign_in(&s, "sam", "password-3").await);
    let r = sam.iq_set(Some(&full), Element::new("query", ns::REGISTER).child(Element::new("remove", ns::REGISTER))).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    assert_eq!(stream_error(&mut sam).await, "not-authorized");
    assert!(!s.srv.accounts.exists(s.domain(), "sam").await?);
    Ok(())
}

#[tokio::test]
async fn config_admin_names_are_never_signed_up_for() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let d = s.domain().to_string();
    s.change_config(|c| c.hosts[0].admins.push(format!("boss@{d}")))?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    let mut c = unauthenticated(&s).await?;
    assert_eq!(condition(&c.iq_set(None, register_query("boss", "password-1")).await?), "not-acceptable");
    // Not with an invite either, and no invite is made for that name.
    let t = invite(&s, None, "member", false).await;
    let r = c.iq_set(None, register_query("boss", "password-1").child(preauth(&t))).await?;
    assert_eq!(condition(&r), "not-acceptable");
    let code = admin_code(
        &s,
        json!({ "cmd": "invite.create", "args": { "host": d, "username": "boss", "role": "member", "days": 1, "reusable": false } }),
    )
    .await;
    assert!(!code.is_empty());
    assert!(!s.srv.accounts.exists(&d, "boss").await?);
    // The invite is still good for someone else.
    assert_eq!(c.iq_set(None, register_query("kim", "password-1").child(preauth(&t))).await?.attr("type"), Some("result"));
    Ok(())
}

#[tokio::test]
async fn failed_sign_ups_count_against_the_address() -> anyhow::Result<()> {
    // One account an hour, so four attempts.
    let s = TestServer::start_with(Options { extra_config: "[limits]\nregistrations_per_hour = 1\n".into(), ..Default::default() }).await?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    s.add_user("taken", "password-1").await?;
    let mut c = unauthenticated(&s).await?;
    for _ in 0..4 {
        assert_eq!(condition(&c.iq_set(None, register_query("taken", "password-1")).await?), "conflict");
    }
    assert_eq!(condition(&c.iq_set(None, register_query("free", "password-1")).await?), "policy-violation");
    Ok(())
}

#[tokio::test]
async fn sign_ups_from_trusted_networks_count_per_username() -> anyhow::Result<()> {
    // Every user of a Movim instance signs up from its address.
    let extra = "[limits]\nregistrations_per_hour = 1\ntrusted_networks = [\"127.0.0.0/8\"]\n";
    let s = TestServer::start_with(Options { extra_config: extra.into(), ..Default::default() }).await?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    s.add_user("taken", "password-1").await?;
    let mut c = unauthenticated(&s).await?;
    for u in ["m1", "m2", "m3"] {
        assert_eq!(c.iq_set(None, register_query(u, "password-1")).await?.attr("type"), Some("result"), "{u}");
    }
    // One name tried over and over still runs out of attempts.
    for _ in 0..4 {
        assert_eq!(condition(&c.iq_set(None, register_query("taken", "password-1")).await?), "conflict");
    }
    assert_eq!(condition(&c.iq_set(None, register_query("taken", "password-1")).await?), "policy-violation");
    assert_eq!(c.iq_set(None, register_query("m4", "password-1")).await?.attr("type"), Some("result"));
    Ok(())
}

#[tokio::test]
async fn trusted_addresses_still_have_a_cap_across_usernames() -> anyhow::Result<()> {
    // Each name has its own allowance, but a script making bot1, bot2, bot3... runs into the
    // address's cap: 20 times `registrations_per_hour`.
    let extra = "[limits]\nregistrations_per_hour = 1\ntrusted_networks = [\"127.0.0.0/8\"]\n";
    let s = TestServer::start_with(Options { extra_config: extra.into(), ..Default::default() }).await?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    let mut c = unauthenticated(&s).await?;
    for i in 0..20 {
        let u = format!("bot{i}");
        assert_eq!(c.iq_set(None, register_query(&u, "password-1")).await?.attr("type"), Some("result"), "{u}");
    }
    assert_eq!(condition(&c.iq_set(None, register_query("bot20", "password-1")).await?), "policy-violation");
    // An admin's invite still works.
    let t = invite(&s, None, "member", false).await;
    assert_eq!(c.iq_set(None, preauth(&t)).await?.attr("type"), Some("result"));
    assert_eq!(c.iq_set(None, register_query("bot20", "password-1")).await?.attr("type"), Some("result"));
    Ok(())
}

#[tokio::test]
async fn parallel_sign_ups_cant_beat_the_limit() -> anyhow::Result<()> {
    let s = TestServer::start_with(Options { extra_config: "[limits]\nregistrations_per_hour = 1\n".into(), ..Default::default() }).await?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    let mut clients = Vec::new();
    for _ in 0..6 {
        clients.push(unauthenticated(&s).await?);
    }
    let tries = clients.into_iter().enumerate().map(|(i, mut c)| async move {
        c.iq_set(None, register_query(&format!("p{i}"), "password-1")).await.map(|r| r.attr("type") == Some("result"))
    });
    let made = futures_util::future::join_all(tries).await.into_iter().filter(|r| matches!(r, Ok(true))).count();
    assert_eq!(made, 1);
    Ok(())
}

#[tokio::test]
async fn good_tokens_dont_use_up_tries() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    let t = invite(&s, None, "member", false).await;
    let mut c = unauthenticated(&s).await?;
    for _ in 0..8 {
        assert_eq!(c.iq_set(None, preauth(&t)).await?.attr("type"), Some("result"));
    }
    // Failed registrations carrying the token in the query don't count either.
    for _ in 0..8 {
        assert_eq!(condition(&c.iq_set(None, register_query("kim", "").child(preauth(&t))).await?), "not-acceptable");
    }
    assert_eq!(c.iq_set(None, register_query("kim", "password-1").child(preauth(&t))).await?.attr("type"), Some("result"));

    // Wrong ones do.
    let mut c = unauthenticated(&s).await?;
    for _ in 0..5 {
        assert_eq!(condition(&c.iq_set(None, preauth("AAAAAAAAAAAAAAAAAAAAAAAA")).await?), "item-not-found");
    }
    let t = invite(&s, None, "member", false).await;
    assert_eq!(condition(&c.iq_set(None, preauth(&t)).await?), "policy-violation");
    Ok(())
}

#[tokio::test]
async fn empty_legacy_fields_dont_hide_the_form() -> anyhow::Result<()> {
    let s = TestServer::start().await?;
    s.set_settings(|st| st.sign_up = SignUp::Open).await?;
    let mut c = unauthenticated(&s).await?;
    let field = |var: &str, v: &str| Element::new("field", ns::DATA_FORMS).attr_set("var", var).text_child("value", ns::DATA_FORMS, v);
    let x = Element::new("x", ns::DATA_FORMS)
        .attr_set("type", "submit")
        .child(field("FORM_TYPE", ns::REGISTER))
        .child(field("username", "kim"))
        .child(field("password", "password-1"));
    let q = Element::new("query", ns::REGISTER)
        .child(Element::new("username", ns::REGISTER))
        .child(Element::new("password", ns::REGISTER))
        .child(x);
    assert_eq!(c.iq_set(None, q).await?.attr("type"), Some("result"));
    assert!(can_sign_in(&s, "kim", "password-1").await);
    Ok(())
}
