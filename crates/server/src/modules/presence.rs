//! Presence (RFC 6121 §3–4): broadcasts, probes, directed presence, and the subscription state
//! machine that keeps both rosters in step.

use std::sync::Arc;

use async_trait::async_trait;
use quark_core::{ns, Element, Jid, StanzaError};

use super::roster::{self, Item};
use super::{Event, Module};
use crate::server::{Host, Server};
use crate::sessions::SessionHandle;

pub struct Presence;

#[async_trait]
impl Module for Presence {
    fn name(&self) -> &'static str {
        "presence"
    }
    fn snapshot_names(&self, _host: &Host) -> Vec<&'static str> {
        vec!["presence"]
    }
}

fn presence(from: &Jid, to: &Jid, kind: Option<&str>) -> Element {
    Element::new("presence", ns::CLIENT).attr_set("from", from.to_string()).attr_set("to", to.to_string()).attr_opt("type", kind)
}

fn log_db(e: crate::db::DbError) {
    tracing::warn!(error = %e, "presence: roster storage");
}

/// `<presence/>` without `to` from a client: its availability, broadcast to contacts.
pub async fn from_client_broadcast(srv: &Arc<Server>, host: &Arc<Host>, session: &Arc<SessionHandle>, mut el: Element) {
    for m in &srv.modules {
        m.presence_out(srv, session, &mut el).await;
    }
    let kind = el.attr("type").map(str::to_string);
    match kind.as_deref() {
        None => {}
        Some("unavailable") => return go_unavailable(srv, host, session, el).await,
        Some("error") => return,
        Some(_) => {
            if let Some(r) =
                quark_core::stanza::error_reply(&el, &StanzaError::bad_request().with_text("Subscription requests need a 'to'."))
            {
                session.send(r);
            }
            return;
        }
    }
    let priority = el.child_text("priority", ns::CLIENT).and_then(|p| p.trim().parse::<i32>().ok()).map_or(0, |p| p.clamp(-128, 127) as i8);
    el.remove_attr("to");
    let caps = el.get_child("c", ns::CAPS).and_then(|c| Some((c.attr("node")?.to_string(), c.attr("ver")?.to_string())));
    let (initial, flush_offline) = {
        let mut p = session.presence.lock();
        let initial = !p.available;
        p.available = true;
        p.priority = priority;
        p.last = Some(el.clone());
        p.caps = caps;
        // Offline messages go to the first presence with priority ≥ 0, whether that's the
        // initial one or a later one from a session that started out hidden.
        p.offline_owed |= initial;
        let flush = p.offline_owed && priority >= 0;
        if flush {
            p.offline_owed = false;
        }
        (initial, flush)
    };
    let me = &session.jid;
    let bare = me.to_bare();
    let user = me.node().unwrap_or_default();
    let items = roster::presence_items(srv, &host.domain, user, initial).await.unwrap_or_else(|e| {
        log_db(e);
        Vec::new()
    });

    // To contacts who see us, and to our own other devices.
    for it in items.iter().filter(|i| i.subscription.sends_to_contact()) {
        let mut p = el.clone();
        p.set_attr("to", it.contact.to_string());
        srv.route(p).await;
    }
    // Every available resource of the account, the sender included (RFC 6121 §4.2.2).
    for o in srv.sessions.available_of(&bare) {
        let mut p = el.clone();
        p.set_attr("to", o.jid.to_string());
        o.send(p);
    }

    if initial {
        // What contacts we follow are doing now. Local ones answer straight to this device;
        // other servers get a probe (from the bare JID, RFC 6121 §4.3). Handed over without the
        // router, so the block lists it would apply are checked here: neither side's may forbid it.
        for it in items.iter().filter(|i| i.subscription.receives_from_contact()) {
            if srv.host(it.contact.domain()).is_some() {
                for s in srv.sessions.available_of(&it.contact) {
                    if let Some(mut p) = s.last_presence() {
                        p.set_attr("to", me.to_string());
                        if super::blocking::allowed_between(srv, &s.jid, me, &p).await {
                            session.send(p);
                        }
                    }
                }
            } else {
                srv.route(presence(&bare, &it.contact, Some("probe"))).await;
            }
        }
        // Our own other devices' presence.
        for o in srv.sessions.available_of(&bare) {
            if o.id != session.id {
                if let Some(mut p) = o.last_presence() {
                    p.set_attr("to", me.to_string());
                    session.send(p);
                }
            }
        }
        // Requests that came in while we were away (RFC 6121 §3.1.3), unless we've blocked
        // the sender since.
        for it in items.iter().filter(|i| i.pending_in.is_some()) {
            if super::blocking::is_blocked(srv, &bare, &it.contact).await {
                continue;
            }
            // Addressed to the bare JID, as it was sent (RFC 6121 §8.5.2.1.2).
            let mut p = it
                .pending_in
                .as_deref()
                .and_then(|x| Element::parse(x).ok())
                .unwrap_or_else(|| presence(&it.contact, &bare, Some("subscribe")));
            p.set_attr("to", bare.to_string());
            session.send(p);
        }
    }
    if flush_offline {
        super::offline::flush(srv, host, session).await;
    }
    srv.emit(&Event::Available { jid: me.clone(), presence: el }).await;
}

