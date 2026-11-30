//! Personal Eventing (XEP-0163) end to end: publishing, notifications filtered by caps, access
//! models, publish-options, item limits, last items on coming online, and the conversions to
//! vCard avatars and legacy bookmarks.

use crate::common;

use std::time::Duration;

use base64::Engine;
use common::admin_ok;
use quark_testkit::quark_core::{ns, Element};
use quark_testkit::{caps_ver, presence, Client, Options, TestServer, DOMAIN};
use serde_json::json;

const PW: &str = "password-1";
const NICK: &str = "http://jabber.org/protocol/nick";
const NICK_NOTIFY: &str = "http://jabber.org/protocol/nick+notify";
const DEVICES: &str = "eu.siacs.conversations.axolotl.devicelist";
const DEVICES_NOTIFY: &str = "eu.siacs.conversations.axolotl.devicelist+notify";
const BOOKMARKS: &str = "urn:xmpp:bookmarks:1";
const BOOKMARKS_NOTIFY: &str = "urn:xmpp:bookmarks:1+notify";
const AVATAR_DATA: &str = "urn:xmpp:avatar:data";
const AVATAR_META: &str = "urn:xmpp:avatar:metadata";
const SETTLE: Duration = Duration::from_millis(400);
const QUIET: Duration = Duration::from_millis(400);

async fn server(users: &[&str]) -> anyhow::Result<TestServer> {
    let s = TestServer::start().await?;
    for u in users {
        s.add_user(u, PW).await?;
    }
    Ok(s)
}

fn jid(user: &str) -> String {
    format!("{user}@{DOMAIN}")
}

/// Signs in, fetches the roster and goes online advertising `features`, answering the server's
/// caps query.
async fn online(s: &TestServer, user: &str, resource: &str, features: &[&str]) -> anyhow::Result<Client> {
    let mut c = s.login_as(user, PW, resource).await?;
    c.iq_get(None, Element::new("query", ns::ROSTER)).await?;
    let caps = c.caps(features);
    c.send(&presence(None, None).child(caps)).await?;
    c.pump(SETTLE).await?;
    Ok(c)
}

fn pubsub(op: Element) -> Element {
    Element::new("pubsub", ns::PUBSUB).child(op)
}

fn publish(node: &str, id: Option<&str>, payload: Element) -> Element {
    pubsub(
        Element::new("publish", ns::PUBSUB)
            .attr_set("node", node)
            .child(Element::new("item", ns::PUBSUB).attr_opt("id", id).child(payload)),
    )
}

fn form(form_type: &str, fields: &[(&str, &str)]) -> Element {
    let mut x = Element::new("x", ns::DATA_FORMS).attr_set("type", "submit");
    let field = |var: &str, v: &str| {
        Element::new("field", ns::DATA_FORMS).attr_set("var", var).child(Element::new("value", ns::DATA_FORMS).text(v.to_string()))
    };
    x.append(field("FORM_TYPE", form_type).attr_set("type", "hidden"));
    for (k, v) in fields {
        x.append(field(k, v));
    }
    x
}

fn with_options(mut ps: Element, fields: &[(&str, &str)]) -> Element {
    ps.append(Element::new("publish-options", ns::PUBSUB).child(form("http://jabber.org/protocol/pubsub#publish-options", fields)));
    ps
}

fn items(node: &str) -> Element {
    pubsub(Element::new("items", ns::PUBSUB).attr_set("node", node))
}

fn nick(n: &str) -> Element {
    Element::new("nick", NICK).text(n)
}

fn devices(ids: &[u32]) -> Element {
    let mut l = Element::new("list", "eu.siacs.conversations.axolotl");
    for i in ids {
        l.append(Element::new("device", "eu.siacs.conversations.axolotl").attr_set("id", i.to_string()));
    }
    l
}

/// The `<items/>` of a PEP notification about `node`.
fn event_items<'a>(m: &'a Element, node: &str) -> Option<&'a Element> {
    if m.name() != "message" {
        return None;
    }
    m.get_child("event", ns::PUBSUB_EVENT)?.get_child("items", ns::PUBSUB_EVENT).filter(|i| i.attr("node") == Some(node))
}

fn is_event(node: &str) -> impl Fn(&Element) -> bool + '_ {
    move |m| event_items(m, node).is_some()
}

/// Fails if a PEP notification arrives soon; anything else (presence) is fine.
async fn no_events(c: &mut Client) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + QUIET;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match c.recv_within(left).await? {
            None => return Ok(()),
            Some(e) if e.has_child("event", ns::PUBSUB_EVENT) => anyhow::bail!("expected no notification, got {e}"),
            Some(_) if left.is_zero() => return Ok(()),
            Some(_) => {}
        }
    }
}

/// The result's `<items/>`, or a failure naming the error.
fn result_items(r: &Element) -> anyhow::Result<Vec<Element>> {
    anyhow::ensure!(r.attr("type") == Some("result"), "expected a result, got {r}");
    let items = r
        .get_child("pubsub", ns::PUBSUB)
        .and_then(|p| p.get_child("items", ns::PUBSUB))
        .ok_or_else(|| anyhow::anyhow!("no items in {r}"))?;
    Ok(items.children().cloned().collect())
}

fn ids(items: &[Element]) -> Vec<&str> {
    items.iter().filter_map(|i| i.attr("id")).collect()
}

/// (condition, pubsub application condition) of an error reply.
fn error_of(r: &Element) -> (String, String) {
    let e = r.get_child("error", ns::CLIENT);
    let cond = e.and_then(|e| e.children().find(|c| c.ns() == ns::STANZAS && c.name() != "text")).map(|c| c.name().to_string());
    let app = e.and_then(|e| e.child_ns(ns::PUBSUB_ERRORS)).map(|c| c.name().to_string());
    (cond.unwrap_or_default(), app.unwrap_or_default())
}

fn has_identity(q: &Element, category: &str, kind: &str) -> bool {
    q.children().any(|c| c.name() == "identity" && c.attr("category") == Some(category) && c.attr("type") == Some(kind))
}

/// The account is the pubsub service (XEP-0163 §3). The domain keeps only the pubsub/pep
/// identity older clients look for there; it used to list the pubsub features too, which made
/// clients (Smack) take it for a pubsub service (XEP-0060 §5.1) whose nodes were the sender's.
#[tokio::test]
async fn accounts_advertise_pep_and_the_domain_is_no_pubsub_service() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = s.login("alice", PW).await?;
    let r = alice.iq_get(Some(&jid("alice")), Element::new("query", ns::DISCO_INFO)).await?;
    let q = r.get_child("query", ns::DISCO_INFO).expect("disco#info result");
    assert!(has_identity(q, "pubsub", "pep"), "{q}");
    let features: Vec<&str> = q.children().filter_map(|c| c.attr("var")).collect();
    assert!(features.contains(&ns::PUBSUB));
    for f in ["publish-options", "auto-create", "config-node-max", "last-published", "multi-items", "item-ids", "access-whitelist"] {
        assert!(features.contains(&format!("http://jabber.org/protocol/pubsub#{f}").as_str()), "{f} missing");
    }
    assert!(features.contains(&"urn:xmpp:bookmarks:1#compat"));

    let r = alice.iq_get(Some(DOMAIN), Element::new("query", ns::DISCO_INFO)).await?;
    let q = r.get_child("query", ns::DISCO_INFO).expect("disco#info result");
    assert!(has_identity(q, "pubsub", "pep"), "{q}");
    assert!(!has_identity(q, "pubsub", "service"), "{q}");
    let features: Vec<&str> = q.children().filter_map(|c| c.attr("var")).collect();
    assert!(!features.iter().any(|f| f.starts_with(ns::PUBSUB)), "{q}");
    assert!(features.contains(&"urn:xmpp:pep-vcard-conversion:0"));

    // Pubsub requests to the domain don't reach anyone's PEP.
    let create = pubsub(Element::new("create", ns::PUBSUB).attr_set("node", "shared-node"));
    assert_eq!(error_of(&alice.iq_set(Some(DOMAIN), create).await?).0, "service-unavailable");
    assert_eq!(error_of(&alice.iq_set(Some(DOMAIN), publish(NICK, None, nick("A"))).await?).0, "service-unavailable");
    let owner = Element::new("pubsub", ns::PUBSUB_OWNER).child(Element::new("default", ns::PUBSUB_OWNER));
    assert_eq!(error_of(&alice.iq_get(Some(DOMAIN), owner).await?).0, "service-unavailable");
    assert_eq!(error_of(&alice.iq_get(None, items("shared-node")).await?).0, "item-not-found");
    assert_eq!(error_of(&alice.iq_get(None, items(NICK)).await?).0, "item-not-found");
    // Without `to` it's still her own.
    let create = pubsub(Element::new("create", ns::PUBSUB).attr_set("node", "mine"));
    assert_eq!(alice.iq_set(None, create).await?.attr("type"), Some("result"));
    Ok(())
}

