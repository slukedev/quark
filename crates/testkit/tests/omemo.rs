//! OMEMO end to end (XEP-0384), legacy 0.3 (`eu.siacs.conversations.axolotl`) and OMEMO 2
//! (`urn:xmpp:omemo:2`), the way Conversations, Monal, Dino, Gajim, Converse.js and lurch use the
//! server: device lists and bundles over PEP with publish-options, fetches by people who aren't
//! contacts (here and on other servers), notifications, the group chat prerequisites, body-less
//! encrypted messages through offline storage, the archive and carbons, a plain client on the
//! same account, and the admin commands that list and remove devices.

use crate::common;

use std::time::Duration;

use base64::Engine;
use common::{admin, admin_ok, password};
use quark_testkit::quark_core::{ns, Element};
use quark_testkit::{http_request, presence, Client, HttpResponse, Options, TestServer, DOMAIN};
use serde_json::{json, Value};

const LEGACY: &str = "eu.siacs.conversations.axolotl";
const LEGACY_DEVICES: &str = "eu.siacs.conversations.axolotl.devicelist";
const V2: &str = "urn:xmpp:omemo:2";
const V2_DEVICES: &str = "urn:xmpp:omemo:2:devices";
const V2_BUNDLES: &str = "urn:xmpp:omemo:2:bundles";
const PUBLISH_OPTIONS: &str = "http://jabber.org/protocol/pubsub#publish-options";
const NODE_CONFIG: &str = "http://jabber.org/protocol/pubsub#node_config";
const OPEN: [(&str, &str); 1] = [("pubsub#access_model", "open")];
const BUNDLE_OPTIONS: [(&str, &str); 2] = [("pubsub#access_model", "open"), ("pubsub#max_items", "max")];
const NOTIFY: [&str; 2] = ["eu.siacs.conversations.axolotl.devicelist+notify", "urn:xmpp:omemo:2:devices+notify"];
const SETTLE: Duration = Duration::from_millis(400);
const QUIET: Duration = Duration::from_millis(400);

fn jid(user: &str) -> String {
    format!("{user}@{DOMAIN}")
}

async fn server(users: &[&str]) -> anyhow::Result<TestServer> {
    let s = TestServer::start().await?;
    for u in users {
        s.add_user(u, password()).await?;
    }
    Ok(s)
}

/// Signs in and goes online with caps listing `features`, as an OMEMO client does.
async fn online(s: &TestServer, user: &str, resource: &str, features: &[&str]) -> anyhow::Result<Client> {
    let mut c = s.login_as(user, password(), resource).await?;
    c.iq_get(None, Element::new("query", ns::ROSTER)).await?;
    let caps = c.caps(features);
    c.send(&presence(None, None).child(caps)).await?;
    c.pump(SETTLE).await?;
    Ok(c)
}

fn pubsub(op: Element) -> Element {
    Element::new("pubsub", ns::PUBSUB).child(op)
}

fn form(form_type: &str, fields: &[(&str, &str)]) -> Element {
    let field = |var: &str, v: &str| {
        Element::new("field", ns::DATA_FORMS).attr_set("var", var).child(Element::new("value", ns::DATA_FORMS).text(v.to_string()))
    };
    let mut x =
        Element::new("x", ns::DATA_FORMS).attr_set("type", "submit").child(field("FORM_TYPE", form_type).attr_set("type", "hidden"));
    for (k, v) in fields {
        x.append(field(k, v));
    }
    x
}

fn publish(node: &str, id: Option<&str>, payload: Element, options: &[(&str, &str)]) -> Element {
    let mut ps = pubsub(
        Element::new("publish", ns::PUBSUB)
            .attr_set("node", node)
            .child(Element::new("item", ns::PUBSUB).attr_opt("id", id).child(payload)),
    );
    if !options.is_empty() {
        ps.append(Element::new("publish-options", ns::PUBSUB).child(form(PUBLISH_OPTIONS, options)));
    }
    ps
}

fn items(node: &str, ids: &[&str], max: Option<u32>) -> Element {
    let mut it = Element::new("items", ns::PUBSUB).attr_set("node", node).attr_opt("max_items", max.map(|m| m.to_string()));
    for i in ids {
        it.append(Element::new("item", ns::PUBSUB).attr_set("id", *i));
    }
    pubsub(it)
}

fn legacy_list(ids: &[u32]) -> Element {
    let mut l = Element::new("list", LEGACY);
    for i in ids {
        l.append(Element::new("device", LEGACY).attr_set("id", i.to_string()));
    }
    l
}

fn v2_list(devices: &[(u32, Option<&str>)]) -> Element {
    let mut l = Element::new("devices", V2);
    for (i, label) in devices {
        l.append(Element::new("device", V2).attr_set("id", i.to_string()).attr_opt("label", *label));
    }
    l
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A realistic OMEMO 2 bundle: an Ed25519 identity key of `key` bytes and 100 pre-keys (about
/// 7 KB, what Conversations and Dino publish).
fn v2_bundle(key: u8) -> Element {
    let mut pks = Element::new("prekeys", V2);
    for i in 1..=100u32 {
        pks.append(Element::new("pk", V2).attr_set("id", i.to_string()).text(b64(&[i as u8; 32])));
    }
    Element::new("bundle", V2)
        .child(Element::new("spk", V2).attr_set("id", "1").text(b64(&[9; 32])))
        .text_child("spks", V2, b64(&[8; 64]))
        .text_child("ik", V2, b64(&[key; 32]))
        .child(pks)
}

/// A legacy bundle: a Curve25519 identity key with its 0x05 type byte.
fn legacy_bundle(key: u8) -> Element {
    let mut ik = vec![0x05];
    ik.extend([key; 32]);
    let mut pks = Element::new("prekeys", LEGACY);
    for i in 1..=100u32 {
        let mut k = vec![0x05];
        k.extend([i as u8; 32]);
        pks.append(Element::new("preKeyPublic", LEGACY).attr_set("preKeyId", i.to_string()).text(b64(&k)));
    }
    Element::new("bundle", LEGACY)
        .child(Element::new("signedPreKeyPublic", LEGACY).attr_set("signedPreKeyId", "1").text(b64(&ik)))
        .text_child("signedPreKeySignature", LEGACY, b64(&[3; 64]))
        .text_child("identityKey", LEGACY, b64(&ik))
        .child(pks)
}

fn legacy_bundles(id: u32) -> String {
    format!("eu.siacs.conversations.axolotl.bundles:{id}")
}

fn ok(r: &Element) -> anyhow::Result<()> {
    anyhow::ensure!(r.attr("type") == Some("result"), "expected a result, got {r}");
    Ok(())
}

fn result_items(r: &Element) -> anyhow::Result<Vec<Element>> {
    ok(r)?;
    let items = r
        .get_child("pubsub", ns::PUBSUB)
        .and_then(|p| p.get_child("items", ns::PUBSUB))
        .ok_or_else(|| anyhow::anyhow!("no items in {r}"))?;
    Ok(items.children().cloned().collect())
}

/// (condition, pubsub condition) of an error reply.
fn error_of(r: &Element) -> (String, String) {
    let e = r.get_child("error", ns::CLIENT);
    let cond = e.and_then(|e| e.children().find(|c| c.ns() == ns::STANZAS && c.name() != "text")).map(|c| c.name().to_string());
    let app = e.and_then(|e| e.child_ns(ns::PUBSUB_ERRORS)).map(|c| c.name().to_string());
    (cond.unwrap_or_default(), app.unwrap_or_default())
}

/// The device ids in a legacy or OMEMO 2 device list.
fn device_ids(list: &Element) -> Vec<String> {
    list.children().filter(|d| d.name() == "device").filter_map(|d| d.attr("id")).map(String::from).collect()
}

/// The device list carried by a notification about `node`, when the message is one.
fn event_list(m: &Element, node: &str) -> Option<Vec<String>> {
    let items = m.get_child("event", ns::PUBSUB_EVENT)?.get_child("items", ns::PUBSUB_EVENT).filter(|i| i.attr("node") == Some(node))?;
    let payload = items.get_child("item", ns::PUBSUB_EVENT)?.first_child()?;
    Some(device_ids(payload))
}

fn is_pep_event(e: &Element) -> bool {
    e.name() == "message" && e.has_child("event", ns::PUBSUB_EVENT)
}

/// Fails if a PEP notification arrives soon.
async fn no_events(c: &mut Client) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + QUIET;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match c.recv_within(left).await? {
            None => return Ok(()),
            Some(e) if is_pep_event(&e) => anyhow::bail!("expected no notification, got {e}"),
            Some(_) if left.is_zero() => return Ok(()),
            Some(_) => {}
        }
    }
}

