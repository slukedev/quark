//! OMEMO keys as PEP keeps them (XEP-0384): legacy 0.3 (`eu.siacs.conversations.axolotl`, one
//! bundle node per device) and OMEMO 2 (`urn:xmpp:omemo:2`, one bundle item per device). The
//! admin API lists an account's devices with their identity key fingerprints, and removes a
//! device the way a client would: a new device list without it, and its bundles gone.

use std::collections::{BTreeMap, HashMap, HashSet};

use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use base64::Engine;
use quark_core::{ns, Element};
use rusqlite::Connection;

use super::config::NodeConfig;
use super::iq::Published;
use super::store::{self, Deleted, Item, Owner};
use crate::db::params;

pub const LEGACY_DEVICES: &str = "eu.siacs.conversations.axolotl.devicelist";
pub const LEGACY_BUNDLES: &str = "eu.siacs.conversations.axolotl.bundles:";
pub const V2: &str = "urn:xmpp:omemo:2";
pub const V2_DEVICES: &str = "urn:xmpp:omemo:2:devices";
pub const V2_BUNDLES: &str = "urn:xmpp:omemo:2:bundles";

/// Longest device label passed on; the rest is cut.
const MAX_LABEL: usize = 128;

/// Clients differ on padding, and some wrap long keys.
const B64: GeneralPurpose =
    GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent));

/// One device, as the account's device lists and bundles describe it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: u32,
    pub label: Option<String>,
    pub legacy: bool,
    pub v2: bool,
    /// The identity key, 32 bytes as lowercase hex.
    pub fingerprint: Option<String>,
    /// When its bundle (or, without one, the device list) was last published, in ms.
    pub updated: Option<i64>,
}