/// disco#info and disco#items on a PEP node describe the node (XEP-0060 §5.3-§5.5), not the
/// account, and a node that doesn't exist or can't be seen is item-not-found (XEP-0030 §3.1).
/// Smack fetches OMEMO and OpenPGP nodes only after this says pubsub/leaf.
#[tokio::test]
async fn disco_on_a_pep_node_describes_the_node() -> anyhow::Result<()> {
    let s = server(&["alice", "bob", "eve"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;
    alice.iq_set(None, publish(DEVICES, Some("current"), devices(&[1]))).await?;
    let mut bob = online(&s, "bob", "pc", &[]).await?;
    let mut eve = online(&s, "eve", "pc", &[]).await?;
    let info = |node: &str| Element::new("query", ns::DISCO_INFO).attr_set("node", node);
    let disco_items = |node: &str| Element::new("query", ns::DISCO_ITEMS).attr_set("node", node);
    let names = |r: &Element| -> Vec<String> {
        r.get_child("query", ns::DISCO_ITEMS)
            .map(|q| q.children().filter_map(|i| i.attr("name").map(String::from)).collect())
            .unwrap_or_default()
    };

    for (c, node) in [(&mut alice, NICK), (&mut bob, NICK), (&mut eve, DEVICES)] {
        let r = c.iq_get(Some(&jid("alice")), info(node)).await?;
        let q = r.get_child("query", ns::DISCO_INFO).unwrap_or_else(|| panic!("no info on {node}: {r}"));
        assert_eq!(q.attr("node"), Some(node));
        assert!(has_identity(q, "pubsub", "leaf"), "{q}");
        assert!(!has_identity(q, "account", "registered") && !has_identity(q, "pubsub", "pep"), "{q}");
        assert!(q.children().any(|f| f.name() == "feature" && f.attr("var") == Some(ns::PUBSUB)), "{q}");
        let form = q.get_child("x", ns::DATA_FORMS).expect("meta-data form");
        let field = |var: &str| form.children().find(|f| f.attr("var") == Some(var)).and_then(|f| f.child_text("value", ns::DATA_FORMS));
        assert_eq!(field("FORM_TYPE").as_deref(), Some("http://jabber.org/protocol/pubsub#meta-data"));
        assert_eq!(field("pubsub#owner"), Some(jid("alice")));

        let r = c.iq_get(Some(&jid("alice")), disco_items(node)).await?;
        assert_eq!(r.get_child("query", ns::DISCO_ITEMS).and_then(|q| q.attr("node")), Some(node), "{r}");
        assert_eq!(names(&r), ["current"]);
    }
    assert_eq!(names(&alice.iq_get(Some(&jid("alice")), disco_items(DEVICES)).await?), ["current"]);

    // No such node, or one the asker may not see (presence access, no subscription). Someone
    // who can't see alice's presence learns nothing at all (XEP-0030 §8).
    for (c, node, cond) in [
        (&mut alice, "no-such-node", "item-not-found"),
        (&mut bob, "no-such-node", "item-not-found"),
        (&mut eve, NICK, "service-unavailable"),
    ] {
        assert_eq!(error_of(&c.iq_get(Some(&jid("alice")), info(node)).await?).0, cond, "info {node}");
        assert_eq!(error_of(&c.iq_get(Some(&jid("alice")), disco_items(node)).await?).0, cond, "items {node}");
    }

    // Without a node it's still the account.
    let r = bob.iq_get(Some(&jid("alice")), Element::new("query", ns::DISCO_INFO)).await?;
    let q = r.get_child("query", ns::DISCO_INFO).expect("disco#info result");
    assert!(has_identity(q, "account", "registered") && q.attr("node").is_none(), "{q}");
    Ok(())
}

#[tokio::test]
async fn notifications_follow_notify_caps_and_presence_subscriptions() -> anyhow::Result<()> {
    let s = server(&["alice", "bob", "carol", "dave"]).await?;
    s.make_contacts("alice", "bob").await?;
    s.make_contacts("alice", "carol").await?;
    // Dave sees nothing of Alice: she follows him, not the other way round.
    s.roster_set("alice", &jid("dave"), "to").await?;
    s.roster_set("dave", &jid("alice"), "from").await?;
    let mut alice = online(&s, "alice", "phone", &[NICK_NOTIFY]).await?;
    let mut alice2 = online(&s, "alice", "laptop", &[]).await?;
    let mut bob = online(&s, "bob", "pc", &[NICK_NOTIFY]).await?;
    let mut carol = online(&s, "carol", "pc", &[]).await?;
    let mut dave = online(&s, "dave", "pc", &[NICK_NOTIFY]).await?;

    let r = alice.iq_set(None, publish(NICK, None, nick("Alice"))).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let id = r
        .get_child("pubsub", ns::PUBSUB)
        .and_then(|p| p.get_child("publish", ns::PUBSUB))
        .and_then(|p| p.first_child())
        .and_then(|i| i.attr("id"));
    assert!(id.is_some_and(|i| !i.is_empty()), "the server picks an id: {r}");

    let m = bob.expect(is_event(NICK)).await?;
    assert_eq!(m.attr("from"), Some(jid("alice").as_str()));
    assert_eq!(m.attr("type"), Some("headline"));
    let item = event_items(&m, NICK).and_then(|i| i.first_child()).expect("item");
    assert_eq!(item.child_text("nick", NICK).as_deref(), Some("Alice"));
    // The owner's own device asked for it too.
    alice.expect(is_event(NICK)).await?;

    no_events(&mut carol).await?;
    no_events(&mut dave).await?;
    no_events(&mut alice2).await?;
    Ok(())
}

#[tokio::test]
async fn caps_are_looked_up_once_per_ver() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    let a = online(&s, "alice", "one", &[NICK_NOTIFY]).await?;
    let b = online(&s, "bob", "one", &[NICK_NOTIFY]).await?;
    assert_eq!(a.disco_queries, 1);
    assert_eq!(b.disco_queries, 0, "the verified answer is reused for the same ver");
    Ok(())
}

#[tokio::test]
async fn a_contact_coming_online_gets_the_last_items() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Old"))).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;

    let mut bob = online(&s, "bob", "pc", &[NICK_NOTIFY]).await?;
    let m = bob.expect(is_event(NICK)).await?;
    let item = event_items(&m, NICK).and_then(|i| i.first_child()).expect("item");
    assert_eq!(item.attr("id"), Some("current"));
    assert_eq!(item.child_text("nick", NICK).as_deref(), Some("Alice"));
    assert!(m.has_child("delay", ns::DELAY), "last items carry when they were published");
    // Only the last one, once.
    no_events(&mut bob).await?;

    // Updating presence with the same caps doesn't send them again; new interests do.
    let caps = bob.caps(&[NICK_NOTIFY]);
    bob.send(&presence(None, None).child(caps).text_child("status", ns::CLIENT, "away")).await?;
    no_events(&mut bob).await?;
    Ok(())
}

#[tokio::test]
async fn a_new_subscriber_gets_the_last_items() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;
    let mut bob = online(&s, "bob", "pc", &[NICK_NOTIFY]).await?;
    no_events(&mut bob).await?;

    // Bob asks, Alice approves: Bob now sees her presence and her nickname.
    bob.send(&presence(Some(&jid("alice")), Some("subscribe"))).await?;
    alice.expect(|e| e.name() == "presence" && e.attr("type") == Some("subscribe")).await?;
    alice.send(&presence(Some(&jid("bob")), Some("subscribed"))).await?;
    let m = bob.expect(is_event(NICK)).await?;
    assert_eq!(m.attr("from"), Some(jid("alice").as_str()));
    Ok(())
}

