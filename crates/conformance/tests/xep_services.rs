//! Hosted services: XEP-0045 (Multi-User Chat), XEP-0363 (HTTP File
//! Upload) and XEP-0114 (Jabber Component Protocol).

use anyhow::{Context, bail, ensure};
use sha1::{Digest, Sha1};
use xmpp_conformance::xml::StreamEvent;
use xmpp_conformance::{Ctx, Element, Session, XmppStream, area, conformance_test, disco, ns, require_area, stanza};

fn status_codes(p: &Element) -> Vec<String> {
    p.find("x", ns::MUC_USER)
        .map(|x| x.find_all("status", ns::MUC_USER).filter_map(|s| s.get_attr("code").map(str::to_owned)).collect())
        .unwrap_or_default()
}

async fn muc_service(s: &mut Session) -> anyhow::Result<Option<String>> {
    disco::find_service(s, "conference", "text").await
}

/// Joins `room/nick` and returns the self-presence.
async fn join(s: &mut Session, room: &str, nick: &str) -> anyhow::Result<Element> {
    let occupant = format!("{room}/{nick}");
    s.send(&stanza::presence_to(&occupant, None).child(Element::new("x", ns::MUC))).await?;
    let me = s
        .recv_matching("self-presence", |e| {
            e.name() == "presence"
                && e.get_attr("from") == Some(occupant.as_str())
                && (status_codes(e).iter().any(|c| c == "110") || stanza::kind(e) == Some("error"))
        })
        .await
        .context("XEP-0045 7.2.3: the server MUST send self-presence with status 110")?;
    ensure!(stanza::kind(&me) != Some("error"), "joining {occupant} failed: {me}");
    Ok(me)
}

/// Creates an instant room (XEP-0045 10.1.2) owned by `s`.
async fn create_room(s: &mut Session, service: &str) -> anyhow::Result<String> {
    let room = format!("room{}@{service}", xmpp_conformance::random_token(8));
    let me = join(s, &room, "owner").await?;
    if status_codes(&me).iter().any(|c| c == "201") {
        let submit = stanza::iq_set(
            Some(&room),
            Element::new("query", ns::MUC_OWNER).child(Element::new("x", ns::DATA_FORMS).attr("type", "submit")),
        );
        s.iq_ok(submit).await.context("XEP-0045 10.1.2: accepting the default configuration")?;
    }
    Ok(room)
}

async fn muc_or_skip(ctx: &Ctx, s: &mut Session) -> anyhow::Result<Option<String>> {
    let service = muc_service(s).await?;
    if !ctx.area(area::MUC, service.is_some())? {
        return Ok(None);
    }
    Ok(service)
}

conformance_test!(xep0045_create_join_and_talk, accounts = 2, |ctx| {
    let mut owner = ctx.login(0).await?;
    let Some(service) = muc_or_skip(&ctx, &mut owner).await? else {
        return Ok(());
    };
    let room = format!("room{}@{service}", xmpp_conformance::random_token(8));
    let me = join(&mut owner, &room, "owner").await?;
    ensure!(status_codes(&me).iter().any(|c| c == "201"), "XEP-0045 10.1.1: a newly created room reports status 201: {me}");
    let item = me.find("x", ns::MUC_USER).and_then(|x| x.find("item", ns::MUC_USER)).context("self-presence needs an <item/>")?;
    ensure!(item.get_attr("affiliation") == Some("owner"), "XEP-0045 10.1.1: the creator is the owner: {me}");
    let submit =
        stanza::iq_set(Some(&room), Element::new("query", ns::MUC_OWNER).child(Element::new("x", ns::DATA_FORMS).attr("type", "submit")));
    owner.iq_ok(submit).await?;

    let mut guest = ctx.login(1).await?;
    join(&mut guest, &room, "guest").await?;
    let guest_occ = format!("{room}/guest");
    let owner_occ = format!("{room}/owner");
    ensure!(
        guest.queued().any(|e| e.name() == "presence" && e.get_attr("from") == Some(owner_occ.as_str())),
        "XEP-0045 7.2.3: existing occupants' presence MUST arrive before the joiner's own presence"
    );
    owner
        .recv_matching("guest joined", |e| e.name() == "presence" && e.get_attr("from") == Some(guest_occ.as_str()))
        .await
        .context("XEP-0045 7.2.3: existing occupants MUST see the new occupant")?;
    guest
        .recv_matching("existing occupant", |e| e.name() == "presence" && e.get_attr("from") == Some(owner_occ.as_str()))
        .await
        .context("XEP-0045 7.2.3: the joiner MUST get presence of existing occupants")?;

    guest.send(&stanza::message(&room, "groupchat", "hello room")).await?;
    for (who, s) in [("owner", &mut owner), ("guest (reflection)", &mut guest)] {
        let m = s
            .recv_matching("groupchat", |e| e.name() == "message" && stanza::body(e).as_deref() == Some("hello room"))
            .await
            .with_context(|| format!("XEP-0045 7.4: groupchat must reach {who}"))?;
        ensure!(m.get_attr("from") == Some(guest_occ.as_str()), "XEP-0045 7.4: from must be the sender's occupant JID: {m}");
        ensure!(stanza::kind(&m) == Some("groupchat"), "type must stay groupchat: {m}");
    }

    guest.send(&stanza::message(&owner_occ, "chat", "psst")).await?;
    let pm = owner
        .recv_matching("private message", |e| e.name() == "message" && stanza::body(e).as_deref() == Some("psst"))
        .await
        .context("XEP-0045 7.5: private messages are routed via the occupant JID")?;
    ensure!(pm.get_attr("from") == Some(guest_occ.as_str()), "private message must come from the occupant JID, not the real JID: {pm}");

    guest.send(&stanza::presence_to(&guest_occ, Some("unavailable"))).await?;
    let left = guest
        .recv_matching("own unavailable", |e| {
            e.name() == "presence" && e.get_attr("from") == Some(guest_occ.as_str()) && stanza::kind(e) == Some("unavailable")
        })
        .await
        .context("XEP-0045 7.14: leaving yields unavailable self-presence")?;
    ensure!(status_codes(&left).iter().any(|c| c == "110"), "XEP-0045 7.14: self unavailable presence carries status 110: {left}");
    Ok(())
});