async fn go_unavailable(srv: &Arc<Server>, host: &Arc<Host>, session: &Arc<SessionHandle>, mut el: Element) {
    // Directed presence recipients are owed this even if the client never went available.
    let directed = {
        let mut p = session.presence.lock();
        p.available = false;
        p.last = None;
        std::mem::take(&mut p.directed)
    };
    el.remove_attr("to");
    broadcast_unavailable(srv, host, session, el, directed).await;
}

async fn broadcast_unavailable(
    srv: &Arc<Server>,
    host: &Arc<Host>,
    session: &Arc<SessionHandle>,
    el: Element,
    directed: std::collections::HashSet<Jid>,
) {
    let me = &session.jid;
    let bare = me.to_bare();
    let items = roster::presence_items(srv, &host.domain, me.node().unwrap_or_default(), false).await.unwrap_or_default();
    let mut sent = std::collections::HashSet::new();
    for it in items.iter().filter(|i| i.subscription.sends_to_contact()) {
        let mut p = el.clone();
        p.set_attr("to", it.contact.to_string());
        sent.insert(it.contact.clone());
        srv.route(p).await;
    }
    for j in directed {
        if !sent.contains(&j) {
            let mut p = el.clone();
            p.set_attr("to", j.to_string());
            srv.route(p).await;
        }
    }
    for o in srv.sessions.available_of(&bare) {
        if o.id != session.id {
            let mut p = el.clone();
            p.set_attr("to", o.jid.to_string());
            o.send(p);
        }
    }
}

/// A session ended for good: if it was online, everyone who saw it learns it's gone.
pub async fn session_ended(srv: &Arc<Server>, host: &Arc<Host>, session: &Arc<SessionHandle>) {
    let (was, directed) = {
        let mut p = session.presence.lock();
        let was = p.available;
        p.available = false;
        (was, std::mem::take(&mut p.directed))
    };
    if was || !directed.is_empty() {
        let el = Element::new("presence", ns::CLIENT).attr_set("from", session.jid.to_string()).attr_set("type", "unavailable");
        broadcast_unavailable(srv, host, session, el, directed).await;
    }
}

/// Unavailable from each of our online devices to `contact` (after they lose the subscription).
pub async fn send_unavailable_to(srv: &Arc<Server>, me: &Jid, contact: &Jid) {
    for s in srv.sessions.available_of(&me.to_bare()) {
        srv.route(presence(&s.jid, contact, Some("unavailable"))).await;
    }
}

/// Presence with a `to` from a client: subscription management or directed presence.
pub async fn from_client_directed(srv: &Arc<Server>, host: &Arc<Host>, session: &Arc<SessionHandle>, to: &Jid, mut el: Element) {
    let me = session.jid.to_bare();
    let user = me.node().unwrap_or_default().to_string();
    let kind = el.attr("type").map(str::to_string);
    match kind.as_deref() {
        Some(k @ ("subscribe" | "subscribed" | "unsubscribe" | "unsubscribed")) => {
            let contact = to.to_bare();
            if contact == me {
                return;
            }
            // Subscription stanzas go out from the bare JID (RFC 6121 §3.1.2).
            el.set_attr("from", me.to_string());
            el.set_attr("to", contact.to_string());
            if let Err(e) = outbound_subscription(srv, host, &user, &contact, k, &el).await {
                log_db(e);
            }
        }
        Some("probe") => {}
        Some("error") => srv.route(el).await,
        None | Some("unavailable") => {
            {
                let mut p = session.presence.lock();
                if kind.is_none() {
                    p.directed.insert(to.clone());
                } else {
                    p.directed.remove(to);
                }
            }
            srv.route(el).await;
        }
        Some(_) => {
            if let Some(r) = quark_core::stanza::error_reply(&el, &StanzaError::bad_request()) {
                session.send(r);
            }
        }
    }
}