#[tokio::test]
async fn presence_access_keeps_strangers_out() -> anyhow::Result<()> {
    let s = server(&["alice", "bob", "eve"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;

    let mut bob = online(&s, "bob", "pc", &[]).await?;
    let got = result_items(&bob.iq_get(Some(&jid("alice")), items(NICK)).await?)?;
    assert_eq!(ids(&got), ["current"]);

    let mut eve = online(&s, "eve", "pc", &[]).await?;
    let r = eve.iq_get(Some(&jid("alice")), items(NICK)).await?;
    assert_eq!(error_of(&r), ("not-authorized".into(), "presence-subscription-required".into()));
    let r = eve.iq_get(Some(&jid("alice")), items("no-such-node")).await?;
    assert_eq!(error_of(&r).0, "item-not-found");
    // Nor can anyone publish on Alice's behalf.
    let r = eve.iq_set(Some(&jid("alice")), publish(NICK, None, nick("Eve"))).await?;
    assert_eq!(error_of(&r).0, "forbidden");
    Ok(())
}

/// vCard4 over raw IQs (XEP-0292 before 0.12), as TigaseSwift (Beagle IM, Siskin) uses it:
/// the same card as the `urn:xmpp:vcard4` node, with that node's access rules.
#[tokio::test]
async fn raw_vcard4_iqs_read_and_write_the_vcard4_node() -> anyhow::Result<()> {
    const VCARD4: &str = "urn:ietf:params:xml:ns:vcard-4.0";
    let s = server(&["alice", "bob", "eve"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let card = |r: &Element| r.get_child("vcard", VCARD4).cloned();

    // Nothing yet: the owner gets an empty card to fill in.
    let r = alice.iq_get(None, Element::new("vcard", VCARD4)).await?;
    assert_eq!(card(&r).map(|c| c.children().count()), Some(0), "{r}");

    let fn_ = Element::new("fn", VCARD4).text_child("text", VCARD4, "Alice Liddell");
    let r = alice.iq_set(None, Element::new("vcard", VCARD4).child(fn_)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let r = alice.iq_get(Some(&jid("alice")), Element::new("vcard", VCARD4)).await?;
    assert!(r.to_xml().contains("Alice Liddell"), "{r}");
    // It's the PEP node's item.
    let got = result_items(&alice.iq_get(None, items("urn:xmpp:vcard4")).await?)?;
    assert_eq!(ids(&got), ["current"]);
    assert!(got[0].has_child("vcard", VCARD4));

    // A contact reads it; a stranger gets the node's refusal and can't write it.
    let mut bob = online(&s, "bob", "pc", &[]).await?;
    let r = bob.iq_get(Some(&jid("alice")), Element::new("vcard", VCARD4)).await?;
    assert!(r.to_xml().contains("Alice Liddell"), "{r}");
    let mut eve = online(&s, "eve", "pc", &[]).await?;
    let r = eve.iq_get(Some(&jid("alice")), Element::new("vcard", VCARD4)).await?;
    assert_eq!(error_of(&r), ("not-authorized".into(), "presence-subscription-required".into()));
    let r = eve.iq_set(Some(&jid("alice")), Element::new("vcard", VCARD4)).await?;
    assert_eq!(error_of(&r).0, "forbidden");
    let r = eve.iq_get(Some(&jid("bob")), Element::new("vcard", VCARD4)).await?;
    assert_eq!(error_of(&r).0, "item-not-found", "{r}");

    // A card published over PEP is what the raw IQ returns.
    let mut v = Element::new("vcard", VCARD4).child(Element::new("fn", VCARD4).text_child("text", VCARD4, "Alice L."));
    v.append(Element::new("nickname", VCARD4).text_child("text", VCARD4, "al"));
    assert_eq!(alice.iq_set(None, publish("urn:xmpp:vcard4", Some("current"), v)).await?.attr("type"), Some("result"));
    let r = bob.iq_get(Some(&jid("alice")), Element::new("vcard", VCARD4)).await?;
    assert!(r.to_xml().contains("Alice L.") && !r.to_xml().contains("Liddell"), "{r}");
    Ok(())
}

#[tokio::test]
async fn omemo_device_lists_are_open_to_non_contacts() -> anyhow::Result<()> {
    let s = server(&["alice", "eve"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let r =
        alice.iq_set(None, with_options(publish(DEVICES, Some("current"), devices(&[1, 2])), &[("pubsub#access_model", "open")])).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    let mut eve = online(&s, "eve", "pc", &[DEVICES_NOTIFY]).await?;
    let got = result_items(&eve.iq_get(Some(&jid("alice")), items(DEVICES)).await?)?;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].first_child().map(|l| l.children().count()), Some(2));
    // Open to read, but notifications are still for contacts only.
    alice.iq_set(None, publish(DEVICES, Some("current"), devices(&[1, 2, 3]))).await?;
    no_events(&mut eve).await?;

    // An explicit subscription delivers anyway, starting with the last item.
    let sub = pubsub(Element::new("subscribe", ns::PUBSUB).attr_set("node", DEVICES).attr_set("jid", jid("eve")));
    let r = eve.iq_set(Some(&jid("alice")), sub).await?;
    let st = r.get_child("pubsub", ns::PUBSUB).and_then(|p| p.get_child("subscription", ns::PUBSUB)).and_then(|s| s.attr("subscription"));
    assert_eq!(st, Some("subscribed"), "{r}");
    eve.expect(is_event(DEVICES)).await?;
    alice.iq_set(None, publish(DEVICES, Some("current"), devices(&[4]))).await?;
    let m = eve.expect(is_event(DEVICES)).await?;
    assert!(m.attr("to").is_some_and(|t| t.starts_with(&jid("eve"))), "{m}");
    Ok(())
}

#[tokio::test]
async fn bookmarks_stay_private_and_reach_only_the_owner() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[BOOKMARKS_NOTIFY]).await?;
    let mut bob = online(&s, "bob", "pc", &[BOOKMARKS_NOTIFY]).await?;
    let conf = Element::new("conference", BOOKMARKS).attr_set("autojoin", "true").attr_set("name", "Room");
    let opts = [
        ("pubsub#persist_items", "true"),
        ("pubsub#max_items", "max"),
        ("pubsub#send_last_published_item", "never"),
        ("pubsub#access_model", "whitelist"),
    ];
    let r = alice.iq_set(None, with_options(publish(BOOKMARKS, Some("room@rooms.example"), conf), &opts)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    alice.expect(is_event(BOOKMARKS)).await?;
    no_events(&mut bob).await?;
    let r = bob.iq_get(Some(&jid("alice")), items(BOOKMARKS)).await?;
    assert_eq!(error_of(&r), ("not-allowed".into(), "closed-node".into()));

    // A client that forgets the options still gets a private node.
    let r =
        alice.iq_set(None, publish("urn:xmpp:mds:displayed:0", Some("x@y"), Element::new("displayed", "urn:xmpp:mds:displayed:0"))).await?;
    assert_eq!(r.attr("type"), Some("result"));
    let r = bob.iq_get(Some(&jid("alice")), items("urn:xmpp:mds:displayed:0")).await?;
    assert_eq!(error_of(&r).0, "not-allowed");
    Ok(())
}

#[tokio::test]
async fn publish_options_are_preconditions_on_existing_nodes() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("A"))).await?;

    let r = alice.iq_set(None, with_options(publish(NICK, Some("current"), nick("B")), &[("pubsub#access_model", "open")])).await?;
    assert_eq!(error_of(&r), ("conflict".into(), "precondition-not-met".into()));
    // Matching options (in any spelling) are fine.
    let r = alice
        .iq_set(
            None,
            with_options(publish(NICK, Some("current"), nick("B")), &[("pubsub#persist_items", "1"), ("pubsub#access_model", "presence")]),
        )
        .await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    // What Conversations does next: change the node, then publish again.
    let cfg = alice
        .iq_get(None, Element::new("pubsub", ns::PUBSUB_OWNER).child(Element::new("configure", ns::PUBSUB_OWNER).attr_set("node", NICK)))
        .await?;
    let x = cfg
        .get_child("pubsub", ns::PUBSUB_OWNER)
        .and_then(|p| p.get_child("configure", ns::PUBSUB_OWNER))
        .and_then(|c| c.get_child("x", ns::DATA_FORMS));
    let access = x
        .and_then(|x| x.children().find(|f| f.attr("var") == Some("pubsub#access_model")))
        .and_then(|f| f.child_text("value", ns::DATA_FORMS));
    assert_eq!(access.as_deref(), Some("presence"));
    let set = Element::new("pubsub", ns::PUBSUB_OWNER).child(
        Element::new("configure", ns::PUBSUB_OWNER)
            .attr_set("node", NICK)
            .child(form("http://jabber.org/protocol/pubsub#node_config", &[("pubsub#access_model", "open")])),
    );
    assert_eq!(alice.iq_set(None, set).await?.attr("type"), Some("result"));
    let r = alice.iq_set(None, with_options(publish(NICK, Some("current"), nick("C")), &[("pubsub#access_model", "open")])).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    // Values the server can't do are refused, not ignored.
    let r = alice.iq_set(None, with_options(publish("urn:example:new", None, nick("D")), &[("pubsub#access_model", "authorize")])).await?;
    assert_eq!(error_of(&r).1, "precondition-not-met");
    Ok(())
}

#[tokio::test]
async fn max_items_keeps_the_newest_and_items_can_be_asked_by_id() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    for i in 1..=5 {
        let id = i.to_string();
        let r = alice.iq_set(None, with_options(publish("urn:example:log", Some(&id), nick(&id)), &[("pubsub#max_items", "3")])).await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
    }
    assert_eq!(ids(&result_items(&alice.iq_get(None, items("urn:example:log")).await?)?), ["3", "4", "5"]);
    let newest = pubsub(Element::new("items", ns::PUBSUB).attr_set("node", "urn:example:log").attr_set("max_items", "2"));
    assert_eq!(ids(&result_items(&alice.iq_get(None, newest).await?)?), ["4", "5"]);
    let by_id = pubsub(
        Element::new("items", ns::PUBSUB)
            .attr_set("node", "urn:example:log")
            .child(Element::new("item", ns::PUBSUB).attr_set("id", "4"))
            .child(Element::new("item", ns::PUBSUB).attr_set("id", "1")),
    );
    assert_eq!(ids(&result_items(&alice.iq_get(None, by_id).await?)?), ["4"]);

    // disco#items on the node lists the ids.
    let r = alice.iq_get(Some(&jid("alice")), Element::new("query", ns::DISCO_ITEMS).attr_set("node", "urn:example:log")).await?;
    let names: Vec<&str> =
        r.get_child("query", ns::DISCO_ITEMS).map(|q| q.children().filter_map(|i| i.attr("name")).collect()).unwrap_or_default();
    assert_eq!(names, ["3", "4", "5"]);

    let r = alice.iq_set(None, pubsub(Element::new("publish", ns::PUBSUB).attr_set("node", "urn:example:log"))).await?;
    assert_eq!(error_of(&r), ("bad-request".into(), "item-required".into()));
    let two = Element::new("item", ns::PUBSUB).child(nick("a")).child(nick("b"));
    let r = alice.iq_set(None, pubsub(Element::new("publish", ns::PUBSUB).attr_set("node", "urn:example:log").child(two))).await?;
    assert_eq!(error_of(&r), ("bad-request".into(), "invalid-payload".into()));
    Ok(())
}

#[tokio::test]
async fn retract_purge_and_delete_notify_contacts() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "pc", &["urn:example:log+notify"]).await?;
    for id in ["a", "b"] {
        alice.iq_set(None, with_options(publish("urn:example:log", Some(id), nick(id)), &[("pubsub#max_items", "10")])).await?;
        bob.expect(is_event("urn:example:log")).await?;
    }

    let retract = pubsub(
        Element::new("retract", ns::PUBSUB).attr_set("node", "urn:example:log").child(Element::new("item", ns::PUBSUB).attr_set("id", "a")),
    );
    assert_eq!(alice.iq_set(None, retract.clone()).await?.attr("type"), Some("result"));
    let m = bob.expect(is_event("urn:example:log")).await?;
    let r = event_items(&m, "urn:example:log").and_then(|i| i.get_child("retract", ns::PUBSUB_EVENT)).and_then(|r| r.attr("id"));
    assert_eq!(r, Some("a"));
    assert_eq!(error_of(&alice.iq_set(None, retract).await?).0, "item-not-found");

    let owner =
        |op: &str| Element::new("pubsub", ns::PUBSUB_OWNER).child(Element::new(op, ns::PUBSUB_OWNER).attr_set("node", "urn:example:log"));
    assert_eq!(alice.iq_set(None, owner("purge")).await?.attr("type"), Some("result"));
    let m = bob.expect(|m| m.get_child("event", ns::PUBSUB_EVENT).is_some_and(|e| e.has_child("purge", ns::PUBSUB_EVENT))).await?;
    assert_eq!(m.attr("from"), Some(jid("alice").as_str()));
    assert!(result_items(&alice.iq_get(None, items("urn:example:log")).await?)?.is_empty());

    assert_eq!(alice.iq_set(None, owner("delete")).await?.attr("type"), Some("result"));
    bob.expect(|m| m.get_child("event", ns::PUBSUB_EVENT).is_some_and(|e| e.has_child("delete", ns::PUBSUB_EVENT))).await?;
    assert_eq!(error_of(&alice.iq_get(None, items("urn:example:log")).await?).0, "item-not-found");
    // Only the owner manages nodes.
    assert_eq!(error_of(&bob.iq_set(Some(&jid("alice")), owner("delete")).await?).0, "forbidden");
    Ok(())
}