/// Publishes what an OMEMO 2 client publishes at start: its bundle, then the device list.
async fn publish_v2(c: &mut Client, id: u32, devices: &[(u32, Option<&str>)]) -> anyhow::Result<()> {
    ok(&c.iq_set(None, publish(V2_BUNDLES, Some(&id.to_string()), v2_bundle(id as u8), &BUNDLE_OPTIONS)).await?)?;
    ok(&c.iq_set(None, publish(V2_DEVICES, Some("current"), v2_list(devices), &OPEN)).await?)
}

/// The same for legacy OMEMO, as Conversations does it.
async fn publish_legacy(c: &mut Client, id: u32, devices: &[u32]) -> anyhow::Result<()> {
    ok(&c.iq_set(None, publish(&legacy_bundles(id), Some("current"), legacy_bundle(id as u8), &OPEN)).await?)?;
    ok(&c.iq_set(None, publish(LEGACY_DEVICES, Some("current"), legacy_list(devices), &OPEN)).await?)
}

/// An OMEMO 2 message: no body, only the encrypted element (key transport messages look alike).
fn encrypted(to: &str, kind: &str) -> Element {
    let header = Element::new("header", V2)
        .attr_set("sid", "1")
        .child(Element::new("keys", V2).attr_set("jid", to).child(Element::new("key", V2).attr_set("rid", "2").text(b64(&[1; 48]))));
    Element::new("message", ns::CLIENT)
        .attr_set("to", to)
        .attr_set("type", kind)
        .attr_set("id", quark_testkit::quark_core::new_id())
        .child(Element::new("encrypted", V2).child(header).text_child("payload", V2, b64(&[2; 32])))
}

fn has_encrypted(m: &Element) -> bool {
    m.has_child("encrypted", V2) || m.has_child("encrypted", LEGACY)
}

#[tokio::test]
async fn omemo_2_keys_are_published_with_options_and_open_to_strangers() -> anyhow::Result<()> {
    let s = server(&["alice", "eve"]).await?;
    let mut alice = online(&s, "alice", "phone", &NOTIFY).await?;
    publish_v2(&mut alice, 1001, &[(1001, Some("Conversations on Pixel"))]).await?;
    publish_v2(&mut alice, 1002, &[(1001, Some("Conversations on Pixel")), (1002, None)]).await?;

    // Eve isn't a contact: she still gets the device list (by "current" and without an id) and
    // each bundle by its device id, the way she would before a first message.
    let mut eve = online(&s, "eve", "laptop", &[]).await?;
    let by_id = result_items(&eve.iq_get(Some(&jid("alice")), items(V2_DEVICES, &["current"], None)).await?)?;
    let all = result_items(&eve.iq_get(Some(&jid("alice")), items(V2_DEVICES, &[], None)).await?)?;
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id[0].attr("id"), Some("current"));
    assert_eq!(by_id[0].to_xml(), all[0].to_xml());
    assert_eq!(device_ids(by_id[0].first_child().unwrap()), ["1001", "1002"]);

    let b = result_items(&eve.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &["1002"], None)).await?)?;
    assert_eq!(b.len(), 1);
    let ik = b[0].get_child("bundle", V2).and_then(|b| b.child_text("ik", V2));
    assert_eq!(ik, Some(b64(&[1002u32 as u8; 32])));
    assert_eq!(b[0].get_child("bundle", V2).and_then(|b| b.get_child("prekeys", V2)).map(|p| p.children().count()), Some(100));
    // One item per device in the bundles node; asking for both gives both, in the order asked.
    let both = result_items(&eve.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &["1002", "1001"], None)).await?)?;
    assert_eq!(both.iter().filter_map(|i| i.attr("id")).collect::<Vec<_>>(), ["1002", "1001"]);
    let missing = result_items(&eve.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &["4242"], None)).await?)?;
    assert!(missing.is_empty());

    // Strangers can't change any of it.
    let r = eve.iq_set(Some(&jid("alice")), publish(V2_DEVICES, Some("current"), v2_list(&[(666, None)]), &OPEN)).await?;
    assert_eq!(error_of(&r).0, "forbidden");
    let retract = pubsub(
        Element::new("retract", ns::PUBSUB).attr_set("node", V2_BUNDLES).child(Element::new("item", ns::PUBSUB).attr_set("id", "1001")),
    );
    assert_eq!(error_of(&eve.iq_set(Some(&jid("alice")), retract).await?).0, "forbidden");
    let delete = Element::new("pubsub", ns::PUBSUB_OWNER).child(Element::new("delete", ns::PUBSUB_OWNER).attr_set("node", V2_DEVICES));
    assert_eq!(error_of(&eve.iq_set(Some(&jid("alice")), delete).await?).0, "forbidden");
    Ok(())
}

/// XEP-0060 §7.1.5: a node whose configuration differs answers conflict with
/// precondition-not-met; the client reconfigures it (§8.2) and publishes again.
#[tokio::test]
async fn a_precondition_conflict_is_fixed_by_configuring_the_node() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    // An older client made the node with presence access.
    let presence_only = [("pubsub#access_model", "presence")];
    ok(&alice.iq_set(None, publish(LEGACY_DEVICES, Some("current"), legacy_list(&[1]), &presence_only)).await?)?;
    let r = alice.iq_set(None, publish(LEGACY_DEVICES, Some("current"), legacy_list(&[1, 2]), &OPEN)).await?;
    assert_eq!(error_of(&r), ("conflict".into(), "precondition-not-met".into()));

    let configure = Element::new("pubsub", ns::PUBSUB_OWNER)
        .child(Element::new("configure", ns::PUBSUB_OWNER).attr_set("node", LEGACY_DEVICES).child(form(NODE_CONFIG, &OPEN)));
    ok(&alice.iq_set(None, configure).await?)?;
    ok(&alice.iq_set(None, publish(LEGACY_DEVICES, Some("current"), legacy_list(&[1, 2]), &OPEN)).await?)?;
    let got = result_items(&alice.iq_get(None, items(LEGACY_DEVICES, &[], None)).await?)?;
    assert_eq!(device_ids(got[0].first_child().unwrap()), ["1", "2"]);
    Ok(())
}