async fn outbound_subscription(
    srv: &Arc<Server>,
    host: &Arc<Host>,
    user: &str,
    contact: &Jid,
    kind: &str,
    el: &Element,
) -> Result<(), crate::db::DbError> {
    let me = Jid::bare_unchecked(user, &host.domain);
    // Each change reads and writes the item in one transaction: a request from the contact can
    // arrive at the same moment, and its pending state must not be overwritten (see roster::update).
    let c = contact.clone();
    let change = move |f: fn(&mut Item, bool) -> Outbound| {
        move |_: &rusqlite::Transaction<'_>, slot: &mut Option<Item>| {
            let existed = slot.is_some();
            let mut it = slot.clone().unwrap_or_else(|| Item::new(c));
            let out = f(&mut it, existed);
            match out {
                Outbound::Save => *slot = Some(it),
                Outbound::Delete => *slot = None,
                Outbound::Keep => {}
            }
            Ok(())
        }
    };
    match kind {
        "subscribe" => {
            // Already subscribed: passed on without asking again (RFC 6121 §3.1.2). The contact's
            // automatic "subscribed" then finds no pending ask and is dropped (§3.1.6); echoing
            // one here sent clients that acknowledge approvals into an endless loop.
            let up = roster::update(
                srv,
                &host.domain,
                user,
                contact,
                change(|it, _| {
                    if it.ask || it.subscription.receives_from_contact() {
                        return Outbound::Keep;
                    }
                    it.ask = true;
                    it.visible = true;
                    Outbound::Save
                }),
            )
            .await?;
            up.push(srv, host, user);
            srv.route(el.clone()).await;
        }
        "subscribed" => {
            let up = roster::update(
                srv,
                &host.domain,
                user,
                contact,
                change(|it, _| {
                    if it.pending_in.is_some() {
                        it.pending_in = None;
                        it.subscription = it.subscription.with_from(true);
                        it.visible = true;
                    } else if !it.subscription.sends_to_contact() && !it.approved {
                        // Pre-approval (RFC 6121 §3.4): accept their request when it comes.
                        it.approved = true;
                        it.visible = true;
                    } else {
                        return Outbound::Keep;
                    }
                    Outbound::Save
                }),
            )
            .await?;
            up.push(srv, host, user);
            let granted = up.before.as_ref().is_some_and(|b| b.pending_in.is_some());
            if granted {
                srv.route(el.clone()).await;
                // They see us now: send our current presence.
                send_presence_to(srv, &me, contact).await;
                srv.emit(&Event::SubscriptionApproved { user: me.clone(), contact: contact.clone() }).await;
            }
        }
        "unsubscribe" => {
            let up = roster::update(
                srv,
                &host.domain,
                user,
                contact,
                change(|it, existed| {
                    if !existed || !(it.subscription.receives_from_contact() || it.ask) {
                        return Outbound::Keep;
                    }
                    it.subscription = it.subscription.with_to(false);
                    it.ask = false;
                    Outbound::Save
                }),
            )
            .await?;
            up.push(srv, host, user);
            srv.route(el.clone()).await;
        }
        "unsubscribed" => {
            let up = roster::update(
                srv,
                &host.domain,
                user,
                contact,
                change(|it, existed| {
                    let had = it.subscription.sends_to_contact() || it.pending_in.is_some() || it.approved;
                    if !existed || !had {
                        return Outbound::Keep;
                    }
                    it.subscription = it.subscription.with_from(false);
                    it.pending_in = None;
                    it.approved = false;
                    if it.visible {
                        Outbound::Save
                    } else {
                        Outbound::Delete
                    }
                }),
            )
            .await?;
            up.push(srv, host, user);
            if up.before.as_ref().is_some_and(|b| b.subscription.sends_to_contact() || b.pending_in.is_some() || b.approved) {
                send_unavailable_to(srv, &me, contact).await;
                srv.emit(&Event::SubscriptionRevoked { user: me.clone(), contact: contact.clone() }).await;
            }
            srv.route(el.clone()).await;
        }
        _ => {}
    }
    Ok(())
}