#[tokio::test]
async fn disco_items_lists_only_the_nodes_the_asker_may_see() -> anyhow::Result<()> {
    let s = server(&["alice", "eve"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;
    alice.iq_set(None, publish(DEVICES, Some("current"), devices(&[1]))).await?;
    let nodes = |r: &Element| -> Vec<String> {
        r.get_child("query", ns::DISCO_ITEMS)
            .map(|q| q.children().filter_map(|i| i.attr("node").map(String::from)).collect())
            .unwrap_or_default()
    };
    let mine = nodes(&alice.iq_get(Some(&jid("alice")), Element::new("query", ns::DISCO_ITEMS)).await?);
    assert_eq!(mine, [DEVICES, NICK]);
    let mut eve = online(&s, "eve", "pc", &[]).await?;
    let theirs = nodes(&eve.iq_get(Some(&jid("alice")), Element::new("query", ns::DISCO_ITEMS)).await?);
    assert_eq!(theirs, [DEVICES]);
    Ok(())
}

#[tokio::test]
async fn a_pep_avatar_shows_up_in_the_vcard_and_presence() -> anyhow::Result<()> {
    let s = server(&["alice", "bob", "eve"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "pc", &[]).await?;
    bob.pump(SETTLE).await?;

    let png = [0x89u8, b'P', b'N', b'G', 1, 2, 3, 4];
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let id = "0123456789abcdef0123456789abcdef01234567";
    let open = [("pubsub#access_model", "open")];
    let r = alice
        .iq_set(None, with_options(publish(AVATAR_DATA, Some(id), Element::new("data", AVATAR_DATA).text(b64.clone())), &open))
        .await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let meta = Element::new("metadata", AVATAR_META)
        .child(Element::new("info", AVATAR_META).attr_set("id", id).attr_set("bytes", "8").attr_set("type", "image/png"));
    let r = alice.iq_set(None, with_options(publish(AVATAR_META, Some(id), meta), &open)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    // Bob's older client learns of it from presence, then fetches the vCard.
    let p = bob
        .expect(|e| {
            e.name() == "presence"
                && e.get_child("x", ns::VCARD_UPDATE).is_some_and(|x| x.child_text("photo", ns::VCARD_UPDATE).as_deref() == Some(id))
        })
        .await?;
    assert_eq!(p.attr("from"), Some(format!("{}/phone", jid("alice")).as_str()));
    let mut eve = online(&s, "eve", "pc", &[]).await?;
    let v = eve.iq_get(Some(&jid("alice")), Element::new("vCard", ns::VCARD)).await?;
    let photo = v.get_child("vCard", ns::VCARD).and_then(|v| v.get_child("PHOTO", ns::VCARD)).expect("a photo in the vCard");
    assert_eq!(photo.child_text("BINVAL", ns::VCARD), Some(b64));
    assert_eq!(photo.child_text("TYPE", ns::VCARD).as_deref(), Some("image/png"));

    // Turning the avatar off empties the photo.
    alice.iq_set(None, publish(AVATAR_META, Some("none"), Element::new("metadata", AVATAR_META))).await?;
    let v = eve.iq_get(Some(&jid("alice")), Element::new("vCard", ns::VCARD)).await?;
    assert!(!v.get_child("vCard", ns::VCARD).is_some_and(|v| v.has_child("PHOTO", ns::VCARD)), "{v}");
    Ok(())
}

#[tokio::test]
async fn a_new_avatar_doesnt_retract_the_old_one() -> anyhow::Result<()> {
    // Avatar metadata keeps one item; a retract for the previous id would make clients clear
    // the avatar that was just set.
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "pc", &["urn:xmpp:avatar:metadata+notify"]).await?;
    bob.pump(SETTLE).await?;
    let meta = |id: &str| {
        Element::new("metadata", AVATAR_META)
            .child(Element::new("info", AVATAR_META).attr_set("id", id).attr_set("bytes", "8").attr_set("type", "image/png"))
    };
    let open = [("pubsub#access_model", "open")];
    let (first, second) = ("1111111111111111111111111111111111111111", "2222222222222222222222222222222222222222");
    for id in [first, second] {
        let r = alice.iq_set(None, with_options(publish(AVATAR_META, Some(id), meta(id)), &open)).await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
        let m = bob.expect(is_event(AVATAR_META)).await?;
        let items = event_items(&m, AVATAR_META).expect("an event");
        assert_eq!(items.get_child("item", ns::PUBSUB_EVENT).and_then(|i| i.attr("id")), Some(id), "{m}");
        assert!(!items.has_child("retract", ns::PUBSUB_EVENT), "{m}");
    }
    no_events(&mut bob).await?;
    // Only the newest is kept.
    let r = alice.iq_get(Some(&jid("alice")), items(AVATAR_META)).await?;
    assert_eq!(ids(&result_items(&r)?), [second]);
    Ok(())
}

#[tokio::test]
async fn a_vcard_photo_becomes_the_pep_avatar() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "pc", &["urn:xmpp:avatar:metadata+notify"]).await?;

    let jpeg = [0xFFu8, 0xD8, 0xFF, 0xE0, 9, 9];
    let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
    let vcard = Element::new("vCard", ns::VCARD).text_child("FN", ns::VCARD, "Alice").child(Element::new("PHOTO", ns::VCARD).text_child(
        "BINVAL",
        ns::VCARD,
        b64.clone(),
    ));
    assert_eq!(alice.iq_set(None, vcard).await?.attr("type"), Some("result"));

    let m = bob.expect(is_event(AVATAR_META)).await?;
    let info = event_items(&m, AVATAR_META)
        .and_then(|i| i.first_child())
        .and_then(|i| i.first_child())
        .and_then(|m| m.first_child())
        .expect("info");
    let sha: String = <sha1::Sha1 as sha1::Digest>::digest(jpeg).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(info.attr("id"), Some(sha.as_str()));
    assert_eq!(info.attr("type"), Some("image/jpeg"));
    assert_eq!(info.attr("bytes"), Some("6"));
    let data = result_items(&bob.iq_get(Some(&jid("alice")), items(AVATAR_DATA)).await?)?;
    assert_eq!(data.first().and_then(|i| i.child_text("data", AVATAR_DATA)), Some(b64));
    Ok(())
}

#[tokio::test]
async fn legacy_and_modern_bookmarks_stay_in_step() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    // An old client stores bookmarks in private XML storage…
    let legacy = Element::new("storage", "storage:bookmarks").child(
        Element::new("conference", "storage:bookmarks")
            .attr_set("jid", "old@rooms.example")
            .attr_set("autojoin", "true")
            .attr_set("name", "Old")
            .text_child("nick", "storage:bookmarks", "al"),
    );
    let r = alice.iq_set(None, Element::new("query", ns::PRIVATE).child(legacy)).await?;
    assert_eq!(r.attr("type"), Some("result"));
    // …and a new one sees them as bookmarks 2.
    let got = result_items(&alice.iq_get(None, items(BOOKMARKS)).await?)?;
    assert_eq!(ids(&got), ["old@rooms.example"]);
    let c = got[0].get_child("conference", BOOKMARKS).expect("conference");
    assert_eq!(c.attr("name"), Some("Old"));
    assert_eq!(c.attr("autojoin"), Some("true"));
    assert_eq!(c.child_text("nick", BOOKMARKS).as_deref(), Some("al"));

    // The new client adds a room; the old one sees both.
    let conf = Element::new("conference", BOOKMARKS).attr_set("name", "New");
    alice.iq_set(None, publish(BOOKMARKS, Some("new@rooms.example"), conf)).await?;
    let r = alice.iq_get(None, Element::new("query", ns::PRIVATE).child(Element::new("storage", "storage:bookmarks"))).await?;
    let stored = r.get_child("query", ns::PRIVATE).and_then(|q| q.get_child("storage", "storage:bookmarks")).expect("storage");
    let jids: Vec<&str> = stored.children().filter_map(|c| c.attr("jid")).collect();
    assert_eq!(jids, ["old@rooms.example", "new@rooms.example"]);
    // So does a client reading the legacy PEP node.
    let pep = result_items(&alice.iq_get(None, items("storage:bookmarks")).await?)?;
    assert_eq!(pep.first().and_then(|i| i.get_child("storage", "storage:bookmarks")).map(|s| s.children().count()), Some(2));

    // Removing a room in the old client removes it in the new one.
    let only_new = Element::new("storage", "storage:bookmarks")
        .child(Element::new("conference", "storage:bookmarks").attr_set("jid", "new@rooms.example"));
    alice.iq_set(None, Element::new("query", ns::PRIVATE).child(only_new)).await?;
    assert_eq!(ids(&result_items(&alice.iq_get(None, items(BOOKMARKS)).await?)?), ["new@rooms.example"]);
    Ok(())
}