/// Whether a label character is kept: no control characters, and none of the invisible ones
/// that reorder or hide text, so a label can't pass for another device's in the dashboard.
fn shown(c: char) -> bool {
    !c.is_control()
        && !matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

fn device_id(d: &Element) -> Option<u32> {
    d.attr("id")?.trim().parse::<u32>().ok().filter(|&id| id > 0)
}

/// The device ids (and OMEMO 2 labels) in a device list payload.
fn listed(list: &Element) -> Vec<(u32, Option<String>)> {
    let child_ns = if list.is("list", ns::OMEMO) {
        ns::OMEMO
    } else if list.is("devices", V2) {
        V2
    } else {
        return Vec::new();
    };
    list.children()
        .filter(|d| d.is("device", child_ns))
        .filter_map(|d| {
            let label = (child_ns == V2)
                .then(|| d.attr("label"))
                .flatten()
                .map(|l| l.trim().chars().filter(|c| shown(*c)).take(MAX_LABEL).collect::<String>().trim().to_string())
                .filter(|l| !l.is_empty());
            Some((device_id(d)?, label))
        })
        .collect()
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let t: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    B64.decode(t).ok()
}

/// A legacy bundle's identity key: a Curve25519 key with its 0x05 type byte, which is dropped.
pub fn legacy_fingerprint(bundle: &Element) -> Option<String> {
    if !bundle.is("bundle", ns::OMEMO) {
        return None;
    }
    let raw = decode(&bundle.child_text("identityKey", ns::OMEMO)?)?;
    let key = match raw.as_slice() {
        [0x05, key @ ..] if key.len() == 32 => key,
        key if key.len() == 32 => key,
        _ => return None,
    };
    Some(hex::encode(key))
}

/// An OMEMO 2 bundle's identity key: 32 bytes of Ed25519.
pub fn v2_fingerprint(bundle: &Element) -> Option<String> {
    if !bundle.is("bundle", V2) {
        return None;
    }
    let raw = decode(&bundle.child_text("ik", V2)?)?;
    (raw.len() == 32).then(|| hex::encode(raw))
}

fn fingerprint(it: Option<&Item>, f: fn(&Element) -> Option<String>) -> Option<String> {
    f(&it?.payload()?)
}

/// The device ids listed in `node`'s last item (none without one). None when that item isn't a
/// device list: then no device can be told to be unlisted, and nothing is evicted.
fn listed_ids(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<Option<HashSet<u32>>> {
    let Some(it) = store::last_item(c, o, node)? else { return Ok(Some(HashSet::new())) };
    let Some(list) = it.payload().filter(|l| l.is("list", ns::OMEMO) || l.is("devices", V2)) else { return Ok(None) };
    Ok(Some(listed(&list).into_iter().map(|(id, _)| id).collect()))
}

/// The newest item of each node whose name is `prefix` and then one of `suffixes`, by suffix.
/// One indexed query, however many devices the lists name.
fn last_items_of(c: &Connection, o: &Owner, prefix: &str, suffixes: &[String]) -> rusqlite::Result<HashMap<String, Item>> {
    let wanted = serde_json::to_string(suffixes).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let mut st = c.prepare_cached(
        "SELECT w.value, i.id, i.publisher, i.xml, i.updated FROM json_each(?4) w
         JOIN pep_items i ON i.host = ?1 AND i.user = ?2 AND i.node = ?3 || w.value
            AND i.seq = (SELECT MAX(seq) FROM pep_items m WHERE m.host = i.host AND m.user = i.user AND m.node = i.node)",
    )?;
    let rows = st.query_map(params![o.host, o.user, prefix, wanted], |r| {
        Ok((r.get::<_, String>(0)?, Item { id: r.get(1)?, publisher: r.get(2)?, xml: r.get(3)?, updated: r.get(4)? }))
    })?;
    rows.collect()
}

/// The items of `node` with these ids, by id.
fn items_of(c: &Connection, o: &Owner, node: &str, ids: &[String]) -> rusqlite::Result<HashMap<String, Item>> {
    let wanted = serde_json::to_string(ids).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let mut st = c.prepare_cached(
        "SELECT i.id, i.publisher, i.xml, i.updated FROM json_each(?4) w
         JOIN pep_items i ON i.host = ?1 AND i.user = ?2 AND i.node = ?3 AND i.id = w.value",
    )?;
    let rows = st.query_map(params![o.host, o.user, node, wanted], |r| {
        Ok(Item { id: r.get(0)?, publisher: r.get(1)?, xml: r.get(2)?, updated: r.get(3)? })
    })?;
    rows.map(|r| r.map(|it| (it.id.clone(), it))).collect()
}

/// The devices in either device list, by id.
pub fn devices(c: &Connection, o: &Owner) -> rusqlite::Result<Vec<Device>> {
    let mut found: BTreeMap<u32, Device> = BTreeMap::new();
    let mut list_updated = None;
    for node in [LEGACY_DEVICES, V2_DEVICES] {
        let Some(it) = store::last_item(c, o, node)? else { continue };
        list_updated = list_updated.max(Some(it.updated));
        for (id, label) in it.payload().as_ref().map(listed).unwrap_or_default() {
            let d = found.entry(id).or_insert(Device { id, label: None, legacy: false, v2: false, fingerprint: None, updated: None });
            if node == LEGACY_DEVICES {
                d.legacy = true;
            } else {
                d.v2 = true;
                d.label = label;
            }
        }
    }
    let ids: Vec<String> = found.keys().map(u32::to_string).collect();
    let v2 = items_of(c, o, V2_BUNDLES, &ids)?;
    let legacy = last_items_of(c, o, LEGACY_BUNDLES, &ids)?;
    for (d, key) in found.values_mut().zip(&ids) {
        let (v2, legacy) = (v2.get(key), legacy.get(key));
        d.fingerprint = fingerprint(v2, v2_fingerprint).or_else(|| fingerprint(legacy, legacy_fingerprint));
        d.updated = v2.into_iter().chain(legacy).map(|i| i.updated).max().or(list_updated);
    }
    let mut out: Vec<Device> = found.into_values().collect();
    // Newest first; devices without a time last.
    out.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.id.cmp(&b.id)));
    Ok(out)
}

/// What removing a device changed, for the notifications.
pub struct Removal {
    /// Device lists republished without it.
    pub lists: Vec<Published>,
    /// The OMEMO 2 bundles node, when its item for the device was retracted.
    pub v2_bundle: Option<NodeConfig>,
    /// Its legacy bundle node, deleted.
    pub legacy_bundle: Option<Deleted>,
}

impl Removal {
    pub fn changed(&self) -> bool {
        !self.lists.is_empty() || self.v2_bundle.is_some() || self.legacy_bundle.is_some()
    }
}