/// What an outbound subscription change does to the stored item.
enum Outbound {
    Save,
    Delete,
    Keep,
}

/// Our current presence from each online device, to a contact who now sees it (RFC 6121 §3.1.5).
async fn send_presence_to(srv: &Arc<Server>, me: &Jid, contact: &Jid) {
    for s in srv.sessions.available_of(me) {
        if let Some(mut p) = s.last_presence() {
            p.set_attr("to", contact.to_string());
            srv.route(p).await;
        }
    }
}

/// Subscription requests kept per account until answered. Beyond this new ones are dropped
/// (people answer or ignore requests long before; a flood from one server stops here).
pub const MAX_PENDING: usize = 500;
/// Largest subscription request kept whole, in bytes of XML. Bigger ones keep only what a person
/// reads (anyone can ask, and what's asked sits on our disk until answered).
const MAX_STORED_REQUEST: usize = 4096;
/// Longest status text and nickname kept from a request too big to keep whole, in bytes.
const MAX_STORED_TEXT: usize = 1024;

/// What's stored of a subscription request to replay at sign-in: the complete stanza with its
/// id and extensions (RFC 6121 §3.1.3), without `to` (set on delivery) and archive ids claiming
/// to be ours (XEP-0359 §5). Over [`MAX_STORED_REQUEST`], only who asked and the status text and
/// nickname (XEP-0172), cut to size.
fn stored_request(el: &Element) -> Element {
    let mut p = el.clone();
    p.remove_attr("to");
    p.set_attr("type", "subscribe");
    let sender = el.attr("from").and_then(|f| Jid::parse(f).ok());
    p.remove_children(|c| {
        c.is("stanza-id", ns::SID)
            && !c.attr("by").and_then(|b| Jid::parse(b).ok()).zip(sender.as_ref()).is_some_and(|(b, s)| b.domain() == s.domain())
    });
    if p.to_xml().len() <= MAX_STORED_REQUEST {
        return p;
    }
    let mut p = Element::new("presence", ns::CLIENT).attr_opt("from", el.attr("from")).attr_set("type", "subscribe");
    for (name, child_ns) in [("status", ns::CLIENT), ("nick", ns::NICK)] {
        if let Some(t) = el.child_text(name, child_ns) {
            let mut end = t.len().min(MAX_STORED_TEXT);
            while !t.is_char_boundary(end) {
                end -= 1;
            }
            if end > 0 {
                p.append(Element::new(name, child_ns).text(&t[..end]));
            }
        }
    }
    p
}

/// Presence for a local account, from anyone.
pub async fn inbound(srv: &Arc<Server>, host: &Arc<Host>, from: &Jid, to: &Jid, el: Element) {
    let Some(user) = to.node() else { return };
    let kind = el.attr("type").map(str::to_string);
    match kind.as_deref() {
        Some(k @ ("subscribe" | "subscribed" | "unsubscribe" | "unsubscribed")) => {
            if let Err(e) = inbound_subscription(srv, host, user, &from.to_bare(), k, el).await {
                log_db(e);
            }
        }
        Some("probe") => answer_probe(srv, host, user, from).await,
        _ => {
            // Availability from a contact (or a room): to the device it names, or all devices,
            // with `to` as it was sent (RFC 6121 §8.5.2.1.2).
            if to.resource().is_some() {
                if let Some(s) = srv.sessions.get(to) {
                    s.send(el);
                }
            } else {
                for s in srv.sessions.available_of(to) {
                    s.send(el.clone());
                }
            }
        }
    }
}