#[tokio::test]
async fn deleting_an_account_removes_its_nodes() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, None, nick("Alice"))).await?;
    alice.drop_connection();
    assert!(s.srv.accounts.delete(DOMAIN, "alice").await?);
    let left: i64 = s.srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM pep_nodes", [], |r| r.get(0))).await?;
    assert_eq!(left, 0);
    Ok(())
}

/// A second server, remote.example, federated with `s` (each routed to the other), with Zed.
async fn remote_peer(s: &TestServer) -> anyhow::Result<TestServer> {
    let r = TestServer::start_with(Options { domain: Some("remote.example".into()), ..Default::default() }).await?;
    r.add_user("zed", PW).await?;
    s.route(r.domain(), &r.s2s().to_string())?;
    r.route(s.domain(), &s.s2s().to_string())?;
    Ok(r)
}

// Notifications to remote contacts are checked on a real federated server: an error bounced
// back to the account's bare JID is dropped (RFC 6121 §8.5.2.1.1), so it can't stand in.
#[tokio::test]
async fn remote_contacts_online_with_notify_caps_get_notifications() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let r = remote_peer(&s).await?;
    s.roster_set("alice", "zed@remote.example", "both").await?;
    r.roster_set("zed", &jid("alice"), "both").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut zed = online(&r, "zed", "laptop", &[NICK_NOTIFY]).await?;
    let zed_full = "zed@remote.example/laptop";
    alice.expect(|e| e.name() == "presence" && e.attr("from") == Some(zed_full)).await?;
    zed.pump(SETTLE).await?;

    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;
    zed.expect(is_event(NICK)).await?;

    // Once he's offline nothing is sent.
    zed.send(&presence(None, Some("unavailable"))).await?;
    alice.expect(|e| e.name() == "presence" && e.attr("from") == Some(zed_full) && e.attr("type") == Some("unavailable")).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice 2"))).await?;
    no_events(&mut zed).await?;
    Ok(())
}

/// Caps this test answers itself (instead of [`Client::caps`]): the disco#info a testkit client
/// with `features` gives, and the `<c/>` that advertises it.
fn manual_caps(features: &[&str]) -> (Element, Element) {
    let mut q = Element::new("query", ns::DISCO_INFO)
        .child(Element::new("identity", ns::DISCO_INFO).attr_set("category", "client").attr_set("type", "pc").attr_set("name", "testkit"));
    for f in features {
        q.append(Element::new("feature", ns::DISCO_INFO).attr_set("var", *f));
    }
    let c =
        Element::new("c", ns::CAPS).attr_set("hash", "sha-1").attr_set("node", "https://quark.test/testkit").attr_set("ver", caps_ver(&q));
    (q, c)
}

fn is_disco_query(e: &Element) -> bool {
    e.name() == "iq" && e.attr("type") == Some("get") && e.has_child("query", ns::DISCO_INFO)
}

fn disco_answer(iq: &Element, q: &Element) -> Element {
    let mut a = q.clone();
    a.set_attr_opt("node", iq.get_child("query", ns::DISCO_INFO).and_then(|q| q.attr("node")));
    quark_testkit::quark_core::stanza::iq_result(iq).child(a)
}

fn disco_refusal(iq: &Element) -> Element {
    let err = quark_testkit::quark_core::StanzaError::service_unavailable();
    quark_testkit::quark_core::stanza::error_reply(iq, &err).expect("an error reply")
}

/// A server whose clients may send as fast as they like.
async fn fast_server(users: &[&str], limits: &str) -> anyhow::Result<TestServer> {
    let o = Options { extra_config: format!("[limits]\nc2s_bytes_per_sec = 100000000\n{limits}\n"), ..Options::default() };
    let s = TestServer::start_with(o).await?;
    for u in users {
        s.add_user(u, PW).await?;
    }
    Ok(s)
}

#[tokio::test]
async fn made_up_caps_from_one_account_do_not_stall_the_others() -> anyhow::Result<()> {
    let s = fast_server(&["eve", "bob"], "").await?;
    // Eve announces hundreds of caps nobody has, and never answers what they are.
    let mut eve = s.login_as("eve", PW, "pc").await?;
    for i in 0..600 {
        let c = Element::new("c", ns::CAPS).attr_set("hash", "sha-1").attr_set("node", "x").attr_set("ver", format!("fake{i}="));
        eve.send(&presence(None, None).child(c)).await?;
    }
    eve.pump(SETTLE).await?;
    let bob = online(&s, "bob", "pc", &[NICK_NOTIFY]).await?;
    assert_eq!(bob.disco_queries, 1, "Bob's caps are still looked up");
    Ok(())
}

#[tokio::test]
async fn a_failed_caps_query_is_tried_again() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;

    let mut bob = s.login_as("bob", PW, "pc").await?;
    let (q, c) = manual_caps(&[NICK_NOTIFY]);
    bob.send(&presence(None, None).child(c)).await?;
    let first = bob.expect(is_disco_query).await?;
    bob.send(&disco_refusal(&first)).await?;
    // The server asks again a little later, and this time gets an answer.
    let again = bob.expect(is_disco_query).await?;
    bob.send(&disco_answer(&again, &q)).await?;
    bob.expect(is_event(NICK)).await?;
    Ok(())
}

#[tokio::test]
async fn a_client_that_fails_its_caps_query_does_not_hold_up_others() -> anyhow::Result<()> {
    let s = server(&["alice", "bob", "carol"]).await?;
    s.make_contacts("alice", "carol").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;

    // Bob is asked first and keeps the server waiting…
    let mut bob = s.login_as("bob", PW, "pc").await?;
    let (_, c) = manual_caps(&[NICK_NOTIFY]);
    bob.send(&presence(None, None).child(c)).await?;
    let asked = bob.expect(is_disco_query).await?;
    // …while Carol shows up with the same caps.
    let mut carol = s.login_as("carol", PW, "pc").await?;
    carol.iq_get(None, Element::new("query", ns::ROSTER)).await?;
    let caps = carol.caps(&[NICK_NOTIFY]);
    carol.send(&presence(None, None).child(caps)).await?;
    carol.pump(SETTLE).await?;
    assert_eq!(carol.disco_queries, 0, "one query per ver at a time");
    // Bob fails: Carol is asked instead and gets Alice's nickname.
    bob.send(&disco_refusal(&asked)).await?;
    carol.expect(is_event(NICK)).await?;
    assert_eq!(carol.disco_queries, 1);
    Ok(())
}

#[tokio::test]
async fn a_remote_contact_approved_later_gets_the_last_items() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let r = remote_peer(&s).await?;
    // Alice sees Zed's presence; he doesn't see hers yet.
    let zed_bare = "zed@remote.example";
    s.roster_set("alice", zed_bare, "to").await?;
    r.roster_set("zed", &jid("alice"), "from").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice"))).await?;
    let mut zed = online(&r, "zed", "laptop", &[NICK_NOTIFY]).await?;
    let zed_full = "zed@remote.example/laptop";
    alice.expect(|e| e.name() == "presence" && e.attr("from") == Some(zed_full)).await?;
    zed.pump(SETTLE).await?;
    // Nothing for him yet: he isn't allowed to see her.
    alice.iq_set(None, publish(NICK, Some("current"), nick("Alice 2"))).await?;
    no_events(&mut zed).await?;

    // He asks, she approves: her last nickname reaches him.
    zed.send(&presence(Some(&jid("alice")), Some("subscribe"))).await?;
    alice.expect(|e| e.name() == "presence" && e.attr("type") == Some("subscribe")).await?;
    alice.send(&presence(Some(zed_bare), Some("subscribed"))).await?;
    let m = zed.expect(is_event(NICK)).await?;
    assert!(m.to_xml().contains("Alice 2"), "{m}");
    Ok(())
}

/// An IQ that `from`, on another server, sends Alice's PEP service.
fn remote_subscribe(from: &str, node: &str) -> Element {
    let sub = pubsub(Element::new("subscribe", ns::PUBSUB).attr_set("node", node).attr_set("jid", from));
    quark_testkit::quark_core::stanza::iq("set", &quark_testkit::quark_core::new_id(), Some(from), Some(&jid("alice")), sub)
}

async fn subscriber_count(s: &TestServer) -> anyhow::Result<i64> {
    Ok(s.srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM pep_subscriptions", [], |r| r.get(0))).await?)
}

#[tokio::test]
async fn only_known_people_on_other_servers_subscribe_and_only_so_many() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let open = [("pubsub#access_model", "open")];
    alice.iq_set(None, with_options(publish(DEVICES, Some("current"), devices(&[1])), &open)).await?;

    s.srv.route(remote_subscribe("stranger@remote.example/x", DEVICES)).await;
    alice.pump(SETTLE).await?;
    assert_eq!(subscriber_count(&s).await?, 0, "a stranger elsewhere can't subscribe");

    for i in 0..20 {
        let c = format!("c{i}@remote.example");
        s.roster_set("alice", &c, "both").await?;
        s.srv.route(remote_subscribe(&format!("{c}/x"), DEVICES)).await;
    }
    alice.pump(SETTLE).await?;
    assert_eq!(subscriber_count(&s).await?, 16, "no more than 16 from one domain");
    Ok(())
}

#[tokio::test]
async fn items_replies_fit_in_a_stanza() -> anyhow::Result<()> {
    let s = fast_server(&["alice"], "c2s_stanza_bytes = 16384").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let big = "x".repeat(4000);
    for i in 1..=5 {
        let id = i.to_string();
        let r = alice.iq_set(None, with_options(publish("urn:example:log", Some(&id), nick(&big)), &[("pubsub#max_items", "10")])).await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
    }
    let r = alice.iq_get(None, items("urn:example:log")).await?;
    assert_eq!(ids(&result_items(&r)?), ["3", "4", "5"], "the newest that fit");
    let set = r.get_child("pubsub", ns::PUBSUB).and_then(|p| p.get_child("set", ns::RSM)).expect("an RSM set");
    assert_eq!(set.child_text("count", ns::RSM).as_deref(), Some("5"));
    assert_eq!(set.get_child("first", ns::RSM).and_then(|f| f.attr("index")), Some("2"));
    assert!(r.to_xml().len() < 16384);
    Ok(())
}