/// Takes device `id` out of both device lists and deletes its bundles, in the one transaction
/// it is called in: a client publishing a device list at the same moment lands wholly before
/// or after, never half way.
pub fn remove(c: &Connection, o: &Owner, id: u32) -> rusqlite::Result<Removal> {
    let mut lists = Vec::new();
    for node in [LEGACY_DEVICES, V2_DEVICES] {
        let (Some(cfg), Some(it)) = (store::node(c, o, node)?, store::last_item(c, o, node)?) else { continue };
        let Some(mut list) = it.payload() else { continue };
        if !listed(&list).iter().any(|(d, _)| *d == id) {
            continue;
        }
        list.remove_children(|d| d.name() == "device" && device_id(d) == Some(id));
        let item = Item { id: it.id, publisher: Some(o.jid().to_string()), xml: list.to_xml(), updated: quark_core::time::now_ms() };
        let trimmed = store::put_item(c, o, node, &item, cfg.keep())?;
        lists.push(Published { node: node.to_string(), cfg, item, trimmed, evicted: None });
    }
    let v2_bundle = match store::node(c, o, V2_BUNDLES)? {
        Some(cfg) if store::retract(c, o, V2_BUNDLES, &id.to_string())? => Some(cfg),
        _ => None,
    };
    let legacy_bundle = store::delete_noting(c, o, &legacy_bundle_node(id))?;
    Ok(Removal { lists, v2_bundle, legacy_bundle })
}

pub fn legacy_bundle_node(id: u32) -> String {
    format!("{LEGACY_BUNDLES}{id}")
}

/// Whether a bundle's device id (a node name's or item id's suffix) is one of `listed`.
fn in_list(listed: &HashSet<u32>, id: &str) -> bool {
    id.parse::<u32>().is_ok_and(|id| listed.contains(&id))
}

/// How long a bundle of an unlisted device is safe from eviction: clients publish the bundle
/// first and then add the device to the list, and a bundle evicted in between leaves the
/// device listed without keys.
const FRESH_MS: i64 = 10 * 60 * 1000;

/// Whether a bundle last updated `at` may make room: its device isn't listed, and not recently.
fn stale(listed: &HashSet<u32>, id: &str, at: i64, now: i64) -> bool {
    !in_list(listed, id) && at <= now - FRESH_MS
}

/// Makes room for a new node at the node limit: deletes the legacy bundle node updated longest
/// ago whose device the legacy device list no longer names (left behind by a reinstalled app,
/// since legacy OMEMO has one node per device). None when every one is in use.
pub fn evict_legacy_bundle(c: &Connection, o: &Owner) -> rusqlite::Result<Option<Deleted>> {
    let Some(listed) = listed_ids(c, o, LEGACY_DEVICES)? else { return Ok(None) };
    // Every name with the prefix sorts between it and the prefix with its last byte (':') + 1.
    let end = format!("{};", LEGACY_BUNDLES.trim_end_matches(':'));
    let mut st = c.prepare_cached(
        "SELECT node, at FROM (
            SELECT n.node, COALESCE((SELECT MAX(updated) FROM pep_items i WHERE i.host = n.host AND i.user = n.user AND i.node = n.node),
                n.created) AS at
            FROM pep_nodes n WHERE n.host = ?1 AND n.user = ?2 AND n.node > ?3 AND n.node < ?4)
         ORDER BY at, node",
    )?;
    let nodes = st.query_map(params![o.host, o.user, LEGACY_BUNDLES, end], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let now = quark_core::time::now_ms();
    let mut found = None;
    for n in nodes {
        let (node, at) = n?;
        if node.strip_prefix(LEGACY_BUNDLES).is_some_and(|id| stale(&listed, id, at, now)) {
            found = Some(node);
            break;
        }
    }
    let Some(node) = found else { return Ok(None) };
    store::delete_noting(c, o, &node)
}