/// Whether `who` may see the account's presence: the account itself, its own server, someone
/// it shares presence with (subscription "from" or "both", RFC 6121 §3), or someone one of its
/// devices sent directed presence to (a group chat it joined). Guards what the server answers
/// for the account, such as disco#info (XEP-0030 §8).
pub async fn may_see(srv: &Arc<Server>, host: &Host, user: &str, who: &Jid) -> bool {
    let me = Jid::bare_unchecked(user, &host.domain);
    if who.to_bare() == me || who.node().is_none() && who.resource().is_none() && who.domain() == host.domain {
        return true;
    }
    if matches!(roster::item(srv, &host.domain, user, who).await, Ok(Some(it)) if it.subscription.sends_to_contact()) {
        return true;
    }
    srv.sessions.of(&me).iter().any(|s| s.presence.lock().directed.iter().any(|d| d == who || d.to_bare() == who.to_bare()))
}

async fn answer_probe(srv: &Arc<Server>, host: &Arc<Host>, user: &str, from: &Jid) {
    let Ok(Some(it)) = roster::item(srv, &host.domain, user, &from.to_bare()).await else {
        return;
    };
    if !it.subscription.sends_to_contact() {
        return;
    }
    let me = Jid::bare_unchecked(user, &host.domain);
    let online = srv.sessions.available_of(&me);
    if online.is_empty() {
        let mut p = presence(&me, from, Some("unavailable"));
        if let Ok(Some(last)) = super::last::last_seen(srv, &host.domain, user).await {
            p.append(quark_core::stanza::delay(&me.to_string(), last));
        }
        srv.route(p).await;
        return;
    }
    for s in online {
        if let Some(mut p) = s.last_presence() {
            p.set_attr("to", from.to_string());
            srv.route(p).await;
        }
    }
}

async fn inbound_subscription(
    srv: &Arc<Server>,
    host: &Arc<Host>,
    user: &str,
    contact: &Jid,
    kind: &str,
    mut el: Element,
) -> Result<(), crate::db::DbError> {
    let me = Jid::bare_unchecked(user, &host.domain);
    el.set_attr("from", contact.to_string());
    // To every device, with `to` as it was sent (RFC 6121 §8.5.2.1.2).
    let deliver = |el: Element| {
        for s in srv.sessions.available_of(&me) {
            s.send(el.clone());
        }
    };
    // Every change is read and written in one transaction (see roster::update), and is stored
    // before the stanza reaches a device, so an answer sent right away finds it.
    match kind {
        "subscribe" => {
            let (h, u, c) = (host.domain.clone(), user.to_string(), contact.clone());
            let stored = stored_request(&el).to_xml();
            let up = roster::update(srv, &host.domain, user, contact, move |t, slot| {
                let mut it = slot.clone().unwrap_or_else(|| {
                    let mut i = Item::new(c);
                    i.visible = false;
                    i
                });
                if it.subscription.sends_to_contact() {
                    return Ok(Inbound::AlreadyApproved);
                }
                if it.approved {
                    it.approved = false;
                    it.subscription = it.subscription.with_from(true);
                    it.visible = true;
                    *slot = Some(it);
                    return Ok(Inbound::PreApproved);
                }
                // Anyone can ask, so what's kept for later is bounded: a few hundred requests per
                // account, each only the parts a person reads.
                if it.pending_in.is_none() && roster::count_pending_in(t, &h, &u)? >= MAX_PENDING {
                    return Ok(Inbound::Dropped);
                }
                it.pending_in = Some(stored);
                *slot = Some(it);
                Ok(Inbound::Pending)
            })
            .await?;
            match up.out {
                // Already approved: answer for the account (RFC 6121 §3.1.3 step 2).
                Inbound::AlreadyApproved => srv.route(presence(&me, contact, Some("subscribed"))).await,
                Inbound::PreApproved => {
                    up.push(srv, host, user);
                    srv.route(presence(&me, contact, Some("subscribed"))).await;
                    send_presence_to(srv, &me, contact).await;
                    srv.emit(&Event::SubscriptionApproved { user: me.clone(), contact: contact.clone() }).await;
                }
                Inbound::Dropped => tracing::debug!(%me, %contact, "dropping a subscription request: too many waiting"),
                // Kept for when they sign in, and shown now if they're online. Nothing a roster
                // shows changed, so there's no push.
                Inbound::Pending => deliver(el),
            }
        }
        "subscribed" => {
            let up = roster::update(srv, &host.domain, user, contact, |_, slot| {
                let Some(it) = slot.as_mut().filter(|it| it.ask) else { return Ok(false) };
                it.ask = false;
                it.subscription = it.subscription.with_to(true);
                Ok(true)
            })
            .await?;
            // The stanza goes out before the roster push, so clients can tell the contact's
            // answer from a change made on another device (RFC 6121 §3.1.6 and §3.2.3, step 1).
            if up.out {
                deliver(el);
                up.push(srv, host, user);
            }
        }
        "unsubscribe" => {
            let up = roster::update(srv, &host.domain, user, contact, |_, slot| {
                let Some(mut it) = slot.clone() else { return Ok(false) };
                if !it.subscription.sends_to_contact() && it.pending_in.is_none() {
                    return Ok(false);
                }
                it.subscription = it.subscription.with_from(false);
                it.pending_in = None;
                *slot = it.visible.then_some(it);
                Ok(true)
            })
            .await?;
            // Delivered before the roster push (RFC 6121 §3.3.3, step 1).
            if up.out {
                deliver(el);
                up.push(srv, host, user);
                send_unavailable_to(srv, &me, contact).await;
                srv.emit(&Event::SubscriptionRevoked { user: me.clone(), contact: contact.clone() }).await;
            }
        }
        "unsubscribed" => {
            let up = roster::update(srv, &host.domain, user, contact, |_, slot| {
                let Some(it) = slot.as_mut().filter(|it| it.subscription.receives_from_contact() || it.ask) else { return Ok(false) };
                it.subscription = it.subscription.with_to(false);
                it.ask = false;
                Ok(true)
            })
            .await?;
            // The stanza goes out before the roster push, so clients can tell the contact's
            // answer from a change made on another device (RFC 6121 §3.1.6 and §3.2.3, step 1).
            if up.out {
                deliver(el);
                up.push(srv, host, user);
            }
        }
        _ => {}
    }
    Ok(())
}