#[tokio::test]
async fn legacy_bookmarks_sync_keeps_modern_ids_and_extensions() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let conf = Element::new("conference", BOOKMARKS)
        .attr_set("name", "Room")
        .attr_set("autojoin", "true")
        .child(Element::new("extensions", BOOKMARKS).child(Element::new("x", "urn:example:ext")));
    alice.iq_set(None, publish(BOOKMARKS, Some("Room@Rooms.Example"), conf)).await?;
    // Not a room JID, so no legacy document can name it.
    alice.iq_set(None, publish(BOOKMARKS, Some("rooms.example"), Element::new("conference", BOOKMARKS))).await?;

    // An old client writes back the same room, spelled the normal way.
    let legacy = Element::new("storage", "storage:bookmarks").child(
        Element::new("conference", "storage:bookmarks")
            .attr_set("jid", "room@rooms.example")
            .attr_set("name", "Room")
            .attr_set("autojoin", "true"),
    );
    alice.iq_set(None, Element::new("query", ns::PRIVATE).child(legacy)).await?;
    let got = result_items(&alice.iq_get(None, items(BOOKMARKS)).await?)?;
    let mut got_ids = ids(&got);
    got_ids.sort();
    assert_eq!(got_ids, ["Room@Rooms.Example", "rooms.example"]);
    let room = got.iter().find(|i| i.attr("id") == Some("Room@Rooms.Example")).and_then(|i| i.get_child("conference", BOOKMARKS));
    assert!(room.is_some_and(|c| c.has_child("extensions", BOOKMARKS)), "{got:?}");
    Ok(())
}

#[tokio::test]
async fn items_pushed_out_by_the_limit_are_retracted() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "pc", &["urn:example:log+notify"]).await?;
    for id in ["a", "b", "c"] {
        alice.iq_set(None, with_options(publish("urn:example:log", Some(id), nick(id)), &[("pubsub#max_items", "2")])).await?;
    }
    let retracted = |m: &Element| {
        event_items(m, "urn:example:log")
            .and_then(|i| i.get_child("retract", ns::PUBSUB_EVENT))
            .and_then(|r| r.attr("id"))
            .map(String::from)
    };
    let m = bob.expect(|m| retracted(m).is_some()).await?;
    assert_eq!(retracted(&m).as_deref(), Some("a"));
    Ok(())
}

#[tokio::test]
async fn a_full_node_with_no_limit_refuses_rather_than_forgets() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let opts = [("pubsub#max_items", "max"), ("pubsub#access_model", "whitelist")];
    let conf = || Element::new("conference", BOOKMARKS);
    alice.iq_set(None, with_options(publish(BOOKMARKS, Some("first@rooms.example"), conf()), &opts)).await?;
    // Fill it up to the most the server keeps.
    s.srv
        .db
        .write(|t| {
            t.execute(
                "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 1024)
                 INSERT INTO pep_items (host, user, node, id, seq, publisher, xml, updated)
                 SELECT ?1, 'alice', ?2, 'room' || i || '@rooms.example', i, NULL, '<conference xmlns=''urn:xmpp:bookmarks:1''/>', 0 FROM n",
                quark::db::params![DOMAIN, BOOKMARKS],
            )
        })
        .await?;
    let r = alice.iq_set(None, with_options(publish(BOOKMARKS, Some("new@rooms.example"), conf()), &opts)).await?;
    assert_eq!(error_of(&r).0, "resource-constraint");
    assert_eq!(ids(&result_items(&alice.iq_get(None, items(BOOKMARKS)).await?)?).first(), Some(&"first@rooms.example"));
    // Changing one that's there is fine.
    let r = alice.iq_set(None, with_options(publish(BOOKMARKS, Some("first@rooms.example"), conf()), &opts)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    Ok(())
}

#[tokio::test]
async fn a_mirrored_avatar_never_makes_the_vcard_too_big() -> anyhow::Result<()> {
    let s = fast_server(&["alice"], "").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    alice.iq_set(None, Element::new("vCard", ns::VCARD).text_child("FN", ns::VCARD, "Alice")).await?;
    // 150 kB of image is 200 kB of base64: fine for PEP, too much for a vCard.
    let mut png = vec![0x89u8, b'P', b'N', b'G'];
    png.resize(150 * 1024, 7);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let id = "0123456789abcdef0123456789abcdef01234567";
    let open = [("pubsub#access_model", "open")];
    let r = alice.iq_set(None, with_options(publish(AVATAR_DATA, Some(id), Element::new("data", AVATAR_DATA).text(b64)), &open)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let meta = Element::new("metadata", AVATAR_META)
        .child(Element::new("info", AVATAR_META).attr_set("id", id).attr_set("bytes", png.len().to_string()).attr_set("type", "image/png"));
    alice.iq_set(None, with_options(publish(AVATAR_META, Some(id), meta), &open)).await?;
    let v = alice.iq_get(None, Element::new("vCard", ns::VCARD)).await?;
    let v = v.get_child("vCard", ns::VCARD).expect("a vCard");
    assert_eq!(v.child_text("FN", ns::VCARD).as_deref(), Some("Alice"));
    assert!(!v.has_child("PHOTO", ns::VCARD), "the photo didn't fit");
    Ok(())
}

#[tokio::test]
async fn pep_nodes_move_with_an_account_export() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let open = [("pubsub#access_model", "open"), ("pubsub#max_items", "5")];
    alice.iq_set(None, with_options(publish(DEVICES, Some("current"), devices(&[7, 8])), &open)).await?;
    let out = admin_ok(&s, json!({ "cmd": "account.export", "args": { "host": DOMAIN } })).await;
    let xml = out["xml"].as_str().unwrap_or_default().to_string();

    let t = server(&[]).await?;
    let r = admin_ok(&t, json!({ "cmd": "account.import", "args": { "xml": xml } })).await;
    assert!(r["notes"].as_array().is_some_and(Vec::is_empty), "{r}");
    t.add_user("eve", PW).await?;
    let mut eve = online(&t, "eve", "pc", &[]).await?;
    let got = result_items(&eve.iq_get(Some(&jid("alice")), items(DEVICES)).await?)?;
    assert_eq!(ids(&got), ["current"], "imported, and still open to anyone");
    assert_eq!(got[0].first_child().map(|l| l.children().count()), Some(2));
    Ok(())
}

const LEGACY: &str = "storage:bookmarks";
const LEGACY_NOTIFY: &str = "storage:bookmarks+notify";
const MICROBLOG: &str = "urn:xmpp:microblog:0";
const ATOM: &str = "http://www.w3.org/2005/Atom";

/// A legacy bookmarks document naming these rooms.
fn legacy_doc(rooms: &[&str]) -> Element {
    let mut s = Element::new("storage", LEGACY);
    for r in rooms {
        s.append(Element::new("conference", LEGACY).attr_set("jid", *r).attr_set("autojoin", "true"));
    }
    s
}