/// Pidgin with lurch publishes without item ids or publish-options and asks with max_items=1:
/// the keys are still open, the list keeps one item, and asking for "current" finds it.
#[tokio::test]
async fn lurch_style_publishing_without_ids_or_options_works() -> anyhow::Result<()> {
    let s = server(&["alice", "eve"]).await?;
    let mut alice = online(&s, "alice", "pidgin", &[]).await?;
    ok(&alice.iq_set(None, publish(&legacy_bundles(7), None, legacy_bundle(7), &[])).await?)?;
    ok(&alice.iq_set(None, publish(LEGACY_DEVICES, None, legacy_list(&[7]), &[])).await?)?;
    ok(&alice.iq_set(None, publish(LEGACY_DEVICES, None, legacy_list(&[7, 8]), &[])).await?)?;

    let mut eve = online(&s, "eve", "laptop", &[]).await?;
    let list = result_items(&eve.iq_get(Some(&jid("alice")), items(LEGACY_DEVICES, &[], None)).await?)?;
    assert_eq!(list.len(), 1, "the device list keeps only its newest item");
    assert_eq!(device_ids(list[0].first_child().unwrap()), ["7", "8"]);
    let current = result_items(&eve.iq_get(Some(&jid("alice")), items(LEGACY_DEVICES, &["current"], None)).await?)?;
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].attr("id"), list[0].attr("id"));
    let bundle = result_items(&eve.iq_get(Some(&jid("alice")), items(&legacy_bundles(7), &[], Some(1))).await?)?;
    assert!(bundle[0].has_child("bundle", LEGACY));
    Ok(())
}

#[tokio::test]
async fn device_list_changes_reach_contacts_and_own_devices_that_ask() -> anyhow::Result<()> {
    let s = server(&["alice", "bob", "carol"]).await?;
    s.make_contacts("alice", "bob").await?;
    s.make_contacts("alice", "carol").await?;
    let mut phone = online(&s, "alice", "phone", &NOTIFY).await?;
    let mut laptop = online(&s, "alice", "laptop", &NOTIFY).await?;
    let mut bob = online(&s, "bob", "desk", &NOTIFY).await?;
    let mut carol = online(&s, "carol", "desk", &[]).await?;

    publish_v2(&mut phone, 1, &[(1, None)]).await?;
    for c in [&mut phone, &mut laptop, &mut bob] {
        let m = c.expect(|e| event_list(e, V2_DEVICES).is_some()).await?;
        assert_eq!(event_list(&m, V2_DEVICES).unwrap(), ["1"]);
        assert_eq!(m.attr("from"), Some(jid("alice").as_str()));
    }
    no_events(&mut carol).await?;
    publish_legacy(&mut laptop, 2, &[2]).await?;
    bob.expect(|e| event_list(e, LEGACY_DEVICES).is_some_and(|l| l == ["2"])).await?;

    // Bob coming online again gets the last device lists (XEP-0163 §6.2).
    bob.close().await?;
    let mut bob = s.login_as("bob", password(), "desk").await?;
    let caps = bob.caps(&NOTIFY);
    bob.send(&presence(None, None).child(caps)).await?;
    bob.expect(|e| event_list(e, V2_DEVICES).is_some()).await?;
    bob.expect(|e| event_list(e, LEGACY_DEVICES).is_some()).await?;
    Ok(())
}

/// Two devices publishing their device lists at the same moment: each publish is stored whole,
/// so the list is one of the two, never a mix or a broken item.
#[tokio::test]
async fn concurrent_device_list_publishes_are_stored_whole() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut phone = online(&s, "alice", "phone", &[]).await?;
    let mut laptop = online(&s, "alice", "laptop", &[]).await?;
    for round in 0..10u32 {
        let a = v2_list(&[(1, None), (100 + round, None)]);
        let b = v2_list(&[(2, None), (200 + round, None)]);
        let (ra, rb) = tokio::join!(
            phone.iq_set(None, publish(V2_DEVICES, Some("current"), a.clone(), &OPEN)),
            laptop.iq_set(None, publish(V2_DEVICES, Some("current"), b.clone(), &OPEN)),
        );
        ok(&ra?)?;
        ok(&rb?)?;
        let got = result_items(&phone.iq_get(None, items(V2_DEVICES, &[], None)).await?)?;
        assert_eq!(got.len(), 1);
        let stored = got[0].first_child().unwrap().to_xml();
        assert!(stored == a.to_xml() || stored == b.to_xml(), "round {round}: {stored}");
    }
    Ok(())
}

#[tokio::test]
async fn many_devices_with_full_bundles_fit_and_survive_a_restart() -> anyhow::Result<()> {
    let mut s = server(&["alice", "eve"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let devices: Vec<(u32, Option<&str>)> = (1..=60).map(|i| (i, None)).collect();
    for (i, _) in &devices {
        ok(&alice.iq_set(None, publish(V2_BUNDLES, Some(&i.to_string()), v2_bundle(*i as u8), &BUNDLE_OPTIONS)).await?)?;
        ok(&alice.iq_set(None, publish(&legacy_bundles(*i), Some("current"), legacy_bundle(*i as u8), &OPEN)).await?)?;
    }
    ok(&alice.iq_set(None, publish(V2_DEVICES, Some("current"), v2_list(&devices), &OPEN)).await?)?;
    alice.drop_connection();

    s.restart().await?;
    let mut eve = online(&s, "eve", "laptop", &[]).await?;
    let list = result_items(&eve.iq_get(Some(&jid("alice")), items(V2_DEVICES, &["current"], None)).await?)?;
    assert_eq!(device_ids(list[0].first_child().unwrap()).len(), 60);
    let b = result_items(&eve.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &["60"], None)).await?)?;
    assert_eq!(b.len(), 1);
    // Asking for every bundle at once gets as many as fit in a stanza, newest first, and says so.
    let r = eve.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &[], None)).await?;
    let some = result_items(&r)?;
    assert!(!some.is_empty() && some.len() <= 60);
    assert_eq!(some.last().and_then(|i| i.attr("id")), Some("60"));
    let devices = admin_ok(&s, json!({ "cmd": "account.omemo", "args": { "jid": jid("alice") } })).await;
    assert_eq!(devices["devices"].as_array().map(Vec::len), Some(60));
    Ok(())
}

#[tokio::test]
async fn bundles_too_big_for_a_node_are_refused() -> anyhow::Result<()> {
    // Stanzas may be bigger than one item, so the item limit is what answers.
    let o = Options { extra_config: "[limits]\nc2s_stanza_bytes = 1048576\nc2s_bytes_per_sec = 100000000\n".into(), ..Options::default() };
    let s = TestServer::start_with(o).await?;
    s.add_user("alice", password()).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let huge = Element::new("bundle", V2).text_child("ik", V2, "A".repeat(300 * 1024));
    let r = alice.iq_set(None, publish(V2_BUNDLES, Some("1"), huge, &BUNDLE_OPTIONS)).await?;
    assert_eq!(error_of(&r), ("not-acceptable".into(), "payload-too-big".into()));
    Ok(())
}