/// What an inbound subscription request did.
enum Inbound {
    AlreadyApproved,
    PreApproved,
    Dropped,
    Pending,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_requests_keep_the_whole_stanza() {
        let el = Element::new("presence", ns::CLIENT)
            .attr_set("from", "a@b")
            .attr_set("to", "c@d")
            .attr_set("id", "req1")
            .attr_set("type", "subscribe")
            .text_child("status", ns::CLIENT, "hi")
            .child(Element::new("x", "urn:example:ext").attr_set("k", "v"))
            .child(Element::new("stanza-id", ns::SID).attr_set("by", "d").attr_set("id", "forged"))
            .child(Element::new("stanza-id", ns::SID).attr_set("by", "b").attr_set("id", "theirs"));
        let p = stored_request(&el);
        assert_eq!(p.attr("id"), Some("req1"));
        assert_eq!(p.attr("from"), Some("a@b"));
        assert_eq!(p.attr("to"), None);
        assert_eq!(p.get_child("x", "urn:example:ext").and_then(|x| x.attr("k")), Some("v"));
        let ids: Vec<_> = p.children().filter(|c| c.is("stanza-id", ns::SID)).filter_map(|c| c.attr("id")).collect();
        assert_eq!(ids, ["theirs"]);
    }

    #[test]
    fn big_stored_requests_keep_only_what_people_read() {
        let long = "\u{e9}".repeat(MAX_STORED_TEXT);
        let el = Element::new("presence", ns::CLIENT)
            .attr_set("from", "a@b")
            .attr_set("to", "c@d")
            .attr_set("type", "subscribe")
            .text_child("status", ns::CLIENT, long.as_str())
            .text_child("nick", ns::NICK, "Al")
            .child(Element::new("junk", "urn:x").text("x".repeat(100_000)));
        let p = stored_request(&el);
        assert_eq!(p.attr("from"), Some("a@b"));
        assert_eq!(p.attr("to"), None);
        assert_eq!(p.child_text("nick", ns::NICK).as_deref(), Some("Al"));
        let status = p.child_text("status", ns::CLIENT).unwrap_or_default();
        assert_eq!(status.len(), MAX_STORED_TEXT);
        assert!(p.get_child("junk", "urn:x").is_none());
    }
}