/// Makes room in the full OMEMO 2 bundles node: retracts its oldest item whose device the
/// OMEMO 2 device list no longer names. None when every one is in use.
pub fn evict_v2_bundle(c: &Connection, o: &Owner) -> rusqlite::Result<Option<String>> {
    let Some(listed) = listed_ids(c, o, V2_DEVICES)? else { return Ok(None) };
    let mut st = c.prepare_cached("SELECT id, updated FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 ORDER BY seq")?;
    let now = quark_core::time::now_ms();
    let mut found = None;
    for r in st.query_map(params![o.host, o.user, V2_BUNDLES], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
        let (id, at) = r?;
        if stale(&listed, &id, at, now) {
            found = Some(id);
            break;
        }
    }
    let Some(id) = found else { return Ok(None) };
    store::retract(c, o, V2_BUNDLES, &id)?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(xml: &str) -> Element {
        Element::parse(xml).unwrap()
    }

    fn legacy(key: &str) -> Element {
        el(&format!("<bundle xmlns='eu.siacs.conversations.axolotl'><signedPreKeyPublic signedPreKeyId='1'>AAAA</signedPreKeyPublic><identityKey>{key}</identityKey></bundle>"))
    }

    fn v2(key: &str) -> Element {
        el(&format!("<bundle xmlns='urn:xmpp:omemo:2'><spk id='1'>AAAA</spk><ik>{key}</ik></bundle>"))
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn legacy_fingerprints_drop_the_key_type_byte() {
        let mut key = vec![0x05];
        key.extend(1..=32u8);
        let want = hex::encode((1..=32u8).collect::<Vec<_>>());
        assert_eq!(legacy_fingerprint(&legacy(&b64(&key))), Some(want.clone()));
        assert_eq!(legacy_fingerprint(&legacy(&b64(&key[1..]))), Some(want.clone()), "a bare 32-byte key is taken as is");
        let wrapped: String = b64(&key).chars().enumerate().flat_map(|(i, c)| if i == 20 { vec!['\n', ' ', c] } else { vec![c] }).collect();
        assert_eq!(legacy_fingerprint(&legacy(&wrapped)), Some(want.clone()), "whitespace inside is ignored");
        assert_eq!(legacy_fingerprint(&legacy(b64(&key).trim_end_matches('='))), Some(want), "padding is optional");
    }

    #[test]
    fn legacy_fingerprints_refuse_wrong_keys() {
        let mut wrong_type = vec![0x07];
        wrong_type.extend([1u8; 32]);
        assert_eq!(legacy_fingerprint(&legacy(&b64(&wrong_type))), None);
        assert_eq!(legacy_fingerprint(&legacy(&b64(&[5u8; 20]))), None, "too short");
        assert_eq!(legacy_fingerprint(&legacy(&b64(&[5u8; 40]))), None, "too long");
        assert_eq!(legacy_fingerprint(&legacy("not*base64!")), None);
        assert_eq!(legacy_fingerprint(&legacy("")), None);
        assert_eq!(legacy_fingerprint(&el("<bundle xmlns='eu.siacs.conversations.axolotl'/>")), None, "no identity key");
        assert_eq!(legacy_fingerprint(&v2(&b64(&[1u8; 32]))), None, "an OMEMO 2 bundle isn't a legacy one");
    }

    #[test]
    fn v2_fingerprints_are_the_raw_identity_key() {
        assert_eq!(v2_fingerprint(&v2(&b64(&[0xab; 32]))), Some("ab".repeat(32)));
        let mut typed = vec![0x05];
        typed.extend([0xab; 32]);
        assert_eq!(v2_fingerprint(&v2(&b64(&typed))), None, "33 bytes is not an Ed25519 key");
        assert_eq!(v2_fingerprint(&v2(&b64(&[1u8; 31]))), None);
        assert_eq!(v2_fingerprint(&v2("%%%")), None);
        assert_eq!(v2_fingerprint(&el("<bundle xmlns='urn:xmpp:omemo:2'><spk id='1'>AAAA</spk></bundle>")), None, "no ik");
        assert_eq!(v2_fingerprint(&legacy(&b64(&[1u8; 32]))), None);
    }

    #[test]
    fn device_lists_give_valid_ids_and_v2_labels() {
        let l = el("<list xmlns='eu.siacs.conversations.axolotl'><device id='1'/><device id='0'/><device id='-4'/><device id='x'/><device/><device id='4294967296'/><device id=' 77 ' label='ignored'/></list>");
        assert_eq!(listed(&l), vec![(1, None), (77, None)]);
        let d = el("<devices xmlns='urn:xmpp:omemo:2'><device id='4294967295' label=' Conversations on Pixel '/><device id='9' label=''/><other id='5'/></devices>");
        assert_eq!(listed(&d), vec![(u32::MAX, Some("Conversations on Pixel".into())), (9, None)]);
        assert!(listed(&el("<list xmlns='urn:xmpp:omemo:2'><device id='1'/></list>")).is_empty(), "wrong namespace");
    }

    fn db() -> (crate::db::Db, Owner) {
        let db = crate::db::Db::memory().unwrap();
        db.write_blocking(|t| {
            t.execute_batch("CREATE TABLE accounts (host TEXT NOT NULL, user TEXT NOT NULL, PRIMARY KEY (host, user)); INSERT INTO accounts VALUES ('h', 'u');")
        })
        .unwrap();
        db.migrate(&[&store::MIGRATION]).unwrap();
        (db, Owner { host: "h".into(), user: "u".into() })
    }

    fn put(c: &Connection, o: &Owner, node: &str, id: &str, xml: &str, at: i64) {
        if store::node(c, o, node).unwrap().is_none() {
            store::create(c, o, node, &super::super::config::defaults_for(node)).unwrap();
        }
        let it = Item { id: id.into(), publisher: None, xml: xml.into(), updated: at };
        store::put_item(c, o, node, &it, super::super::config::defaults_for(node).keep()).unwrap();
    }

    #[test]
    fn devices_merge_both_lists_and_removal_takes_them_out_of_both() {
        let (db, o) = db();
        let ik = b64(&[7u8; 32]);
        db.write_blocking(|t| {
            put(
                t,
                &o,
                LEGACY_DEVICES,
                "current",
                "<list xmlns='eu.siacs.conversations.axolotl'><device id='1'/><device id='2'/></list>",
                10,
            );
            put(
                t,
                &o,
                V2_DEVICES,
                "current",
                "<devices xmlns='urn:xmpp:omemo:2'><device id='2' label='Phone'/><device id='3'/></devices>",
                20,
            );
            put(t, &o, V2_BUNDLES, "2", &format!("<bundle xmlns='urn:xmpp:omemo:2'><ik>{ik}</ik></bundle>"), 30);
            put(
                t,
                &o,
                &legacy_bundle_node(2),
                "current",
                "<bundle xmlns='eu.siacs.conversations.axolotl'><identityKey>broken</identityKey></bundle>",
                40,
            );
            put(
                t,
                &o,
                &legacy_bundle_node(1),
                "current",
                "<bundle xmlns='eu.siacs.conversations.axolotl'><identityKey>broken</identityKey></bundle>",
                5,
            );
            let got = devices(t, &o)?;
            assert_eq!(got.iter().map(|d| (d.id, d.updated)).collect::<Vec<_>>(), [(2, Some(40)), (3, Some(20)), (1, Some(5))]);
            assert_eq!((got[0].legacy, got[0].v2, got[0].label.as_deref()), (true, true, Some("Phone")));
            assert_eq!(got[0].fingerprint, Some("07".repeat(32)), "the OMEMO 2 key wins");
            assert_eq!((got[1].legacy, got[1].v2, got[1].fingerprint.as_deref()), (false, true, None));
            assert_eq!(
                (got[2].legacy, got[2].v2, got[2].fingerprint.as_deref()),
                (true, false, None),
                "an undecodable key is no fingerprint"
            );

            let r = remove(t, &o, 2)?;
            assert!(r.changed() && r.legacy_bundle.is_some() && r.v2_bundle.is_some());
            assert_eq!(
                r.lists.iter().map(|p| (p.node.as_str(), p.item.id.as_str())).collect::<Vec<_>>(),
                [(LEGACY_DEVICES, "current"), (V2_DEVICES, "current")]
            );
            assert_eq!(devices(t, &o)?.iter().map(|d| d.id).collect::<Vec<_>>(), [3, 1]);
            assert!(store::node(t, &o, &legacy_bundle_node(2))?.is_none());
            assert!(items_of(t, &o, V2_BUNDLES, &["2".into()])?.is_empty());
            assert!(!remove(t, &o, 2)?.changed(), "removing it again changes nothing");
            assert!(!remove(t, &o, 99)?.changed());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn labels_lose_characters_that_hide_or_reorder_text() {
        let d = el("<devices xmlns='urn:xmpp:omemo:2'><device id='1' label=' \u{200B} Pho\u{202E}ne\u{2066}\u{FEFF} '/><device id='2' label='\u{200F}\u{2060}'/></devices>");
        assert_eq!(listed(&d), vec![(1, Some("Phone".into())), (2, None)]);
        let d = el("<devices xmlns='urn:xmpp:omemo:2'><device id='1' label='\u{061C}Lap\u{00AD}top\u{E0041}\u{E0042}\u{2028}\u{3164}'/><device id='2' label='\u{115F}\u{180E}\u{FFA0}\u{034F}'/></devices>");
        assert_eq!(listed(&d), vec![(1, Some("Laptop".into())), (2, None)], "Arabic marks, soft hyphens, tags and fillers too");
        let long = format!("<devices xmlns='urn:xmpp:omemo:2'><device id='1' label='{}'/></devices>", "\u{200B}a".repeat(1000));
        assert_eq!(listed(&el(&long))[0].1.as_deref().map(|l| l.chars().count()), Some(MAX_LABEL));
    }

    #[test]
    fn devices_are_listed_with_bounded_queries_for_a_thousand_bundles() {
        let (db, o) = db();
        let ik = b64(&[1u8; 32]);
        db.write_blocking(|t| {
            let ids: Vec<u32> = (1..=1000).collect();
            let list: String = ids.iter().map(|i| format!("<device id='{i}'/>")).collect();
            put(t, &o, V2_DEVICES, "current", &format!("<devices xmlns='urn:xmpp:omemo:2'>{list}</devices>"), 1);
            put(t, &o, LEGACY_DEVICES, "current", &format!("<list xmlns='eu.siacs.conversations.axolotl'>{list}</list>"), 1);
            for &i in &ids {
                put(
                    t,
                    &o,
                    V2_BUNDLES,
                    &i.to_string(),
                    &format!("<bundle xmlns='urn:xmpp:omemo:2'><ik>{ik}</ik></bundle>"),
                    i64::from(i) + 10,
                );
            }
            for &i in ids.iter().take(500) {
                put(t, &o, &legacy_bundle_node(i), "current", "<bundle xmlns='eu.siacs.conversations.axolotl'/>", 5_000 + i64::from(i));
            }
            let started = std::time::Instant::now();
            let got = devices(t, &o)?;
            assert!(started.elapsed() < std::time::Duration::from_secs(2), "took {:?}", started.elapsed());
            assert_eq!(got.len(), 1000);
            assert_eq!((got[0].id, got[0].updated), (500, Some(5_500)), "the legacy bundle is newer");
            assert_eq!((got[999].id, got[999].updated), (501, Some(511)));
            assert!(got.iter().all(|d| d.legacy && d.v2 && d.fingerprint.as_deref() == Some("01".repeat(32).as_str())));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_stalest_unlisted_legacy_bundle_node_is_evicted_first() {
        let (db, o) = db();
        db.write_blocking(|t| {
            put(t, &o, LEGACY_DEVICES, "current", "<list xmlns='eu.siacs.conversations.axolotl'><device id='1'/></list>", 1);
            put(t, &o, &legacy_bundle_node(1), "current", "<bundle xmlns='eu.siacs.conversations.axolotl'/>", 1);
            put(t, &o, &legacy_bundle_node(2), "current", "<bundle xmlns='eu.siacs.conversations.axolotl'/>", 30);
            put(t, &o, &legacy_bundle_node(3), "current", "<bundle xmlns='eu.siacs.conversations.axolotl'/>", 20);
            put(t, &o, "eu.siacs.conversations.axolotl.bundlesX", "current", "<x xmlns='y'/>", 0);
            put(t, &o, "urn:xmpp:avatar:metadata", "current", "<x xmlns='y'/>", 0);
            store::subscribe(t, &o, &legacy_bundle_node(3), "bob@h/phone")?;
            let gone = evict_legacy_bundle(t, &o)?.expect("one to evict");
            assert_eq!(
                (gone.node.as_str(), gone.subs.as_slice()),
                (legacy_bundle_node(3).as_str(), ["bob@h/phone".to_string()].as_slice())
            );
            assert!(store::node(t, &o, &legacy_bundle_node(3))?.is_none());
            assert_eq!(evict_legacy_bundle(t, &o)?.map(|d| d.node), Some(legacy_bundle_node(2)));
            assert!(evict_legacy_bundle(t, &o)?.is_none(), "device 1 is listed; other nodes are never touched");
            assert!(store::node(t, &o, &legacy_bundle_node(1))?.is_some());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_oldest_unlisted_v2_bundle_is_evicted_first() {
        let (db, o) = db();
        db.write_blocking(|t| {
            put(t, &o, V2_DEVICES, "current", "<devices xmlns='urn:xmpp:omemo:2'><device id='1'/><device id='3'/></devices>", 1);
            for id in ["1", "2", "3", "4"] {
                put(t, &o, V2_BUNDLES, id, "<bundle xmlns='urn:xmpp:omemo:2'/>", 1);
            }
            assert_eq!(evict_v2_bundle(t, &o)?.as_deref(), Some("2"));
            assert_eq!(evict_v2_bundle(t, &o)?.as_deref(), Some("4"));
            assert_eq!(evict_v2_bundle(t, &o)?, None);
            assert_eq!(store::item_ids(t, &o, V2_BUNDLES, i64::MIN)?, ["1", "3"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_bundle_published_moments_ago_waits_for_its_device_to_be_listed() {
        let (db, o) = db();
        let now = quark_core::time::now_ms();
        db.write_blocking(|t| {
            put(t, &o, V2_DEVICES, "current", "<devices xmlns='urn:xmpp:omemo:2'><device id='1'/></devices>", 1);
            put(t, &o, V2_BUNDLES, "1", "<bundle xmlns='urn:xmpp:omemo:2'/>", 1);
            put(t, &o, V2_BUNDLES, "2", "<bundle xmlns='urn:xmpp:omemo:2'/>", now - 1000);
            put(t, &o, V2_BUNDLES, "3", "<bundle xmlns='urn:xmpp:omemo:2'/>", now - FRESH_MS - 1);
            assert_eq!(evict_v2_bundle(t, &o)?.as_deref(), Some("3"), "2 is older in the node but was just republished");
            assert_eq!(evict_v2_bundle(t, &o)?, None);

            put(t, &o, LEGACY_DEVICES, "current", "<list xmlns='eu.siacs.conversations.axolotl'/>", 1);
            put(t, &o, &legacy_bundle_node(7), "current", "<bundle xmlns='eu.siacs.conversations.axolotl'/>", now - 5);
            assert!(evict_legacy_bundle(t, &o)?.is_none());
            put(t, &o, &legacy_bundle_node(8), "current", "<bundle xmlns='eu.siacs.conversations.axolotl'/>", now - FRESH_MS);
            assert_eq!(evict_legacy_bundle(t, &o)?.map(|d| d.node), Some(legacy_bundle_node(8)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn nothing_is_evicted_when_the_device_list_is_unreadable() {
        let (db, o) = db();
        db.write_blocking(|t| {
            put(t, &o, V2_DEVICES, "current", "<junk xmlns='urn:example'/>", 1);
            put(t, &o, V2_BUNDLES, "1", "<bundle xmlns='urn:xmpp:omemo:2'/>", 1);
            put(t, &o, LEGACY_DEVICES, "current", "<list xmlns='urn:xmpp:omemo:2'><device id='2'/></list>", 1);
            put(t, &o, &legacy_bundle_node(1), "current", "<bundle xmlns='eu.siacs.conversations.axolotl'/>", 1);
            assert_eq!(evict_v2_bundle(t, &o)?, None);
            assert!(evict_legacy_bundle(t, &o)?.is_none());

            // Without any device list at all, every bundle is left over.
            store::delete(t, &o, V2_DEVICES)?;
            store::delete(t, &o, LEGACY_DEVICES)?;
            assert_eq!(evict_v2_bundle(t, &o)?.as_deref(), Some("1"));
            assert_eq!(evict_legacy_bundle(t, &o)?.map(|d| d.node), Some(legacy_bundle_node(1)));
            Ok(())
        })
        .unwrap();
    }
}