/// A second server, remote.example, with Zed, each routed to the other.
async fn remote_peer(s: &TestServer) -> anyhow::Result<TestServer> {
    let r = TestServer::start_with(Options { domain: Some("remote.example".into()), ..Default::default() }).await?;
    r.add_user("zed", password()).await?;
    s.route(r.domain(), &r.s2s().to_string())?;
    r.route(s.domain(), &s.s2s().to_string())?;
    Ok(r)
}

/// Keys cross servers: Zed elsewhere reads Alice's, and Alice reads Zed's, without being
/// contacts.
#[tokio::test]
async fn keys_are_fetched_across_servers() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let r = remote_peer(&s).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut zed = online(&r, "zed", "laptop", &[]).await?;
    publish_v2(&mut alice, 11, &[(11, None)]).await?;
    publish_legacy(&mut zed, 22, &[22]).await?;

    let list = result_items(&zed.iq_get(Some(&jid("alice")), items(V2_DEVICES, &["current"], None)).await?)?;
    assert_eq!(device_ids(list[0].first_child().unwrap()), ["11"]);
    let b = result_items(&zed.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &["11"], None)).await?)?;
    assert!(b[0].has_child("bundle", V2));

    let list = result_items(&alice.iq_get(Some("zed@remote.example"), items(LEGACY_DEVICES, &[], None)).await?)?;
    assert_eq!(device_ids(list[0].first_child().unwrap()), ["22"]);
    let b = result_items(&alice.iq_get(Some("zed@remote.example"), items(&legacy_bundles(22), &[], Some(1))).await?)?;
    assert!(b[0].has_child("bundle", LEGACY));
    Ok(())
}

/// What OMEMO in group chats needs (XEP-0384 §6): a members-only, non-anonymous room that says
/// so in disco, whose members can read the member, admin and owner lists and see real JIDs,
/// and that relays and archives encrypted messages without a body.
#[tokio::test]
async fn group_chats_meet_what_omemo_needs() -> anyhow::Result<()> {
    const MUC_OWNER: &str = "http://jabber.org/protocol/muc#owner";
    const MUC_ADMIN: &str = "http://jabber.org/protocol/muc#admin";
    let s = server(&["alice", "bob", "carol"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "desk", &[]).await?;
    let room = "secret@rooms.quark.test";
    let join = |nick: &str| presence(Some(&format!("{room}/{nick}")), None).child(Element::new("x", ns::MUC));
    let joined = |nick: &'static str| {
        move |e: &Element| e.name() == "presence" && e.attr("from") == Some(&format!("{room}/{nick}")) && e.has_child("x", ns::MUC_USER)
    };
    alice.send(&join("alice")).await?;
    alice.expect(joined("alice")).await?;
    let mut cfg = Element::new("x", ns::DATA_FORMS).attr_set("type", "submit");
    for (k, v) in [
        ("FORM_TYPE", "http://jabber.org/protocol/muc#roomconfig"),
        ("muc#roomconfig_membersonly", "1"),
        ("muc#roomconfig_whois", "anyone"),
        ("muc#roomconfig_persistentroom", "1"),
    ] {
        cfg.append(Element::new("field", ns::DATA_FORMS).attr_set("var", k).text_child("value", ns::DATA_FORMS, v));
    }
    ok(&alice.iq_set(Some(room), Element::new("query", MUC_OWNER).child(cfg)).await?)?;
    let member = Element::new("item", MUC_ADMIN).attr_set("jid", jid("bob")).attr_set("affiliation", "member");
    ok(&alice.iq_set(Some(room), Element::new("query", MUC_ADMIN).child(member)).await?)?;

    let info = bob.iq_get(Some(room), Element::new("query", ns::DISCO_INFO)).await?;
    let features: Vec<&str> = info.get_child("query", ns::DISCO_INFO).unwrap().children().filter_map(|f| f.attr("var")).collect();
    assert!(features.contains(&"muc_nonanonymous") && features.contains(&"muc_membersonly"), "{features:?}");

    bob.send(&join("bob")).await?;
    let alice_seen = bob.expect(joined("alice")).await?;
    let real = alice_seen.get_child("x", ns::MUC_USER).and_then(|x| x.get_child("item", ns::MUC_USER)).and_then(|i| i.attr("jid"));
    assert!(real.is_some_and(|j| j.starts_with(&jid("alice"))), "members see real JIDs: {alice_seen}");
    for aff in ["member", "admin", "owner"] {
        let q = Element::new("query", MUC_ADMIN).child(Element::new("item", MUC_ADMIN).attr_set("affiliation", aff));
        let r = bob.iq_get(Some(room), q).await?;
        ok(&r)?;
        if aff != "admin" {
            let listed: Vec<&str> = r.get_child("query", MUC_ADMIN).unwrap().children().filter_map(|i| i.attr("jid")).collect();
            assert_eq!(listed, [jid(if aff == "member" { "bob" } else { "alice" })], "{aff}");
        }
    }

    // Carol isn't a member, so she can't join or read the lists.
    let mut carol = online(&s, "carol", "desk", &[]).await?;
    let q = Element::new("query", MUC_ADMIN).child(Element::new("item", MUC_ADMIN).attr_set("affiliation", "member"));
    assert_eq!(error_of(&carol.iq_get(Some(room), q).await?).0, "forbidden");

    // Several body-less encrypted messages in a row: each is relayed (none dropped as if it
    // were a chat state) and archived.
    for _ in 0..6 {
        alice.send(&encrypted(room, "groupchat")).await?;
    }
    for _ in 0..6 {
        let m = bob.expect(|e| e.name() == "message" && e.attr("type") == Some("groupchat") && has_encrypted(e)).await?;
        assert!(m.has_child("stanza-id", ns::SID));
    }
    let id = quark_testkit::quark_core::new_id();
    bob.send(&quark_testkit::quark_core::stanza::iq("set", &id, None, Some(room), Element::new("query", ns::MAM))).await?;
    let mut archived = 0;
    loop {
        let e = bob.recv().await?;
        if e.name() == "iq" && e.attr("id") == Some(&id) {
            ok(&e)?;
            break;
        }
        let m = e
            .get_child("result", ns::MAM)
            .and_then(|r| r.get_child("forwarded", ns::FORWARD))
            .and_then(|f| f.get_child("message", ns::CLIENT));
        if m.is_some_and(has_encrypted) {
            archived += 1;
        }
    }
    assert_eq!(archived, 6);
    Ok(())
}