conformance_test!(xep0045_nickname_conflict, accounts = 2, |ctx| {
    let mut owner = ctx.login(0).await?;
    let Some(service) = muc_or_skip(&ctx, &mut owner).await? else {
        return Ok(());
    };
    let room = create_room(&mut owner, &service).await?;
    let mut other = ctx.login(1).await?;
    let occupant = format!("{room}/owner");
    other.send(&stanza::presence_to(&occupant, None).child(Element::new("x", ns::MUC))).await?;
    let err = other
        .recv_matching("join error", |e| {
            e.name() == "presence" && e.get_attr("from") == Some(occupant.as_str()) && stanza::kind(e) == Some("error")
        })
        .await
        .context("XEP-0045 7.2.9: a taken nickname MUST be refused")?;
    stanza::expect_error(&err, "conflict").context("XEP-0045 7.2.9")?;
    Ok(())
});

conformance_test!(xep0045_join_without_nickname_is_rejected, accounts = 1, |ctx| {
    let mut s = ctx.login(0).await?;
    let Some(service) = muc_or_skip(&ctx, &mut s).await? else {
        return Ok(());
    };
    let room = format!("room{}@{service}", xmpp_conformance::random_token(8));
    s.send(&stanza::presence_to(&room, None).child(Element::new("x", ns::MUC))).await?;
    let err = s
        .recv_matching("error", |e| {
            e.name() == "presence" && e.get_attr("from").is_some_and(|f| f.starts_with(&room)) && stanza::kind(e) == Some("error")
        })
        .await
        .context("XEP-0045 7.2.1: joining without a nickname must fail")?;
    stanza::expect_error(&err, "jid-malformed").context("XEP-0045 7.2.1")?;
    Ok(())
});

conformance_test!(xep0045_subject_is_sent_on_join, accounts = 2, |ctx| {
    let mut owner = ctx.login(0).await?;
    let Some(service) = muc_or_skip(&ctx, &mut owner).await? else {
        return Ok(());
    };
    let room = create_room(&mut owner, &service).await?;
    let subject = Element::new("message", ns::CLIENT)
        .attr("to", room.as_str())
        .attr("type", "groupchat")
        .child(Element::new("subject", ns::CLIENT).text("Topic \u{e9}"));
    owner.send(&subject).await?;
    owner.recv_matching("subject reflection", |e| e.child_text("subject", ns::CLIENT).as_deref() == Some("Topic \u{e9}")).await?;
    let mut guest = ctx.login(1).await?;
    join(&mut guest, &room, "guest").await?;
    guest
        .recv_matching("subject on join", |e| {
            e.name() == "message" && e.child_text("subject", ns::CLIENT).as_deref() == Some("Topic \u{e9}")
        })
        .await
        .context("XEP-0045 7.2.15: the room MUST send the subject after occupant presences")?;
    Ok(())
});