/// The rooms of the legacy document in an item, sorted.
fn legacy_rooms_in(item: &Element) -> Vec<String> {
    let mut v: Vec<String> = item
        .get_child("storage", LEGACY)
        .map(|s| s.children().filter_map(|c| c.attr("jid")).map(String::from).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// The item of a legacy bookmarks notification.
fn legacy_event_item(m: &Element) -> Option<&Element> {
    event_items(m, LEGACY)?.get_child("item", ns::PUBSUB_EVENT)
}

async fn v2_rooms(c: &mut Client) -> anyhow::Result<Vec<String>> {
    let got = result_items(&c.iq_get(None, items(BOOKMARKS)).await?)?;
    let mut v: Vec<String> = ids(&got).into_iter().map(String::from).collect();
    v.sort();
    Ok(v)
}

/// Beagle IM and Siskin (TigaseSwift's PEPBookmarksModule) learn their bookmarks only from the
/// last-item push of `storage:bookmarks` as they come online, and edit them by publishing the
/// whole document again. A client that never got the document must not delete the rooms it
/// didn't know of; one that had them all still removes the one it drops.
#[tokio::test]
async fn legacy_bookmarks_reach_the_owner_and_a_stale_document_never_deletes_rooms() -> anyhow::Result<()> {
    let (r1, r2, r3, r4) = ("room1@rooms.example", "room2@rooms.example", "room3@rooms.example", "room4@rooms.example");
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut phone = online(&s, "alice", "phone", &[]).await?;
    for room in [r1, r2] {
        let r =
            phone.iq_set(None, publish(BOOKMARKS, Some(room), Element::new("conference", BOOKMARKS).attr_set("autojoin", "true"))).await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
    }

    // The Martin-based client comes online and is sent both rooms (XEP-0163 §4.3 default).
    let mut mac = online(&s, "alice", "mac", &[LEGACY_NOTIFY]).await?;
    let pushed = mac.expect(is_event(LEGACY)).await?;
    assert_eq!(legacy_event_item(&pushed).map(legacy_rooms_in), Some(vec![r1.to_string(), r2.to_string()]));
    // Contacts never get it: the node is whitelist.
    let mut bob = online(&s, "bob", "pc", &[LEGACY_NOTIFY]).await?;
    no_events(&mut bob).await?;

    // It adds room 3 by publishing the document with all three: all three remain.
    let r = mac.iq_set(None, publish(LEGACY, None, legacy_doc(&[r1, r2, r3]))).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    mac.pump(SETTLE).await?;
    assert_eq!(v2_rooms(&mut phone).await?, [r1, r2, r3]);

    // It had the full list, so dropping room 2 removes it.
    mac.iq_set(None, publish(LEGACY, None, legacy_doc(&[r1, r3]))).await?;
    mac.pump(SETTLE).await?;
    assert_eq!(v2_rooms(&mut phone).await?, [r1, r3]);

    // A client that never got the document (no +notify, never asked) publishes just one room:
    // nothing is deleted, and the legacy document becomes the merged list, which the others hear of.
    let mut stale = online(&s, "alice", "old", &[]).await?;
    stale.iq_set(None, publish(LEGACY, None, legacy_doc(&[r4]))).await?;
    stale.pump(SETTLE).await?;
    assert_eq!(v2_rooms(&mut phone).await?, [r1, r3, r4]);
    mac.expect(|m| legacy_event_item(m).is_some_and(|i| legacy_rooms_in(i).len() == 3)).await?;
    let doc = result_items(&stale.iq_get(None, items(LEGACY)).await?)?;
    assert_eq!(legacy_rooms_in(&doc[0]), [r1, r3, r4]);

    // Having read it now, that client is in step, and its removals count, the next ones too:
    // it knows what it published itself.
    stale.iq_set(None, publish(LEGACY, None, legacy_doc(&[r1, r3]))).await?;
    stale.pump(SETTLE).await?;
    assert_eq!(v2_rooms(&mut phone).await?, [r1, r3]);
    stale.iq_set(None, publish(LEGACY, None, legacy_doc(&[r1]))).await?;
    stale.pump(SETTLE).await?;
    assert_eq!(v2_rooms(&mut phone).await?, [r1]);
    Ok(())
}

/// The form Movim creates each post's comment node with when there's no comments service
/// (`Pubsub::createCommentNode`).
fn movim_comments_node(node: &str) -> Element {
    let cfg = form(
        "http://jabber.org/protocol/pubsub#node_config",
        &[
            ("pubsub#persist_items", "true"),
            ("pubsub#max_items", "max"),
            ("pubsub#send_last_published_item", "on_sub"),
            ("pubsub#deliver_payloads", "false"),
            ("pubsub#access_model", "open"),
            ("pubsub#publish_model", "open"),
            ("pubsub#itemreply", "publisher"),
            ("pubsub#notify_retract", "true"),
        ],
    );
    Element::new("pubsub", ns::PUBSUB)
        .child(Element::new("create", ns::PUBSUB).attr_set("node", node))
        .child(Element::new("configure", ns::PUBSUB).child(cfg))
}

fn entry(text: &str) -> Element {
    Element::new("entry", ATOM).text_child("title", ATOM, text)
}

fn retract_item(node: &str, id: &str) -> Element {
    pubsub(
        Element::new("retract", ns::PUBSUB)
            .attr_set("node", node)
            .attr_set("notify", "true")
            .child(Element::new("item", ns::PUBSUB).attr_set("id", id)),
    )
}

/// Movim's comments (XEP-0277 §3.1) on the author's PEP: a node with `publish_model` open,
/// where anyone comments, everyone reads, and people remove only their own comments.
#[tokio::test]
async fn movim_comments_on_an_open_node() -> anyhow::Result<()> {
    let s = server(&["alice", "carol", "dave"]).await?;
    let node = "urn:xmpp:microblog:0:comments/post-1";
    let alice_jid = jid("alice");
    let to = Some(alice_jid.as_str());
    let mut alice = online(&s, "alice", "web", &[]).await?;
    let mut carol = online(&s, "carol", "web", &[]).await?;
    let mut dave = online(&s, "dave", "web", &[]).await?;
    let r = alice.iq_set(None, movim_comments_node(node)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    // Carol, who isn't even a contact, comments (Movim sends no publish-options here).
    let r = carol.iq_set(to, publish(node, Some("c1"), entry("Nice post"))).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    dave.iq_set(to, publish(node, Some("d1"), entry("Agreed"))).await?;
    let got = result_items(&dave.iq_get(to, items(node)).await?)?;
    assert_eq!(ids(&got), ["c1", "d1"]);
    assert_eq!(got[0].attr("publisher"), Some(jid("carol").as_str()), "pubsub#itemreply publisher shows who wrote it");
    assert_eq!(got[0].get_child("entry", ATOM).and_then(|e| e.child_text("title", ATOM)).as_deref(), Some("Nice post"));

    // Nobody touches someone else's comment, neither removing nor replacing it.
    let r = carol.iq_set(to, retract_item(node, "d1")).await?;
    assert_eq!(error_of(&r).0, "forbidden", "{r}");
    let r = carol.iq_set(to, publish(node, Some("d1"), entry("Mine now"))).await?;
    assert_eq!(error_of(&r).0, "forbidden", "{r}");
    // Each removes their own; the account removes anyone's.
    let r = carol.iq_set(to, retract_item(node, "c1")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let r = alice.iq_set(None, retract_item(node, "d1")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    assert!(result_items(&alice.iq_get(None, items(node)).await?)?.is_empty());

    // The default stays: only the account publishes to its other nodes.
    alice.iq_set(None, publish(MICROBLOG, Some("post-1"), entry("A post"))).await?;
    let r = carol.iq_set(to, publish(MICROBLOG, Some("x"), entry("Not mine"))).await?;
    assert_eq!(error_of(&r).0, "forbidden", "{r}");
    // And never on nodes holding private data, keys or avatars.
    let open = form("http://jabber.org/protocol/pubsub#node_config", &[("pubsub#publish_model", "open")]);
    let create =
        pubsub(Element::new("create", ns::PUBSUB).attr_set("node", BOOKMARKS)).child(Element::new("configure", ns::PUBSUB).child(open));
    let r = alice.iq_set(None, create).await?;
    assert_eq!(error_of(&r).0, "not-acceptable", "{r}");

    // One person may only put so much in one node.
    for i in 0..64 {
        let r = carol.iq_set(to, publish(node, Some(&format!("n{i}")), entry("spam"))).await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
    }
    let r = carol.iq_set(to, publish(node, Some("one-more"), entry("spam"))).await?;
    assert_eq!(error_of(&r).0, "policy-violation", "{r}");
    let r = dave.iq_set(to, publish(node, Some("d2"), entry("Still fine"))).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");

    // Someone the account bans can't touch even their own comments any more; and no
    // affiliation lets anyone else write the account's bookmarks.
    let affiliate = |node: &str, who: &str, a: &str| {
        Element::new("pubsub", ns::PUBSUB_OWNER).child(
            Element::new("affiliations", ns::PUBSUB_OWNER)
                .attr_set("node", node)
                .child(Element::new("affiliation", ns::PUBSUB_OWNER).attr_set("jid", jid(who)).attr_set("affiliation", a)),
        )
    };
    let r = alice.iq_set(None, affiliate(node, "dave", "outcast")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let r = dave.iq_set(to, retract_item(node, "d2")).await?;
    assert_eq!(error_of(&r).0, "forbidden", "{r}");
    alice.iq_set(None, publish(BOOKMARKS, Some("room@rooms.example"), Element::new("conference", BOOKMARKS))).await?;
    let r = alice.iq_set(None, affiliate(BOOKMARKS, "carol", "publisher")).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let r = carol.iq_set(to, publish(BOOKMARKS, Some("evil@rooms.example"), Element::new("conference", BOOKMARKS))).await?;
    assert_eq!(error_of(&r).0, "forbidden", "{r}");
    Ok(())
}

/// The items request Movim sends for older or newer posts: the RSM `<set/>` first.
fn movim_page(node: &str, cursor: (&str, &str), max: u32) -> Element {
    Element::new("pubsub", ns::PUBSUB)
        .child(Element::new("set", ns::RSM).text_child(cursor.0, ns::RSM, cursor.1).text_child("max", ns::RSM, max.to_string()))
        .child(Element::new("items", ns::PUBSUB).attr_set("node", node))
}

/// first, its index, last and count of a reply's RSM `<set/>`.
type RsmSet = (Option<String>, Option<String>, Option<String>, Option<String>);

fn rsm_of(r: &Element) -> RsmSet {
    let set = r.get_child("pubsub", ns::PUBSUB).and_then(|p| p.get_child("set", ns::RSM));
    let t = |n: &str| set.and_then(|s| s.child_text(n, ns::RSM));
    let index = set.and_then(|s| s.get_child("first", ns::RSM)).and_then(|f| f.attr("index")).map(String::from);
    (t("first"), index, t("last"), t("count"))
}

fn some(s: &str) -> Option<String> {
    Some(s.to_string())
}

/// XEP-0060 §6.5.4 with XEP-0059, as Movim pages a blog: the newest first, `before` the last
/// one shown for older posts, `after` the first one for newer posts.
#[tokio::test]
async fn blog_pages_go_back_and_forth() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "web", &[]).await?;
    for i in 1..=7 {
        let r = alice
            .iq_set(None, with_options(publish(MICROBLOG, Some(&format!("p{i}")), entry("post")), &[("pubsub#max_items", "max")]))
            .await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
    }
    let q = alice.iq_get(Some(&jid("alice")), Element::new("query", ns::DISCO_INFO)).await?;
    assert!(q.to_xml().contains("http://jabber.org/protocol/pubsub#rsm"), "{q}");

    // Without RSM: the newest, oldest first, as ever (Prosody lists them so too), and with no
    // <set/>: Movim would take its <last/>, the newest post, for where older posts start.
    let plain = alice.iq_get(None, items(MICROBLOG)).await?;
    assert_eq!(ids(&result_items(&plain)?), ["p1", "p2", "p3", "p4", "p5", "p6", "p7"]);
    let first = pubsub(Element::new("items", ns::PUBSUB).attr_set("node", MICROBLOG).attr_set("max_items", "3"));
    let r = alice.iq_get(None, first).await?;
    assert_eq!(ids(&result_items(&r)?), ["p5", "p6", "p7"]);
    assert_eq!(rsm_of(&r), (None, None, None, None));
    // With RSM: newest first.
    let newest = Element::new("pubsub", ns::PUBSUB)
        .child(Element::new("set", ns::RSM).text_child("max", ns::RSM, "3"))
        .child(Element::new("items", ns::PUBSUB).attr_set("node", MICROBLOG));
    let r = alice.iq_get(None, newest).await?;
    assert_eq!(ids(&result_items(&r)?), ["p7", "p6", "p5"]);
    assert_eq!(rsm_of(&r), (some("p7"), some("0"), some("p5"), some("7")));

    let r = alice.iq_get(None, movim_page(MICROBLOG, ("before", "p5"), 3)).await?;
    assert_eq!(ids(&result_items(&r)?), ["p4", "p3", "p2"]);
    assert_eq!(rsm_of(&r), (some("p4"), some("3"), some("p2"), some("7")));
    let r = alice.iq_get(None, movim_page(MICROBLOG, ("before", "p2"), 3)).await?;
    assert_eq!(ids(&result_items(&r)?), ["p1"]);
    let r = alice.iq_get(None, movim_page(MICROBLOG, ("before", "p1"), 3)).await?;
    assert!(result_items(&r)?.is_empty());
    assert_eq!(rsm_of(&r), (None, None, None, some("7")));
    // Back to newer posts, oldest first (Movim turns them around).
    let r = alice.iq_get(None, movim_page(MICROBLOG, ("after", "p4"), 3)).await?;
    assert_eq!(ids(&result_items(&r)?), ["p5", "p6", "p7"]);

    // A page from an item that isn't there, and a page by index, which isn't supported.
    let r = alice.iq_get(None, movim_page(MICROBLOG, ("after", "gone"), 3)).await?;
    assert_eq!(error_of(&r).0, "item-not-found");
    assert!(r.has_child("pubsub", ns::PUBSUB), "item-not-found still echoes the request");
    let r = alice.iq_get(None, movim_page(MICROBLOG, ("index", "2"), 3)).await?;
    assert_eq!(error_of(&r).0, "feature-not-implemented");
    assert!(!r.has_child("pubsub", ns::PUBSUB), "other errors don't echo an <items/> request: {r}");
    Ok(())
}

/// A feed at "as many as possible" drops its oldest post when full instead of refusing (Movim
/// would republish in a loop); the account's byte quota still refuses, with an error that
/// isn't `resource-constraint`.
#[tokio::test]
async fn a_full_feed_drops_its_oldest_and_the_quota_is_a_policy() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "web", &[]).await?;
    let opts = [("pubsub#max_items", "max")];
    alice.iq_set(None, with_options(publish(MICROBLOG, Some("p1"), entry("first")), &opts)).await?;
    s.srv
        .db
        .write(|t| {
            t.execute(
                "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 1024)
                 INSERT INTO pep_items (host, user, node, id, seq, publisher, xml, updated)
                 SELECT ?1, 'alice', ?2, 'p' || i, i, NULL, '<entry xmlns=''http://www.w3.org/2005/Atom''/>', 0 FROM n",
                quark::db::params![DOMAIN, MICROBLOG],
            )
        })
        .await?;
    let r = alice.iq_set(None, with_options(publish(MICROBLOG, Some("p1025"), entry("new")), &opts)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    let one = pubsub(Element::new("items", ns::PUBSUB).attr_set("node", MICROBLOG).attr_set("max_items", "1"));
    let r = alice.iq_get(None, one).await?;
    assert_eq!(ids(&result_items(&r)?), ["p1025"]);
    let r = alice.iq_get(None, movim_page(MICROBLOG, ("before", "p1025"), 0)).await?;
    assert_eq!(rsm_of(&r).3, some("1024"));
    let r = alice.iq_get(None, movim_page(MICROBLOG, ("after", "p1"), 1)).await?;
    assert_eq!(error_of(&r).0, "item-not-found", "the oldest went");

    // 16 MiB already stored elsewhere.
    s.srv
        .db
        .write(|t| {
            t.execute(
                "INSERT INTO pep_nodes (host, user, node, config, created) VALUES (?1, 'alice', 'urn:example:big', '{}', 0)",
                quark::db::params![DOMAIN],
            )?;
            t.execute(
                "INSERT INTO pep_items (host, user, node, id, seq, publisher, xml, updated)
                 VALUES (?1, 'alice', 'urn:example:big', 'x', 1, NULL, printf('%.*c', 16777216, 'x'), 0)",
                quark::db::params![DOMAIN],
            )
        })
        .await?;
    let r = alice.iq_set(None, with_options(publish(MICROBLOG, Some("p1026"), entry("too much")), &opts)).await?;
    assert_eq!(error_of(&r).0, "policy-violation", "{r}");
    Ok(())
}

/// XEP-0060 `pubsub#item_expire` (Movim's stories ask for a day): taken within limits, shown
/// in the configuration, and expired items aren't returned.
#[tokio::test]
async fn items_expire() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let stories = "urn:xmpp:pubsub-social-feed:stories:0";
    let mut alice = online(&s, "alice", "web", &[]).await?;
    let r = alice.iq_set(None, with_options(publish(stories, Some("s1"), entry("story")), &[("pubsub#item_expire", "10")])).await?;
    assert_eq!(error_of(&r), ("conflict".into(), "precondition-not-met".into()), "too short: {r}");
    let opts = [("pubsub#access_model", "presence"), ("pubsub#item_expire", "86400"), ("pubsub#max_items", "max")];
    let r = alice.iq_set(None, with_options(publish(stories, Some("s1"), entry("story")), &opts)).await?;
    assert_eq!(r.attr("type"), Some("result"), "{r}");
    alice.iq_set(None, with_options(publish(stories, Some("s2"), entry("story")), &opts)).await?;
    let get = Element::new("pubsub", ns::PUBSUB_OWNER).child(Element::new("configure", ns::PUBSUB_OWNER).attr_set("node", stories));
    let conf = alice.iq_get(None, get).await?;
    let field = conf
        .get_child("pubsub", ns::PUBSUB_OWNER)
        .and_then(|p| p.get_child("configure", ns::PUBSUB_OWNER))
        .and_then(|c| c.get_child("x", ns::DATA_FORMS))
        .and_then(|x| x.children().find(|f| f.attr("var") == Some("pubsub#item_expire")))
        .and_then(|f| f.child_text("value", ns::DATA_FORMS));
    assert_eq!(field.as_deref(), Some("86400"), "{conf}");
    let too_long = form("http://jabber.org/protocol/pubsub#node_config", &[("pubsub#item_expire", "999999999")]);
    let set = Element::new("pubsub", ns::PUBSUB_OWNER)
        .child(Element::new("configure", ns::PUBSUB_OWNER).attr_set("node", stories).child(too_long));
    let r = alice.iq_set(None, set).await?;
    assert_eq!(error_of(&r).0, "not-acceptable", "too long: {r}");

    // A day and a second later, s1 is gone for everyone.
    s.srv.db.write(|t| t.execute("UPDATE pep_items SET updated = updated - 86401000 WHERE user = 'alice' AND id = 's1'", [])).await?;
    let alice_jid = jid("alice");
    let mut bob = online(&s, "bob", "pc", &[]).await?;
    assert_eq!(ids(&result_items(&bob.iq_get(Some(&alice_jid), items(stories)).await?)?), ["s2"]);
    let by_id =
        pubsub(Element::new("items", ns::PUBSUB).attr_set("node", stories).child(Element::new("item", ns::PUBSUB).attr_set("id", "s1")));
    assert!(result_items(&bob.iq_get(Some(&alice_jid), by_id).await?)?.is_empty());
    Ok(())
}

/// XEP-0084 §4.2: Beagle IM and Siskin publish the avatar as JPEG and then PNG; both stay.
#[tokio::test]
async fn avatar_data_keeps_more_than_one_format() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "mac", &[]).await?;
    let (jpeg, png) = ("1111111111111111111111111111111111111111", "2222222222222222222222222222222222222222");
    for id in [jpeg, png] {
        let r = alice.iq_set(None, publish(AVATAR_DATA, Some(id), Element::new("data", AVATAR_DATA).text("AAAA"))).await?;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
    }
    let mut bob = online(&s, "bob", "pc", &[]).await?;
    let by_id = pubsub(
        Element::new("items", ns::PUBSUB).attr_set("node", AVATAR_DATA).child(Element::new("item", ns::PUBSUB).attr_set("id", jpeg)),
    );
    assert_eq!(ids(&result_items(&bob.iq_get(Some(&jid("alice")), by_id).await?)?), [jpeg]);
    Ok(())
}

/// RFC 6120 §8.3.1 lets an error carry the request or not. Dino takes an error that carries
/// `<items/>` for an empty node, so only item-not-found (which means that) carries it.
#[tokio::test]
async fn items_errors_dont_echo_the_request() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "pc", &[]).await?;
    alice.iq_set(None, publish(BOOKMARKS, Some("room@rooms.example"), Element::new("conference", BOOKMARKS))).await?;
    let r = bob.iq_get(Some(&jid("alice")), items(BOOKMARKS)).await?;
    assert_eq!(error_of(&r).0, "not-allowed");
    assert!(!r.has_child("pubsub", ns::PUBSUB), "{r}");
    let r = bob.iq_get(Some(&jid("alice")), items("urn:example:none")).await?;
    assert_eq!(error_of(&r).0, "item-not-found");
    assert!(r.has_child("pubsub", ns::PUBSUB), "{r}");
    Ok(())
}