/// A visitor in a moderated room hears why an encrypted message wasn't sent, as for any other.
#[tokio::test]
async fn visitors_are_told_their_encrypted_messages_need_a_voice() -> anyhow::Result<()> {
    const MUC_OWNER: &str = "http://jabber.org/protocol/muc#owner";
    let s = server(&["alice", "carol"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut carol = online(&s, "carol", "desk", &[]).await?;
    let room = "stage@rooms.quark.test";
    alice.send(&presence(Some(&format!("{room}/alice")), None).child(Element::new("x", ns::MUC))).await?;
    alice.expect(|e| e.name() == "presence" && e.attr("from") == Some(&format!("{room}/alice"))).await?;
    let mut cfg = Element::new("x", ns::DATA_FORMS).attr_set("type", "submit");
    for (k, v) in [("FORM_TYPE", "http://jabber.org/protocol/muc#roomconfig"), ("muc#roomconfig_moderatedroom", "1")] {
        cfg.append(Element::new("field", ns::DATA_FORMS).attr_set("var", k).text_child("value", ns::DATA_FORMS, v));
    }
    ok(&alice.iq_set(Some(room), Element::new("query", MUC_OWNER).child(cfg)).await?)?;
    carol.send(&presence(Some(&format!("{room}/carol")), None).child(Element::new("x", ns::MUC))).await?;
    carol.expect(|e| e.name() == "presence" && e.attr("from") == Some(&format!("{room}/carol"))).await?;
    carol.send(&encrypted(room, "groupchat")).await?;
    let err = carol.expect(|e| e.name() == "message" && e.attr("type") == Some("error")).await?;
    assert_eq!(error_of(&err).0, "forbidden");
    Ok(())
}

/// Body-less encrypted messages are kept for offline people, archived for both sides and
/// copied to the sender's other devices.
#[tokio::test]
async fn encrypted_messages_without_a_body_are_stored_archived_and_copied() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut phone = online(&s, "alice", "phone", &[]).await?;
    let mut laptop = online(&s, "alice", "laptop", &[]).await?;
    for c in [&mut phone, &mut laptop] {
        ok(&c.iq_set(None, Element::new("enable", ns::CARBONS)).await?)?;
    }
    phone.send(&encrypted(&jid("bob"), "chat")).await?;
    let copy = laptop.expect(|e| e.has_child("sent", ns::CARBONS)).await?;
    let inner = copy
        .get_child("sent", ns::CARBONS)
        .and_then(|c| c.get_child("forwarded", ns::FORWARD))
        .and_then(|f| f.get_child("message", ns::CLIENT))
        .expect("a forwarded message");
    assert!(has_encrypted(inner));

    // Bob was offline: it waits for him, with the time it was sent.
    let mut bob = s.online("bob", password(), "desk").await?;
    let m = bob.expect(|e| e.name() == "message" && has_encrypted(e)).await?;
    assert!(m.has_child("delay", ns::DELAY));
    assert!(m.get_child("body", ns::CLIENT).is_none());

    for c in [&mut bob, &mut phone] {
        let id = quark_testkit::quark_core::new_id();
        c.send(&quark_testkit::quark_core::stanza::iq("set", &id, None, None, Element::new("query", ns::MAM))).await?;
        let mut found = false;
        loop {
            let e = c.recv().await?;
            if e.name() == "iq" && e.attr("id") == Some(&id) {
                ok(&e)?;
                break;
            }
            let m = e
                .get_child("result", ns::MAM)
                .and_then(|r| r.get_child("forwarded", ns::FORWARD))
                .and_then(|f| f.get_child("message", ns::CLIENT));
            found |= m.is_some_and(has_encrypted);
        }
        assert!(found, "the archive has it");
    }
    Ok(())
}

/// A plain client such as Trillian, which has no OMEMO: no caps, no carbons, the old session
/// step. On an account whose other device uses OMEMO it gets fallback bodies like any message,
/// but no key notifications and nothing meant for one device.
#[tokio::test]
async fn a_plain_client_beside_an_omemo_one_gets_only_what_it_can_show() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &NOTIFY).await?;
    let mut phone = online(&s, "bob", "phone", &NOTIFY).await?;
    ok(&phone.iq_set(None, Element::new("enable", ns::CARBONS)).await?)?;
    let mut plain = s.login_as("bob", password(), "trillian").await?;
    ok(&plain.iq_set(None, Element::new("session", ns::SESSION)).await?)?;
    plain.iq_get(None, Element::new("query", ns::ROSTER)).await?;
    plain.send(&presence(None, None)).await?;
    plain.pump(SETTLE).await?;

    publish_v2(&mut alice, 5, &[(5, None)]).await?;
    phone.expect(|e| event_list(e, V2_DEVICES).is_some()).await?;
    no_events(&mut plain).await?;

    // A message with a fallback body reaches every device; the plain one shows the body.
    let mut m = encrypted(&jid("bob"), "chat");
    m.append(Element::new("body", ns::CLIENT).text("I sent you an OMEMO encrypted message but your client doesn't seem to support that."));
    alice.send(&m).await?;
    let got = plain.expect(|e| e.name() == "message" && e.attr("type") == Some("chat")).await?;
    assert!(got.child_text("body", ns::CLIENT).is_some_and(|b| b.contains("OMEMO")));
    phone.expect(|e| e.name() == "message" && has_encrypted(e)).await?;

    // A key transport message for the phone alone, and the phone's own encrypted reply, stay off
    // the plain device (it never turned carbons on).
    alice.send(&encrypted(&format!("{}/phone", jid("bob")), "chat")).await?;
    phone.expect(|e| e.name() == "message" && has_encrypted(e)).await?;
    phone.send(&encrypted(&jid("alice"), "chat")).await?;
    alice.expect(|e| e.name() == "message" && has_encrypted(e)).await?;
    let stray = plain.recv_within(QUIET).await?;
    assert!(stray.as_ref().is_none_or(|e| e.name() != "message"), "the plain client got {stray:?}");
    Ok(())
}

async fn omemo_of(s: &TestServer, user: &str) -> Value {
    admin_ok(s, json!({ "cmd": "account.omemo", "args": { "jid": jid(user) } })).await
}