async fn upload_service(s: &mut Session) -> anyhow::Result<Option<(String, Option<u64>)>> {
    let domain = s.cfg.domain.clone();
    let mut candidates = vec![domain.clone()];
    candidates.extend(disco::items(s, Some(&domain)).await?.into_iter().map(|i| i.jid));
    for jid in candidates {
        let Ok(info) = disco::info(s, Some(&jid), None).await else {
            continue;
        };
        if info.has_feature(ns::HTTP_UPLOAD) {
            let max = info.forms.iter().find_map(|f| {
                f.find_all("field", ns::DATA_FORMS)
                    .find(|fl| fl.get_attr("var") == Some("max-file-size"))
                    .and_then(|fl| fl.child_text("value", ns::DATA_FORMS))
                    .and_then(|v| v.trim().parse().ok())
            });
            return Ok(Some((jid, max)));
        }
    }
    Ok(None)
}

fn slot_request(name: &str, size: u64) -> Element {
    Element::new("request", ns::HTTP_UPLOAD).attr("filename", name).attr("size", size.to_string()).attr("content-type", "text/plain")
}

conformance_test!(xep0363_slot_request, accounts = 1, |ctx| {
    let mut s = ctx.login(0).await?;
    let svc = upload_service(&mut s).await?;
    require_area!(ctx, area::UPLOAD, svc.is_some());
    let (jid, _) = svc.context("checked")?;
    let resp = s.iq_ok(stanza::iq_get(Some(&jid), slot_request("conformance \u{e9}.txt", 1024))).await.context("XEP-0363 4")?;
    let slot = resp.find("slot", ns::HTTP_UPLOAD).context("XEP-0363 4: result MUST contain <slot/>")?;
    let put = slot.find("put", ns::HTTP_UPLOAD).and_then(|p| p.get_attr("url")).context("<put url=…/> missing")?;
    let get = slot.find("get", ns::HTTP_UPLOAD).and_then(|p| p.get_attr("url")).context("<get url=…/> missing")?;
    for url in [put, get] {
        ensure!(url.starts_with("https://"), "XEP-0363 4 / 13: slot URLs MUST be HTTPS: {url}");
    }
    for h in slot.find("put", ns::HTTP_UPLOAD).context("checked")?.find_all("header", ns::HTTP_UPLOAD) {
        let name = h.get_attr("name").unwrap_or_default();
        ensure!(
            ["Authorization", "Cookie", "Expires"].iter().any(|n| n.eq_ignore_ascii_case(name)),
            "XEP-0363 4: only Authorization, Cookie and Expires headers are allowed, got {name}"
        );
    }
    Ok(())
});

conformance_test!(xep0363_too_large_file_is_refused, accounts = 1, |ctx| {
    let mut s = ctx.login(0).await?;
    let svc = upload_service(&mut s).await?;
    require_area!(ctx, area::UPLOAD, svc.is_some());
    let (jid, max) = svc.context("checked")?;
    let Some(max) = max else {
        eprintln!("SKIP {}: upload service advertises no max-file-size", ctx.name);
        return Ok(());
    };
    let resp = s.iq(stanza::iq_get(Some(&jid), slot_request("huge.bin", max + 1))).await?;
    stanza::expect_error(&resp, "not-acceptable").context("XEP-0363 4.1: oversized files get <not-acceptable/>")?;
    ctx.should(
        resp.find("error", ns::CLIENT).and_then(|e| e.find("file-too-large", ns::HTTP_UPLOAD)).is_some(),
        format!("XEP-0363 4.1: the error SHOULD contain <file-too-large/>: {resp}"),
    )
});

/// A server accepts one connection per component name, so component tests
/// take turns.
static COMPONENT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn component_stream(ctx: &Ctx) -> anyhow::Result<Option<(XmppStream, String)>> {
    let Some(c) = ctx.cfg.component.clone() else {
        return Ok(None);
    };
    let mut s = XmppStream::connect_to(ctx.cfg.clone(), &c.host, c.port).await?;
    s.send_raw(format!("<stream:stream xmlns='{}' xmlns:stream='{}' to='{}'>", ns::COMPONENT_ACCEPT, ns::STREAM, c.name)).await?;
    let id = match s.next_event().await? {
        StreamEvent::Header(h) => h.id().context("XEP-0114 3: the stream header MUST carry an id")?.to_owned(),
        other => bail!("expected a stream header, got {other:?}"),
    };
    Ok(Some((s, id)))
}