#[tokio::test]
async fn admins_list_and_remove_devices_with_notifications() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut phone = online(&s, "alice", "phone", &NOTIFY).await?;
    let mut bob = online(&s, "bob", "desk", &NOTIFY).await?;
    publish_v2(&mut phone, 1, &[(1, Some("Phone"))]).await?;
    publish_v2(&mut phone, 2, &[(1, Some("Phone")), (2, Some("Old tablet"))]).await?;
    publish_legacy(&mut phone, 1, &[1]).await?;
    publish_legacy(&mut phone, 2, &[1, 2]).await?;

    let v = omemo_of(&s, "alice").await;
    let devices = v["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 2);
    // Device 2's legacy bundle was published last, so it comes first.
    assert_eq!(devices[0]["id"], 2);
    assert_eq!(devices[0]["label"], "Old tablet");
    assert_eq!(devices[0]["versions"], json!(["legacy", "v2"]));
    assert_eq!(devices[0]["fingerprint"], json!("02".repeat(32)));
    assert!(devices[0]["updated"].as_str().is_some_and(|t| t.ends_with('Z') && t.contains('T')));
    assert_eq!(devices[1]["id"], 1);

    ok(&bob.iq_set(Some(&jid("alice")), subscribe(&legacy_bundles(2), &jid("bob"))).await?)?;
    let r = admin_ok(&s, json!({ "cmd": "account.omemo.remove", "args": { "jid": jid("alice"), "id": 2 } })).await;
    assert_eq!(r, json!({ "removed": true }));
    for c in [&mut phone, &mut bob] {
        c.expect(|e| event_list(e, V2_DEVICES).is_some_and(|l| l == ["1"])).await?;
        c.expect(|e| event_list(e, LEGACY_DEVICES).is_some_and(|l| l == ["1"])).await?;
    }
    bob.expect(|e| deleted_node(e) == Some(legacy_bundles(2).as_str())).await?;
    let v = omemo_of(&s, "alice").await;
    assert_eq!(v["devices"].as_array().map(|d| d.iter().map(|d| d["id"].clone()).collect::<Vec<_>>()), Some(vec![json!(1)]));
    let b = result_items(&bob.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &["2"], None)).await?)?;
    assert!(b.is_empty(), "the bundle is gone");
    let gone = bob.iq_get(Some(&jid("alice")), items(&legacy_bundles(2), &[], None)).await?;
    assert_eq!(error_of(&gone).0, "item-not-found");

    // Again: nothing left to remove.
    let again = admin(&s, json!({ "cmd": "account.omemo.remove", "args": { "jid": jid("alice"), "id": 2 } })).await;
    assert_eq!(again["code"], "not_found");
    for (args, code) in [
        (json!({ "jid": jid("alice"), "id": 0 }), "invalid"),
        (json!({ "jid": jid("alice"), "id": -1 }), "invalid"),
        (json!({ "jid": jid("alice"), "id": "1" }), "invalid"),
        (json!({ "jid": jid("alice"), "id": 4_294_967_296u64 }), "invalid"),
        (json!({ "jid": jid("alice"), "id": 1.5 }), "invalid"),
        (json!({ "jid": jid("alice") }), "invalid"),
        (json!({ "jid": format!("{}/phone", jid("alice")), "id": 1 }), "invalid"),
        (json!({ "jid": DOMAIN, "id": 1 }), "invalid"),
        (json!({ "jid": "not a jid@@", "id": 1 }), "invalid"),
        (json!({ "jid": jid("nobody"), "id": 1 }), "not_found"),
        (json!({ "jid": "alice@elsewhere.example", "id": 1 }), "not_found"),
    ] {
        let r = admin(&s, json!({ "cmd": "account.omemo.remove", "args": args })).await;
        assert_eq!(r["code"], code, "{args}: {r}");
    }
    let r = admin(&s, json!({ "cmd": "account.omemo", "args": { "jid": jid("nobody") } })).await;
    assert_eq!(r["code"], "not_found");
    let empty = admin_ok(&s, json!({ "cmd": "account.omemo", "args": { "jid": jid("bob") } })).await;
    assert_eq!(empty, json!({ "devices": [] }));
    Ok(())
}

/// Removing a device while a client publishes the list: both land whole, in some order.
#[tokio::test]
async fn removal_and_a_client_publish_at_once_never_corrupt_the_list() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut phone = online(&s, "alice", "phone", &[]).await?;
    for round in 0..5u32 {
        let extra = 100 + round;
        publish_v2(&mut phone, 1, &[(1, None), (2, None)]).await?;
        let remove = json!({ "cmd": "account.omemo.remove", "args": { "jid": jid("alice"), "id": 2 } });
        let (removed, published) = tokio::join!(
            admin(&s, remove),
            phone.iq_set(None, publish(V2_DEVICES, Some("current"), v2_list(&[(1, None), (2, None), (extra, None)]), &OPEN)),
        );
        ok(&published?)?;
        assert!(removed["ok"] == true || removed["code"] == "not_found", "{removed}");
        let got = result_items(&phone.iq_get(None, items(V2_DEVICES, &[], None)).await?)?;
        let ids = device_ids(got[0].first_child().unwrap());
        let extra = extra.to_string();
        assert!(ids == ["1", "2", extra.as_str()] || ids == ["1", extra.as_str()], "round {round}: {ids:?}");
    }
    Ok(())
}

const CSRF: (&str, &str) = ("X-Quark-Dashboard", "1");

async fn dashboard_post(s: &TestServer, path: &str, cookie: Option<&str>, v: &Value) -> HttpResponse {
    let mut h = vec![("Content-Type", "application/json"), CSRF];
    if let Some(c) = cookie {
        h.push(("Cookie", c));
    }
    http_request(s.http().expect("web listener"), "POST", path, &h, v.to_string().as_bytes()).await.expect("an HTTP answer")
}

async fn dashboard_session(s: &TestServer, user: &str) -> String {
    let r = dashboard_post(s, "/dashboard/api/session", None, &json!({ "jid": user, "password": password() })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    r.header("set-cookie").expect("a cookie").split(';').next().unwrap_or_default().to_string()
}

async fn dashboard_call(s: &TestServer, cookie: &str, cmd: &str, args: Value) -> (u16, Value) {
    let r = dashboard_post(s, "/dashboard/api/call", Some(cookie), &json!({ "cmd": cmd, "args": args })).await;
    (r.status, serde_json::from_slice(&r.body).unwrap_or(Value::Null))
}

/// In the dashboard members see and remove their own devices only; admins any account's.
#[tokio::test]
async fn the_dashboard_lets_members_manage_only_their_own_devices() -> anyhow::Result<()> {
    let s = server(&["sam", "kim"]).await?;
    s.add_admin("root", password()).await?;
    let mut kim = online(&s, "kim", "phone", &[]).await?;
    publish_v2(&mut kim, 9, &[(9, None)]).await?;
    let mut sam = online(&s, "sam", "phone", &[]).await?;
    publish_v2(&mut sam, 8, &[(8, None)]).await?;
    let sam_web = dashboard_session(&s, "sam").await;
    let root_web = dashboard_session(&s, "root").await;

    let (status, v) = dashboard_call(&s, &sam_web, "account.omemo", json!({ "jid": "Sam@Quark.Test" })).await;
    assert_eq!((status, v["value"]["devices"][0]["id"].clone()), (200, json!(8)), "{v}");
    for (cmd, args) in [
        ("account.omemo", json!({ "jid": jid("kim") })),
        ("account.omemo.remove", json!({ "jid": jid("kim"), "id": 9 })),
        ("account.omemo", json!({ "jid": format!("{}/phone", jid("sam")) })),
        ("account.omemo", json!({})),
        ("account.omemo", json!({ "jid": ["sam@quark.test"] })),
    ] {
        let (status, v) = dashboard_call(&s, &sam_web, cmd, args.clone()).await;
        assert_eq!((status, v["code"].clone()), (403, json!("forbidden")), "{cmd} {args}");
    }
    let (_, v) = dashboard_call(&s, &root_web, "account.omemo", json!({ "jid": jid("kim") })).await;
    assert_eq!(v["value"]["devices"][0]["id"], 9, "{v}");

    let (status, v) = dashboard_call(&s, &sam_web, "account.omemo.remove", json!({ "jid": jid("sam"), "id": 8 })).await;
    assert_eq!((status, v["value"].clone()), (200, json!({ "removed": true })));
    let (_, v) = dashboard_call(&s, &root_web, "account.omemo.remove", json!({ "jid": jid("kim"), "id": 9 })).await;
    assert_eq!(v["value"], json!({ "removed": true }));
    let left = result_items(&sam.iq_get(Some(&jid("kim")), items(V2_DEVICES, &[], None)).await?)?;
    assert!(device_ids(left[0].first_child().unwrap()).is_empty());
    Ok(())
}

#[tokio::test]
async fn deleting_an_account_removes_its_keys() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    publish_v2(&mut alice, 3, &[(3, None)]).await?;
    publish_legacy(&mut alice, 3, &[3]).await?;
    alice.drop_connection();
    assert!(s.srv.accounts.delete(DOMAIN, "alice").await?);
    let left: i64 = s.srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM pep_items", [], |r| r.get(0))).await?;
    assert_eq!(left, 0);
    Ok(())
}

fn subscribe(node: &str, jid: &str) -> Element {
    pubsub(Element::new("subscribe", ns::PUBSUB).attr_set("node", node).attr_set("jid", jid))
}

fn create(node: &str) -> Element {
    pubsub(Element::new("create", ns::PUBSUB).attr_set("node", node))
}

/// Fills an account's PEP service up with `n` nodes of no interest.
/// The most nodes an account may have.
const MAX_NODES: u32 = 2048;

async fn filler_nodes(s: &TestServer, user: &str, n: u32) -> anyhow::Result<()> {
    let sql: String = (0..n)
        .map(|i| {
            format!("INSERT INTO pep_nodes (host, user, node, config, created) VALUES ('{DOMAIN}', '{user}', 'filler:{i}', '{{}}', 0);")
        })
        .collect();
    s.srv.db.write(move |t| t.execute_batch(&sql)).await?;
    Ok(())
}

fn deleted_node(m: &Element) -> Option<&str> {
    m.get_child("event", ns::PUBSUB_EVENT)?.get_child("delete", ns::PUBSUB_EVENT)?.attr("node")
}

/// Legacy OMEMO keeps a node per device, so apps reinstalled over the years fill the account's
/// nodes. At the limit the oldest bundle of a device no longer listed makes room, with the
/// usual delete notification; listed devices' bundles never do.
#[tokio::test]
async fn at_the_node_limit_an_abandoned_legacy_bundle_makes_room() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "desk", &[]).await?;
    publish_legacy(&mut alice, 1, &[1]).await?;
    for old in [2, 3] {
        ok(&alice.iq_set(None, publish(&legacy_bundles(old), Some("current"), legacy_bundle(old as u8), &OPEN)).await?)?;
    }
    ok(&bob.iq_set(Some(&jid("alice")), subscribe(&legacy_bundles(2), &jid("bob"))).await?)?;
    bob.pump(SETTLE).await?;
    // Published long ago, by apps since reinstalled.
    s.srv.db.write(|t| t.execute("UPDATE pep_items SET updated = updated - 86400000 WHERE user = 'alice'", [])).await?;
    filler_nodes(&s, "alice", MAX_NODES - 4).await?;

    ok(&alice.iq_set(None, publish("urn:example:notes", Some("1"), Element::new("note", "urn:example"), &[])).await?)?;
    bob.expect(|e| deleted_node(e) == Some(legacy_bundles(2).as_str())).await?;
    let gone = alice.iq_get(None, items(&legacy_bundles(2), &[], None)).await?;
    assert_eq!(error_of(&gone).0, "item-not-found");

    ok(&alice.iq_set(None, create("urn:example:more")).await?)?;
    let gone = alice.iq_get(None, items(&legacy_bundles(3), &[], None)).await?;
    assert_eq!(error_of(&gone).0, "item-not-found", "creating a node makes room the same way");

    let full = alice.iq_set(None, publish("urn:example:third", Some("1"), Element::new("note", "urn:example"), &[])).await?;
    assert_eq!(error_of(&full), ("not-allowed".into(), "max-nodes-exceeded".into()), "device 1 is listed");
    let full = alice.iq_set(None, create("urn:example:third")).await?;
    assert_eq!(error_of(&full), ("not-allowed".into(), "max-nodes-exceeded".into()));
    ok(&alice.iq_get(None, items(&legacy_bundles(1), &[], None)).await?)?;
    let nodes: i64 = s.srv.db.read(|c| c.query_row("SELECT COUNT(*) FROM pep_nodes WHERE user = 'alice'", [], |r| r.get(0))).await?;
    assert_eq!(nodes, i64::from(MAX_NODES));
    Ok(())
}

/// The OMEMO 2 bundles node keeps as many bundles as the server allows; when full, the oldest
/// bundle of a device no longer in the device list makes room instead of the publish failing.
#[tokio::test]
async fn a_full_omemo_2_bundles_node_lets_go_of_unlisted_devices_first() -> anyhow::Result<()> {
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "desk", &[]).await?;
    publish_v2(&mut alice, 1, &[(1, None), (1000, None)]).await?;
    let sql: String = (1000..2023u32)
        .map(|id| {
            let seq = id - 998;
            format!(
                "INSERT INTO pep_items (host, user, node, id, seq, publisher, xml, updated) VALUES \
                 ('{DOMAIN}', 'alice', '{V2_BUNDLES}', '{id}', {seq}, NULL, '<bundle xmlns=''{V2}''/>', {seq});"
            )
        })
        .collect();
    s.srv.db.write(move |t| t.execute_batch(&sql)).await?;
    ok(&bob.iq_set(Some(&jid("alice")), subscribe(V2_BUNDLES, &jid("bob"))).await?)?;
    bob.pump(SETTLE).await?;

    ok(&alice.iq_set(None, publish(V2_BUNDLES, Some("5"), v2_bundle(5), &BUNDLE_OPTIONS)).await?)?;
    let retracted = |e: &Element| {
        e.get_child("event", ns::PUBSUB_EVENT)
            .and_then(|ev| ev.get_child("items", ns::PUBSUB_EVENT))
            .and_then(|i| i.get_child("retract", ns::PUBSUB_EVENT))
            .and_then(|r| r.attr("id"))
            .map(String::from)
    };
    let m = bob.expect(|e| retracted(e).is_some()).await?;
    assert_eq!(retracted(&m).as_deref(), Some("1001"), "1000 is listed, 1001 is the oldest that isn't");
    let ids: Vec<String> = s
        .srv
        .db
        .read(|c| {
            let mut st = c.prepare(&format!("SELECT id FROM pep_items WHERE user = 'alice' AND node = '{V2_BUNDLES}' ORDER BY seq"))?;
            let rows = st.query_map([], |r| r.get(0))?;
            rows.collect()
        })
        .await?;
    assert_eq!((ids.len(), ids.contains(&"1001".to_string()), ids.last().map(String::as_str)), (1024, false, Some("5")));

    let every: Vec<(u32, Option<&str>)> = ids.iter().filter_map(|i| i.parse().ok()).map(|i| (i, None)).collect();
    ok(&alice.iq_set(None, publish(V2_DEVICES, Some("current"), v2_list(&every), &OPEN)).await?)?;
    let full = alice.iq_set(None, publish(V2_BUNDLES, Some("6"), v2_bundle(6), &BUNDLE_OPTIONS)).await?;
    assert_eq!(error_of(&full).0, "resource-constraint", "every bundle belongs to a listed device");
    Ok(())
}