fn handshake(id: &str, secret: &str) -> String {
    let digest = Sha1::digest(format!("{id}{secret}").as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("<handshake xmlns='{}'>{hex}</handshake>", ns::COMPONENT_ACCEPT)
}

conformance_test!(xep0114_component_handshake_and_routing, accounts = 1, |ctx| {
    let present = ctx.cfg.component.is_some();
    require_area!(ctx, area::COMPONENT, present);
    let c = ctx.cfg.component.clone().context("checked")?;
    let _turn = COMPONENT_LOCK.lock().await;
    let (mut comp, id) = component_stream(&ctx).await?.context("checked")?;
    comp.send_raw(handshake(&id, &c.secret)).await?;
    let ok = comp.next_element().await?;
    ensure!(ok.is("handshake", ns::COMPONENT_ACCEPT), "XEP-0114 3: correct secret gets an empty <handshake/>: {ok}");

    let mut user = ctx.login(0).await?;
    let target = format!("bot@{}", c.name);
    user.send(&stanza::message(&target, "chat", "to component")).await?;
    let got = loop {
        let el = comp.next_element().await?;
        if el.name() == "message" {
            break el;
        }
    };
    ensure!(got.get_attr("from") == Some(user.full().as_str()), "component must see the user's full JID: {got}");
    let reply = Element::new("message", ns::COMPONENT_ACCEPT)
        .attr("from", target.as_str())
        .attr("to", user.full())
        .attr("type", "chat")
        .child(Element::new("body", ns::COMPONENT_ACCEPT).text("from component"));
    comp.send_raw(reply.to_xml_in(ns::COMPONENT_ACCEPT)).await?;
    let back = user.recv_matching("component reply", |e| stanza::body(e).as_deref() == Some("from component")).await?;
    ensure!(back.get_attr("from") == Some(target.as_str()), "component-chosen 'from' within its domain must be kept: {back}");
    let _ = comp.close().await;
    Ok(())
});

conformance_test!(xep0114_wrong_secret_is_not_authorized, accounts = 0, |ctx| {
    require_area!(ctx, area::COMPONENT, ctx.cfg.component.is_some());
    let _turn = COMPONENT_LOCK.lock().await;
    let (mut comp, id) = component_stream(&ctx).await?.context("checked")?;
    comp.send_raw(handshake(&id, "not-the-secret")).await?;
    let report = comp.expect_stream_error().await?;
    ensure!(
        report.error.condition == "not-authorized",
        "XEP-0114 3: a bad handshake gets <not-authorized/>, got <{}/>",
        report.error.condition
    );
    Ok(())
});

conformance_test!(xep0114_component_cannot_spoof_other_domains, accounts = 1, |ctx| {
    require_area!(ctx, area::COMPONENT, ctx.cfg.component.is_some());
    let c = ctx.cfg.component.clone().context("checked")?;
    let _turn = COMPONENT_LOCK.lock().await;
    let (mut comp, id) = component_stream(&ctx).await?.context("checked")?;
    comp.send_raw(handshake(&id, &c.secret)).await?;
    comp.next_element().await?;
    let mut user = ctx.online(0, 0).await?;
    let forged = Element::new("message", ns::COMPONENT_ACCEPT)
        .attr("from", format!("admin@{}", ctx.cfg.domain))
        .attr("to", user.full())
        .child(Element::new("body", ns::COMPONENT_ACCEPT).text("forged by component"));
    comp.send_raw(forged.to_xml_in(ns::COMPONENT_ACCEPT)).await?;
    // A legitimate message sent right after acts as a barrier: once it
    // arrives, the forged one has been processed too. Closing the component
    // stream with <invalid-from/> is the other correct outcome.
    let marker = Element::new("message", ns::COMPONENT_ACCEPT)
        .attr("from", format!("bot@{}", c.name))
        .attr("to", user.full())
        .child(Element::new("body", ns::COMPONENT_ACCEPT).text("component marker"));
    comp.send_raw(marker.to_xml_in(ns::COMPONENT_ACCEPT)).await?;
    let forged_seen = |e: &Element| {
        stanza::body(e).as_deref() == Some("forged by component") && e.get_attr("from").is_some_and(|f| !f.ends_with(&c.name))
    };
    let deadline = tokio::time::Instant::now() + ctx.cfg.silence;
    let rejected = matches!(
        comp.next_element_until(deadline).await,
        Err(xmpp_conformance::Error::Stream(ref e)) if e.condition == "invalid-from"
    );
    let result = async {
        if rejected {
            user.barrier().await?;
            return user.expect_none("a forged message after the component was disconnected", forged_seen).await;
        }
        user.recv_matching("component marker", |e| stanza::body(e).as_deref() == Some("component marker")).await?;
        ensure!(!user.has_queued(forged_seen), "SECURITY / XEP-0114: a component delivered a message from a domain it does not own");
        Ok(())
    }
    .await;
    let _ = comp.close().await;
    result
});