/// Clients publish a new device's bundle before listing the device. A bundle published moments
/// ago is not taken for an abandoned one, even when it is the only unlisted bundle left.
#[tokio::test]
async fn a_new_devices_bundle_survives_until_it_is_listed() -> anyhow::Result<()> {
    let s = server(&["alice"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    publish_legacy(&mut alice, 1, &[1]).await?;
    ok(&alice.iq_set(None, publish(&legacy_bundles(2), Some("current"), legacy_bundle(2), &OPEN)).await?)?;
    s.srv.db.write(|t| t.execute("UPDATE pep_items SET updated = 0 WHERE user = 'alice' AND node LIKE '%bundles:2'", [])).await?;
    filler_nodes(&s, "alice", MAX_NODES - 3).await?;

    // Device 5 starts: its bundle takes the abandoned device 2's place.
    ok(&alice.iq_set(None, publish(&legacy_bundles(5), Some("current"), legacy_bundle(5), &OPEN)).await?)?;
    let gone = alice.iq_get(None, items(&legacy_bundles(2), &[], None)).await?;
    assert_eq!(error_of(&gone).0, "item-not-found");

    // Before it lists itself, another node can't push its bundle out.
    let full = alice.iq_set(None, create("urn:example:notes")).await?;
    assert_eq!(error_of(&full), ("not-allowed".into(), "max-nodes-exceeded".into()));
    ok(&alice.iq_set(None, publish(LEGACY_DEVICES, Some("current"), legacy_list(&[1, 5]), &OPEN)).await?)?;
    assert_eq!(result_items(&alice.iq_get(None, items(&legacy_bundles(5), &[], None)).await?)?.len(), 1);
    Ok(())
}

/// An OMEMO 2 bundles node set to keep fewer bundles than the server allows still never drops
/// a listed device's bundle for a new one: the publish is refused until a device leaves the
/// list, and then the bundle it left behind makes room, with a retraction.
#[tokio::test]
async fn a_small_bundles_node_never_pushes_out_a_listed_device() -> anyhow::Result<()> {
    const TWO: [(&str, &str); 2] = [("pubsub#access_model", "open"), ("pubsub#max_items", "2")];
    let s = server(&["alice", "bob"]).await?;
    s.make_contacts("alice", "bob").await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "desk", &[]).await?;
    for id in [1u32, 2] {
        ok(&alice.iq_set(None, publish(V2_BUNDLES, Some(&id.to_string()), v2_bundle(id as u8), &TWO)).await?)?;
    }
    ok(&alice.iq_set(None, publish(V2_DEVICES, Some("current"), v2_list(&[(1, None), (2, None)]), &OPEN)).await?)?;
    ok(&bob.iq_set(Some(&jid("alice")), subscribe(V2_BUNDLES, &jid("bob"))).await?)?;
    bob.pump(SETTLE).await?;

    let bundle_ids = |r: &Element| -> anyhow::Result<Vec<String>> {
        Ok(result_items(r)?.iter().filter_map(|i| i.attr("id")).map(String::from).collect())
    };
    let full = alice.iq_set(None, publish(V2_BUNDLES, Some("3"), v2_bundle(3), &TWO)).await?;
    assert_eq!(error_of(&full).0, "resource-constraint", "both bundles belong to listed devices");
    assert_eq!(bundle_ids(&bob.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &[], None)).await?)?, ["1", "2"]);

    // Device 2 leaves the list. Its bundle was updated moments ago, so it still waits.
    ok(&alice.iq_set(None, publish(V2_DEVICES, Some("current"), v2_list(&[(1, None)]), &OPEN)).await?)?;
    let full = alice.iq_set(None, publish(V2_BUNDLES, Some("3"), v2_bundle(3), &TWO)).await?;
    assert_eq!(error_of(&full).0, "resource-constraint");

    s.srv.db.write(|t| t.execute("UPDATE pep_items SET updated = 0 WHERE user = 'alice' AND id = '2'", [])).await?;
    ok(&alice.iq_set(None, publish(V2_BUNDLES, Some("3"), v2_bundle(3), &TWO)).await?)?;
    let retract = |e: &Element| {
        e.get_child("event", ns::PUBSUB_EVENT)
            .and_then(|ev| ev.get_child("items", ns::PUBSUB_EVENT))
            .filter(|i| i.attr("node") == Some(V2_BUNDLES))
            .and_then(|i| i.get_child("retract", ns::PUBSUB_EVENT))
            .and_then(|r| r.attr("id"))
            .map(String::from)
    };
    let m = bob.expect(|e| retract(e).is_some()).await?;
    assert_eq!(retract(&m).as_deref(), Some("2"));
    assert_eq!(bundle_ids(&bob.iq_get(Some(&jid("alice")), items(V2_BUNDLES, &[], None)).await?)?, ["1", "3"]);
    Ok(())
}

/// Body-less OMEMO messages count as messages in a room, so a flood of them, real or junk, is
/// held to the message rate (and refused with an error) rather than the cheaper chat-state one.
#[tokio::test]
async fn a_flood_of_bodyless_encrypted_messages_meets_the_message_rate_limit() -> anyhow::Result<()> {
    const FLOOD: usize = 60;
    let s = server(&["alice", "bob"]).await?;
    let mut alice = online(&s, "alice", "phone", &[]).await?;
    let mut bob = online(&s, "bob", "desk", &[]).await?;
    let room = "flood@rooms.quark.test";
    for (c, nick) in [(&mut alice, "alice"), (&mut bob, "bob")] {
        c.send(&presence(Some(&format!("{room}/{nick}")), None).child(Element::new("x", ns::MUC))).await?;
        c.expect(|e| e.name() == "presence" && e.attr("from") == Some(&format!("{room}/{nick}"))).await?;
        if nick == "alice" {
            let instant = Element::new("x", ns::DATA_FORMS).attr_set("type", "submit");
            ok(&c.iq_set(Some(room), Element::new("query", "http://jabber.org/protocol/muc#owner").child(instant)).await?)?;
        }
    }
    alice.pump(SETTLE).await?;
    bob.pump(SETTLE).await?;
    for i in 0..FLOOD {
        let m = if i % 2 == 0 {
            encrypted(room, "groupchat")
        } else {
            Element::new("message", ns::CLIENT).attr_set("to", room).attr_set("type", "groupchat").child(Element::new("encrypted", V2))
        };
        alice.send(&m).await?;
    }
    let (mut refused, mut relayed) = (0, 0);
    while let Some(e) = alice.recv_within(Duration::from_secs(2)).await? {
        if e.name() != "message" {
            continue;
        }
        if e.attr("type") == Some("error") {
            assert_eq!(error_of(&e).0, "resource-constraint");
            refused += 1;
        } else if has_encrypted(&e) {
            relayed += 1;
        }
    }
    assert_eq!(refused + relayed, FLOOD);
    assert!(refused >= FLOOD / 4, "{refused} of {FLOOD} refused; at a chat state's cost all would pass");
    let mut seen = 0;
    while let Some(e) = bob.recv_within(QUIET).await? {
        seen += usize::from(e.name() == "message" && has_encrypted(&e));
    }
    assert_eq!(seen, relayed);
    Ok(())
}
