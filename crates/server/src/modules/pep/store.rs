//! PEP storage: nodes, items, affiliations and explicit subscriptions, per account. Everything
//! here is synchronous and runs inside `db.read`/`db.write` closures, so one request is one trip
//! to a blocking thread.

use quark_core::{Element, Jid};
use rusqlite::Connection;

use super::config::{defaults_for, ItemReply, NodeConfig};
use crate::db::{params, Migration, OptionalExtension};

pub static MIGRATION: Migration = Migration {
    module: "pep",
    steps: &[
        "CREATE TABLE pep_nodes (
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        node TEXT NOT NULL,
        -- NodeConfig as JSON.
        config TEXT NOT NULL,
        created INTEGER NOT NULL,
        PRIMARY KEY (host, user, node),
        FOREIGN KEY (host, user) REFERENCES accounts(host, user) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE TABLE pep_items (
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        node TEXT NOT NULL,
        id TEXT NOT NULL,
        -- Publish order within the node; republishing an id moves it to the end.
        seq INTEGER NOT NULL,
        publisher TEXT,
        -- The item's payload element.
        xml TEXT NOT NULL,
        updated INTEGER NOT NULL,
        PRIMARY KEY (host, user, node, id),
        FOREIGN KEY (host, user, node) REFERENCES pep_nodes(host, user, node) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE INDEX pep_items_seq ON pep_items (host, user, node, seq);
    CREATE TABLE pep_affiliations (
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        node TEXT NOT NULL,
        jid TEXT NOT NULL,
        affiliation TEXT NOT NULL,
        PRIMARY KEY (host, user, node, jid),
        FOREIGN KEY (host, user, node) REFERENCES pep_nodes(host, user, node) ON DELETE CASCADE
    ) WITHOUT ROWID;
    CREATE TABLE pep_subscriptions (
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        node TEXT NOT NULL,
        jid TEXT NOT NULL,
        PRIMARY KEY (host, user, node, jid),
        FOREIGN KEY (host, user, node) REFERENCES pep_nodes(host, user, node) ON DELETE CASCADE
    ) WITHOUT ROWID;",
        // Each publish checks the account's total; summed from this index, without reading
        // every payload the account keeps.
        "CREATE INDEX pep_items_bytes ON pep_items (host, user, LENGTH(CAST(xml AS BLOB)));",
        // What others published to the account's open nodes, summed per publisher like the
        // account's total; and the nodes whose items expire, for the sweep.
        "CREATE INDEX pep_items_publisher ON pep_items (host, user, publisher, LENGTH(CAST(xml AS BLOB)));
    CREATE INDEX pep_nodes_expiring ON pep_nodes (host, user, node) WHERE json_extract(config, '$.item_expire') IS NOT NULL;",
        // New defaults for nodes made under the old ones: the legacy bookmarks document goes to
        // the owner's devices as they come online, and the avatar data node keeps more than
        // one image (config::defaults_for, AVATAR_DATA_ITEMS as it was then). A value a client
        // chose is indistinguishable from the old default and changes too; a client that wants
        // it back says so in publish-options (Movim asks for one avatar image), finds the
        // precondition unmet, and reconfigures.
        "UPDATE pep_nodes SET config = json_set(config, '$.send_last', 'on_sub_and_presence')
        WHERE node = 'storage:bookmarks' AND json_extract(config, '$.send_last') = 'never';
    UPDATE pep_nodes SET config = json_set(config, '$.max_items', 4)
        WHERE node = 'urn:xmpp:avatar:data' AND json_extract(config, '$.max_items') = 1;",
    ],
};

/// The account a PEP service belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Owner {
    pub host: String,
    pub user: String,
}

impl Owner {
    pub fn of(j: &Jid) -> Option<Owner> {
        Some(Owner { host: j.domain().to_string(), user: j.node()?.to_string() })
    }
    pub fn jid(&self) -> Jid {
        Jid::bare_unchecked(&self.user, &self.host)
    }
}

/// A stored item.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: String,
    pub publisher: Option<String>,
    pub xml: String,
    pub updated: i64,
}

impl Item {
    /// `<item id='…'>payload</item>` in `ns` (pubsub or pubsub#event).
    pub fn to_element(&self, ns: &str, payload: bool) -> Element {
        let mut el = Element::new("item", ns).attr_set("id", self.id.clone()).attr_opt("publisher", self.publisher.clone());
        if payload {
            if let Ok(p) = Element::parse(&self.xml) {
                el.append(p);
            }
        }
        el
    }

    /// The item as others see it, in `ns`: the publisher only when the node says to show it
    /// (`pubsub#itemreply`).
    pub fn shown(&self, ns: &str, cfg: &NodeConfig, payload: bool) -> Element {
        let mut el = self.to_element(ns, payload);
        if cfg.itemreply != ItemReply::Publisher {
            el.remove_attr("publisher");
        }
        el
    }

    pub fn payload(&self) -> Option<Element> {
        Element::parse(&self.xml).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affiliation {
    Owner,
    Publisher,
    Member,
    Outcast,
}

impl Affiliation {
    pub fn as_str(self) -> &'static str {
        match self {
            Affiliation::Owner => "owner",
            Affiliation::Publisher => "publisher",
            Affiliation::Member => "member",
            Affiliation::Outcast => "outcast",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "owner" => Affiliation::Owner,
            "publisher" => Affiliation::Publisher,
            "member" => Affiliation::Member,
            "outcast" => Affiliation::Outcast,
            _ => return None,
        })
    }
}

fn to_json(cfg: &NodeConfig) -> rusqlite::Result<String> {
    serde_json::to_string(cfg).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn from_json(node: &str, json: &str) -> NodeConfig {
    serde_json::from_str(json).unwrap_or_else(|e| {
        tracing::warn!(node, error = %e, "pep: unreadable node configuration, using defaults");
        defaults_for(node)
    })
}

pub fn node(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<Option<NodeConfig>> {
    let mut st = c.prepare_cached("SELECT config FROM pep_nodes WHERE host = ?1 AND user = ?2 AND node = ?3")?;
    let json: Option<String> = st.query_row(params![o.host, o.user, node], |r| r.get(0)).optional()?;
    Ok(json.map(|j| from_json(node, &j)))
}

pub fn nodes(c: &Connection, o: &Owner) -> rusqlite::Result<Vec<(String, NodeConfig)>> {
    let mut st = c.prepare_cached("SELECT node, config FROM pep_nodes WHERE host = ?1 AND user = ?2 ORDER BY node")?;
    let rows = st.query_map(params![o.host, o.user], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for r in rows {
        let (n, j) = r?;
        let cfg = from_json(&n, &j);
        out.push((n, cfg));
    }
    Ok(out)
}

pub fn node_count(c: &Connection, o: &Owner) -> rusqlite::Result<u32> {
    c.prepare_cached("SELECT COUNT(*) FROM pep_nodes WHERE host = ?1 AND user = ?2")?.query_row(params![o.host, o.user], |r| r.get(0))
}

pub fn create(c: &Connection, o: &Owner, node: &str, cfg: &NodeConfig) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT INTO pep_nodes (host, user, node, config, created) VALUES (?1, ?2, ?3, ?4, ?5)")?.execute(params![
        o.host,
        o.user,
        node,
        to_json(cfg)?,
        quark_core::time::now_ms()
    ])?;
    Ok(())
}

/// Saves a node's configuration and drops items past its new limit, returning their ids.
pub fn configure(c: &Connection, o: &Owner, node: &str, cfg: &NodeConfig) -> rusqlite::Result<Vec<String>> {
    c.prepare_cached("UPDATE pep_nodes SET config = ?4 WHERE host = ?1 AND user = ?2 AND node = ?3")?.execute(params![
        o.host,
        o.user,
        node,
        to_json(cfg)?
    ])?;
    trim(c, o, node, cfg.keep())
}

/// Deletes a node with its items, affiliations and subscriptions. False when there was none.
pub fn delete(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<bool> {
    let n =
        c.prepare_cached("DELETE FROM pep_nodes WHERE host = ?1 AND user = ?2 AND node = ?3")?.execute(params![o.host, o.user, node])?;
    Ok(n > 0)
}

/// A deleted node and who could hear of it, read in the same transaction: its affiliations and
/// subscriptions go with it.
#[derive(Debug, Clone)]
pub struct Deleted {
    pub node: String,
    pub cfg: NodeConfig,
    pub affs: Vec<(String, Affiliation)>,
    pub subs: Vec<String>,
}

/// Deletes a node like [`delete`], keeping what the delete notification needs.
pub fn delete_noting(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<Option<Deleted>> {
    let Some(cfg) = self::node(c, o, node)? else { return Ok(None) };
    let (affs, subs) = (affiliations(c, o, node)?, subscribers(c, o, node)?);
    delete(c, o, node)?;
    Ok(Some(Deleted { node: node.to_string(), cfg, affs, subs }))
}

/// Stores an item (replacing one with the same id, which then counts as newest) and keeps only
/// the newest `keep`, returning the ids of those dropped.
pub fn put_item(c: &Connection, o: &Owner, node: &str, it: &Item, keep: u32) -> rusqlite::Result<Vec<String>> {
    let seq: i64 = c
        .prepare_cached("SELECT COALESCE(MAX(seq), 0) + 1 FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3")?
        .query_row(params![o.host, o.user, node], |r| r.get(0))?;
    c.prepare_cached(
        "INSERT INTO pep_items (host, user, node, id, seq, publisher, xml, updated) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(host, user, node, id) DO UPDATE SET seq = excluded.seq, publisher = excluded.publisher, xml = excluded.xml, updated = excluded.updated",
    )?
    .execute(params![o.host, o.user, node, it.id, seq, it.publisher, it.xml, it.updated])?;
    trim(c, o, node, keep)
}

/// Drops all but the newest `keep` items, returning the ids dropped (for retract notifications).
fn trim(c: &Connection, o: &Owner, node: &str, keep: u32) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare_cached(
        "DELETE FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND seq <= (
            SELECT seq FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 ORDER BY seq DESC LIMIT 1 OFFSET ?4)
         RETURNING id",
    )?;
    let rows = st.query_map(params![o.host, o.user, node, keep], |r| r.get(0))?;
    rows.collect()
}

/// How many items updated after `since` a node holds (expired ones don't fill it, though the
/// sweep may not have taken them yet), and whether `id` is one of its items.
pub fn fill(c: &Connection, o: &Owner, node: &str, id: &str, since: i64) -> rusqlite::Result<(u32, bool)> {
    c.prepare_cached(
        "SELECT COALESCE(SUM(updated > ?5), 0), COALESCE(SUM(id = ?4), 0) > 0 FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3",
    )?
    .query_row(params![o.host, o.user, node, id, since], |r| Ok((r.get(0)?, r.get(1)?)))
}

pub fn retract(c: &Connection, o: &Owner, node: &str, id: &str) -> rusqlite::Result<bool> {
    let n = c
        .prepare_cached("DELETE FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND id = ?4")?
        .execute(params![o.host, o.user, node, id])?;
    Ok(n > 0)
}

pub fn purge(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3")?.execute(params![o.host, o.user, node])?;
    Ok(())
}

fn row_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item { id: r.get(0)?, publisher: r.get(1)?, xml: r.get(2)?, updated: r.get(3)? })
}

/// The newest `max` items (all when None), oldest first.
pub fn items(c: &Connection, o: &Owner, node: &str, max: Option<u32>) -> rusqlite::Result<Vec<Item>> {
    let mut st = c.prepare_cached(
        "SELECT id, publisher, xml, updated FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 ORDER BY seq DESC LIMIT ?4",
    )?;
    let limit = max.map_or(-1, i64::from);
    let mut v: Vec<Item> = st.query_map(params![o.host, o.user, node, limit], row_item)?.collect::<Result<_, _>>()?;
    v.reverse();
    Ok(v)
}

/// Where a page of items starts (XEP-0059 `<after/>`, `<before/>`), by item id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cursor {
    /// The newest items (XEP-0060 §6.5.7).
    Newest,
    /// Items published before this one, newest first.
    Before(String),
    /// Items published after this one, oldest first.
    After(String),
}

/// A page of a node's items, in the order the reply lists them.
#[derive(Debug, Clone)]
pub struct Page {
    pub items: Vec<Item>,
    /// The node's live items in all.
    pub count: u32,
    /// How many live items are newer than the first one listed.
    pub index: u32,
}

/// A page of the node's items updated after `since` (the others have expired): at most `max`
/// (all when None) from `cursor` on, until their payloads would pass `budget` bytes (at least
/// one is always given). None when the cursor names no live item (XEP-0059 §2.6).
///
/// The order is what XEP-0060 §6.5.7 asks for (the most recent first) and what Movim pages by,
/// as ejabberd does it: `before` an id goes towards older items, newest first, and `after` an id
/// towards newer ones, oldest first, so that the `<last/>` of a page is where the next older
/// page starts and the `<first/>` where the next newer one does.
pub fn page(
    c: &Connection,
    o: &Owner,
    node: &str,
    cursor: &Cursor,
    max: Option<u32>,
    budget: usize,
    since: i64,
) -> rusqlite::Result<Option<Page>> {
    let count: u32 = c
        .prepare_cached("SELECT COUNT(*) FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND updated > ?4")?
        .query_row(params![o.host, o.user, node, since], |r| r.get(0))?;
    let seq_of = |id: &str| -> rusqlite::Result<Option<i64>> {
        c.prepare_cached("SELECT seq FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND id = ?4 AND updated > ?5")?
            .query_row(params![o.host, o.user, node, id, since], |r| r.get(0))
            .optional()
    };
    let (sql, from) = match cursor {
        Cursor::Newest => ("AND seq < ?6 ORDER BY seq DESC", i64::MAX),
        Cursor::Before(id) => match seq_of(id)? {
            Some(s) => ("AND seq < ?6 ORDER BY seq DESC", s),
            None => return Ok(None),
        },
        Cursor::After(id) => match seq_of(id)? {
            Some(s) => ("AND seq > ?6 ORDER BY seq ASC", s),
            None => return Ok(None),
        },
    };
    let mut st = c.prepare_cached(&format!(
        "SELECT id, publisher, xml, updated, seq FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND updated > ?4 {sql} LIMIT ?5"
    ))?;
    let limit = max.map_or(-1, i64::from);
    let mut rows = st.query(params![o.host, o.user, node, since, limit, from])?;
    let (mut items, mut used, mut first_seq) = (Vec::new(), 0usize, None);
    while let Some(r) = rows.next()? {
        let it = row_item(r)?;
        used += it.xml.len();
        if used > budget && !items.is_empty() {
            break;
        }
        first_seq.get_or_insert(r.get::<_, i64>(4)?);
        items.push(it);
    }
    let index = match first_seq {
        Some(s) => c
            .prepare_cached("SELECT COUNT(*) FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND updated > ?4 AND seq > ?5")?
            .query_row(params![o.host, o.user, node, since, s], |r| r.get(0))?,
        None => 0,
    };
    Ok(Some(Page { items, count, index }))
}

/// The items with these ids updated after `since`, in the order asked, until their payloads
/// would pass `budget` bytes (at least one is always given).
pub fn items_by_id(c: &Connection, o: &Owner, node: &str, ids: &[String], budget: usize, since: i64) -> rusqlite::Result<Vec<Item>> {
    let mut st = c.prepare_cached(
        "SELECT id, publisher, xml, updated FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND id = ?4 AND updated > ?5",
    )?;
    let (mut out, mut used) = (Vec::new(), 0usize);
    for id in ids {
        if let Some(it) = st.query_row(params![o.host, o.user, node, id, since], row_item).optional()? {
            used += it.xml.len();
            if used > budget && !out.is_empty() {
                break;
            }
            out.push(it);
        }
    }
    Ok(out)
}

/// A node's last item with what decides who gets it: (node, configuration, affiliation, item).
pub type LastItem = (String, NodeConfig, Option<Affiliation>, Item);

/// For each of `nodes` the account has, with an item: its configuration, `jid`'s affiliation
/// and the last item. One indexed query, however many nodes the account keeps.
pub fn last_items(c: &Connection, o: &Owner, nodes: &[String], jid: &str) -> rusqlite::Result<Vec<LastItem>> {
    let wanted = serde_json::to_string(nodes).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let mut st = c.prepare_cached(
        "SELECT i.id, i.publisher, i.xml, i.updated, n.node, n.config, a.affiliation
         FROM json_each(?3) w
         JOIN pep_nodes n ON n.host = ?1 AND n.user = ?2 AND n.node = w.value
         JOIN pep_items i ON i.host = n.host AND i.user = n.user AND i.node = n.node
            AND i.seq = (SELECT MAX(seq) FROM pep_items m WHERE m.host = n.host AND m.user = n.user AND m.node = n.node)
         LEFT JOIN pep_affiliations a ON a.host = n.host AND a.user = n.user AND a.node = n.node AND a.jid = ?4",
    )?;
    let rows = st.query_map(params![o.host, o.user, wanted, jid], |r| {
        Ok((row_item(r)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, Option<String>>(6)?))
    })?;
    let now = quark_core::time::now_ms();
    let mut out = Vec::new();
    for r in rows {
        let (it, n, cfg, aff) = r?;
        let cfg = from_json(&n, &cfg);
        // An expired last item: any older one has expired too.
        if cfg.live(it.updated, now) {
            out.push((n, cfg, aff.as_deref().and_then(Affiliation::parse), it));
        }
    }
    Ok(out)
}

pub fn last_item(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<Option<Item>> {
    Ok(items(c, o, node, Some(1))?.pop())
}

/// The ids of the items updated after `since`, oldest first.
pub fn item_ids(c: &Connection, o: &Owner, node: &str, since: i64) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare_cached("SELECT id FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND updated > ?4 ORDER BY seq")?;
    let rows = st.query_map(params![o.host, o.user, node, since], |r| r.get(0))?;
    rows.collect()
}

/// Who published item `id`: None when there's no such item, Some(None) when nobody is recorded
/// (items the server stored on the account's behalf, before publishers were kept).
pub fn publisher_of(c: &Connection, o: &Owner, node: &str, id: &str) -> rusqlite::Result<Option<Option<String>>> {
    c.prepare_cached("SELECT publisher FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND id = ?4")?
        .query_row(params![o.host, o.user, node, id], |r| r.get(0))
        .optional()
}

/// How many items `publisher` has in `node`.
pub fn published_by(c: &Connection, o: &Owner, node: &str, publisher: &str) -> rusqlite::Result<u32> {
    c.prepare_cached("SELECT COUNT(*) FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND publisher = ?4")?
        .query_row(params![o.host, o.user, node, publisher], |r| r.get(0))
}

/// Payload bytes the account keeps that others published (to its open nodes).
pub fn others_usage(c: &Connection, o: &Owner) -> rusqlite::Result<i64> {
    c.prepare_cached(
        "SELECT COALESCE(SUM(LENGTH(CAST(xml AS BLOB))), 0) FROM pep_items INDEXED BY pep_items_publisher
         WHERE host = ?1 AND user = ?2 AND publisher IS NOT NULL AND publisher != ?3",
    )?
    .query_row(params![o.host, o.user, o.jid().to_string()], |r| r.get(0))
}

/// Deletes up to `limit` items that expired by `now` (`pubsub#item_expire`), on any account,
/// returning how many.
pub fn delete_expired(c: &Connection, now: i64, limit: u32) -> rusqlite::Result<usize> {
    c.prepare_cached(
        "DELETE FROM pep_items WHERE (host, user, node, id) IN (
            SELECT i.host, i.user, i.node, i.id FROM pep_nodes n INDEXED BY pep_nodes_expiring
            JOIN pep_items i ON i.host = n.host AND i.user = n.user AND i.node = n.node
            WHERE json_extract(n.config, '$.item_expire') IS NOT NULL
              AND i.updated <= ?1 - json_extract(n.config, '$.item_expire') * 1000
            LIMIT ?2)",
    )?
    .execute(params![now, limit])
}

/// Bytes of payload the account stores, and how many of them the item `id` in `node` takes.
/// (Bytes, as Rust measures them: SQLite's LENGTH of text counts characters.)
pub fn usage(c: &Connection, o: &Owner, node: &str, id: &str) -> rusqlite::Result<(i64, i64)> {
    let total: i64 = c
        .prepare_cached(
            "SELECT COALESCE(SUM(LENGTH(CAST(xml AS BLOB))), 0) FROM pep_items INDEXED BY pep_items_bytes WHERE host = ?1 AND user = ?2",
        )?
        .query_row(params![o.host, o.user], |r| r.get(0))?;
    let this: i64 = c
        .prepare_cached(
            "SELECT COALESCE(LENGTH(CAST(xml AS BLOB)), 0) FROM pep_items WHERE host = ?1 AND user = ?2 AND node = ?3 AND id = ?4",
        )?
        .query_row(params![o.host, o.user, node, id], |r| r.get(0))
        .optional()?
        .unwrap_or(0);
    Ok((total, this))
}

pub fn affiliation(c: &Connection, o: &Owner, node: &str, jid: &str) -> rusqlite::Result<Option<Affiliation>> {
    let a: Option<String> = c
        .prepare_cached("SELECT affiliation FROM pep_affiliations WHERE host = ?1 AND user = ?2 AND node = ?3 AND jid = ?4")?
        .query_row(params![o.host, o.user, node, jid], |r| r.get(0))
        .optional()?;
    Ok(a.as_deref().and_then(Affiliation::parse))
}

pub fn affiliations(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<Vec<(String, Affiliation)>> {
    let mut st =
        c.prepare_cached("SELECT jid, affiliation FROM pep_affiliations WHERE host = ?1 AND user = ?2 AND node = ?3 ORDER BY jid")?;
    let rows = st.query_map(params![o.host, o.user, node], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for r in rows {
        let (j, a) = r?;
        if let Some(a) = Affiliation::parse(&a) {
            out.push((j, a));
        }
    }
    Ok(out)
}

/// Every node where `jid` has an affiliation.
pub fn affiliations_of(c: &Connection, o: &Owner, jid: &str) -> rusqlite::Result<Vec<(String, Affiliation)>> {
    let mut st = c.prepare_cached("SELECT node, affiliation FROM pep_affiliations WHERE host = ?1 AND user = ?2 AND jid = ?3")?;
    let rows = st.query_map(params![o.host, o.user, jid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for r in rows {
        let (n, a) = r?;
        if let Some(a) = Affiliation::parse(&a) {
            out.push((n, a));
        }
    }
    Ok(out)
}

pub fn affiliation_count(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<u32> {
    c.prepare_cached("SELECT COUNT(*) FROM pep_affiliations WHERE host = ?1 AND user = ?2 AND node = ?3")?
        .query_row(params![o.host, o.user, node], |r| r.get(0))
}

pub fn set_affiliation(c: &Connection, o: &Owner, node: &str, jid: &str, a: Option<Affiliation>) -> rusqlite::Result<()> {
    match a {
        Some(a) => c
            .prepare_cached(
                "INSERT INTO pep_affiliations (host, user, node, jid, affiliation) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(host, user, node, jid) DO UPDATE SET affiliation = excluded.affiliation",
            )?
            .execute(params![o.host, o.user, node, jid, a.as_str()])?,
        None => c
            .prepare_cached("DELETE FROM pep_affiliations WHERE host = ?1 AND user = ?2 AND node = ?3 AND jid = ?4")?
            .execute(params![o.host, o.user, node, jid])?,
    };
    Ok(())
}

pub fn subscribers(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<Vec<String>> {
    let mut st = c.prepare_cached("SELECT jid FROM pep_subscriptions WHERE host = ?1 AND user = ?2 AND node = ?3 ORDER BY jid")?;
    let rows = st.query_map(params![o.host, o.user, node], |r| r.get(0))?;
    rows.collect()
}

/// Every explicit subscription on the account's nodes, as (node, jid).
pub fn all_subscriptions(c: &Connection, o: &Owner) -> rusqlite::Result<Vec<(String, String)>> {
    let mut st = c.prepare_cached("SELECT node, jid FROM pep_subscriptions WHERE host = ?1 AND user = ?2 ORDER BY node, jid")?;
    let rows = st.query_map(params![o.host, o.user], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

pub fn subscription_count(c: &Connection, o: &Owner, node: &str) -> rusqlite::Result<u32> {
    c.prepare_cached("SELECT COUNT(*) FROM pep_subscriptions WHERE host = ?1 AND user = ?2 AND node = ?3")?
        .query_row(params![o.host, o.user, node], |r| r.get(0))
}

pub fn subscribe(c: &Connection, o: &Owner, node: &str, jid: &str) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT OR IGNORE INTO pep_subscriptions (host, user, node, jid) VALUES (?1, ?2, ?3, ?4)")?
        .execute(params![o.host, o.user, node, jid])?;
    Ok(())
}

pub fn unsubscribe(c: &Connection, o: &Owner, node: &str, jid: &str) -> rusqlite::Result<bool> {
    let n = c
        .prepare_cached("DELETE FROM pep_subscriptions WHERE host = ?1 AND user = ?2 AND node = ?3 AND jid = ?4")?
        .execute(params![o.host, o.user, node, jid])?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn db() -> (Db, Owner) {
        let db = Db::memory().unwrap();
        db.write_blocking(|t| {
            t.execute_batch("CREATE TABLE accounts (host TEXT NOT NULL, user TEXT NOT NULL, PRIMARY KEY (host, user)); INSERT INTO accounts VALUES ('h', 'u');")
        })
        .unwrap();
        db.migrate(&[&MIGRATION]).unwrap();
        (db, Owner { host: "h".into(), user: "u".into() })
    }

    fn item(id: &str) -> Item {
        Item { id: id.into(), publisher: None, xml: format!("<x xmlns='urn:t'>{id}</x>"), updated: 1 }
    }

    #[test]
    fn items_keep_the_newest_and_republishing_moves_to_the_end() {
        let (db, o) = db();
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig::default())?;
            for id in ["a", "b", "c"] {
                put_item(t, &o, "n", &item(id), 2)?;
            }
            put_item(t, &o, "n", &item("b"), 2)?;
            let ids: Vec<String> = items(t, &o, "n", None)?.into_iter().map(|i| i.id).collect();
            assert_eq!(ids, ["c", "b"]);
            assert_eq!(items(t, &o, "n", Some(1))?[0].id, "b");
            assert_eq!(last_item(t, &o, "n")?.unwrap().id, "b");
            assert!(retract(t, &o, "n", "b")?);
            assert!(!retract(t, &o, "n", "b")?);
            assert_eq!(item_ids(t, &o, "n", i64::MIN)?, ["c"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deleting_a_node_takes_everything_with_it() {
        let (db, o) = db();
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig::default())?;
            put_item(t, &o, "n", &item("a"), 5)?;
            subscribe(t, &o, "n", "x@y")?;
            set_affiliation(t, &o, "n", "x@y", Some(Affiliation::Member))?;
            assert!(delete(t, &o, "n")?);
            create(t, &o, "n", &NodeConfig::default())?;
            assert!(items(t, &o, "n", None)?.is_empty());
            assert!(subscribers(t, &o, "n")?.is_empty());
            assert!(affiliation(t, &o, "n", "x@y")?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn usage_counts_payload_bytes() {
        let (db, o) = db();
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig::default())?;
            // Four bytes per character: counting characters would let 4x the quota in.
            let it = Item { xml: format!("<x xmlns='urn:t'>{}</x>", "😀".repeat(100)), ..item("a") };
            put_item(t, &o, "n", &it, 5)?;
            let (total, this) = usage(t, &o, "n", "a")?;
            assert_eq!(total, this);
            assert_eq!(total, it.xml.len() as i64);
            assert_eq!(usage(t, &o, "n", "zz")?.1, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn usage_reads_an_index_not_the_payloads_and_counts_items_stored_before_it() {
        static FIRST: Migration = Migration { module: "pep", steps: MIGRATION.steps.split_at(1).0 };
        let db = Db::memory().unwrap();
        db.write_blocking(|t| {
            t.execute_batch("CREATE TABLE accounts (host TEXT NOT NULL, user TEXT NOT NULL, PRIMARY KEY (host, user)); INSERT INTO accounts VALUES ('h', 'u'), ('h', 'v');")
        })
        .unwrap();
        db.migrate(&[&FIRST]).unwrap();
        let (o, other) = (Owner { host: "h".into(), user: "u".into() }, Owner { host: "h".into(), user: "v".into() });
        let old = Item { xml: format!("<x xmlns='urn:t'>{}</x>", "é".repeat(50)), ..item("old") };
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig::default())?;
            t.execute(
                "INSERT INTO pep_items (host, user, node, id, seq, publisher, xml, updated) VALUES ('h', 'u', 'n', 'old', 1, NULL, ?1, 1)",
                [&old.xml],
            )?;
            Ok(())
        })
        .unwrap();
        db.migrate(&[&MIGRATION]).unwrap();
        db.write_blocking(|t| {
            create(t, &o, "m", &NodeConfig::default())?;
            create(t, &other, "n", &NodeConfig::default())?;
            put_item(t, &o, "m", &item("new"), 5)?;
            put_item(t, &other, "n", &item("elsewhere"), 5)?;
            assert_eq!(usage(t, &o, "n", "old")?, ((old.xml.len() + item("new").xml.len()) as i64, old.xml.len() as i64));
            let plan: Vec<String> = t
                .prepare("EXPLAIN QUERY PLAN SELECT COALESCE(SUM(LENGTH(CAST(xml AS BLOB))), 0) FROM pep_items INDEXED BY pep_items_bytes WHERE host = 'h' AND user = 'u'")?
                .query_map([], |r| r.get(3))?
                .collect::<Result<_, _>>()?;
            assert!(plan.iter().any(|p| p.contains("COVERING INDEX pep_items_bytes")), "{plan:?}");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn trimming_reports_what_it_dropped() {
        let (db, o) = db();
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig::default())?;
            assert!(put_item(t, &o, "n", &item("a"), 2)?.is_empty());
            assert!(put_item(t, &o, "n", &item("b"), 2)?.is_empty());
            assert_eq!(put_item(t, &o, "n", &item("c"), 2)?, ["a"]);
            assert_eq!(fill(t, &o, "n", "c", i64::MIN)?, (2, true));
            assert_eq!(fill(t, &o, "n", "a", i64::MIN)?, (2, false));
            assert_eq!(fill(t, &o, "n", "c", 1)?, (0, true), "expired items don't count");
            let cfg = NodeConfig { max_items: 1, ..NodeConfig::default() };
            assert_eq!(configure(t, &o, "n", &cfg)?, ["b"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn replies_keep_the_newest_items_that_fit() {
        let (db, o) = db();
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig::default())?;
            for id in ["a", "b", "c", "d"] {
                put_item(t, &o, "n", &item(id), 10)?;
            }
            let one = item("a").xml.len();
            let ids_of = |p: &Page| p.items.iter().map(|i| i.id.clone()).collect::<Vec<_>>();
            let p = page(t, &o, "n", &Cursor::Newest, None, one * 2, i64::MIN)?.unwrap();
            assert_eq!((ids_of(&p), p.count, p.index), (vec!["d".to_string(), "c".into()], 4, 0));
            let p = page(t, &o, "n", &Cursor::Newest, Some(3), 1, i64::MIN)?.unwrap();
            assert_eq!(ids_of(&p), ["d"]);
            let ids: Vec<String> = ["b", "zz", "a", "c"].iter().map(|s| s.to_string()).collect();
            assert_eq!(items_by_id(t, &o, "n", &ids, one * 2, i64::MIN)?.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn nodes_made_under_the_old_defaults_get_the_new_ones() {
        use super::super::config::{SendLast, AVATAR_DATA_ITEMS};
        static BEFORE: Migration = Migration { module: "pep", steps: MIGRATION.steps.split_at(2).0 };
        let db = Db::memory().unwrap();
        db.write_blocking(|t| {
            t.execute_batch("CREATE TABLE accounts (host TEXT NOT NULL, user TEXT NOT NULL, PRIMARY KEY (host, user)); INSERT INTO accounts VALUES ('h', 'u');")
        })
        .unwrap();
        db.migrate(&[&BEFORE]).unwrap();
        let o = Owner { host: "h".into(), user: "u".into() };
        let old_legacy = NodeConfig { send_last: SendLast::Never, ..defaults_for("storage:bookmarks") };
        db.write_blocking(|t| {
            create(t, &o, "storage:bookmarks", &old_legacy)?;
            create(t, &o, "urn:xmpp:avatar:data", &NodeConfig { max_items: 1, ..NodeConfig::default() })?;
            create(t, &o, "urn:example:avatar-like", &NodeConfig { max_items: 1, ..NodeConfig::default() })?;
            create(t, &o, "urn:example:tune", &NodeConfig { send_last: SendLast::Never, ..NodeConfig::default() })?;
            Ok(())
        })
        .unwrap();
        db.migrate(&[&MIGRATION]).unwrap();
        db.write_blocking(|t| {
            assert_eq!(node(t, &o, "storage:bookmarks")?.unwrap(), defaults_for("storage:bookmarks"));
            assert_eq!(node(t, &o, "urn:xmpp:avatar:data")?.unwrap().max_items, AVATAR_DATA_ITEMS);
            assert_eq!(node(t, &o, "urn:example:avatar-like")?.unwrap().max_items, 1);
            assert_eq!(node(t, &o, "urn:example:tune")?.unwrap().send_last, SendLast::Never);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn pages_go_older_before_and_newer_after() {
        let (db, o) = db();
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig::default())?;
            for id in ["a", "b", "c", "d", "e"] {
                put_item(t, &o, "n", &item(id), 10)?;
            }
            let get = |cur: Cursor, max| page(t, &o, "n", &cur, max, usize::MAX, i64::MIN);
            let ids_of = |p: &Page| p.items.iter().map(|i| i.id.as_str()).collect::<String>();
            let p = get(Cursor::Newest, Some(2))?.unwrap();
            assert_eq!((ids_of(&p), p.count, p.index), ("ed".into(), 5, 0));
            let p = get(Cursor::Before("d".into()), Some(2))?.unwrap();
            assert_eq!((ids_of(&p), p.index), ("cb".into(), 2));
            let p = get(Cursor::Before("a".into()), Some(2))?.unwrap();
            assert!(p.items.is_empty());
            let p = get(Cursor::After("b".into()), Some(2))?.unwrap();
            assert_eq!((ids_of(&p), p.index), ("cd".into(), 2));
            let p = get(Cursor::Newest, Some(0))?.unwrap();
            assert_eq!((p.items.len(), p.count), (0, 5));
            assert!(get(Cursor::After("zz".into()), None)?.is_none());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn expired_items_are_hidden_then_swept() {
        let (db, o) = db();
        db.write_blocking(|t| {
            let cfg = NodeConfig { item_expire: Some(60), max_items: 10, ..NodeConfig::default() };
            create(t, &o, "stories", &cfg)?;
            create(t, &o, "keep", &NodeConfig { max_items: 10, ..NodeConfig::default() })?;
            let now = quark_core::time::now_ms();
            put_item(t, &o, "stories", &Item { updated: now - 61_000, ..item("old") }, 10)?;
            put_item(t, &o, "stories", &Item { updated: now, ..item("new") }, 10)?;
            put_item(t, &o, "keep", &Item { updated: 0, ..item("ancient") }, 10)?;
            let since = cfg.live_after(now);
            let p = page(t, &o, "stories", &Cursor::Newest, None, usize::MAX, since)?.unwrap();
            assert_eq!((p.items.len(), p.count), (1, 1));
            assert!(page(t, &o, "stories", &Cursor::Before("old".into()), None, usize::MAX, since)?.is_none());
            assert_eq!(item_ids(t, &o, "stories", since)?, ["new"]);
            assert!(items_by_id(t, &o, "stories", &["old".to_string()], usize::MAX, since)?.is_empty());
            assert!(last_items(t, &o, &["stories".to_string()], "x@y")?.iter().all(|(_, _, _, i)| i.id == "new"));
            assert_eq!(delete_expired(t, now, 100)?, 1);
            assert_eq!(delete_expired(t, now, 100)?, 0);
            assert_eq!(item_ids(t, &o, "keep", i64::MIN)?, ["ancient"]);
            let plan: Vec<String> = t
                .prepare("EXPLAIN QUERY PLAN SELECT 1 FROM pep_nodes n INDEXED BY pep_nodes_expiring WHERE json_extract(n.config, '$.item_expire') IS NOT NULL")?
                .query_map([], |r| r.get(3))?
                .collect::<Result<_, _>>()?;
            assert!(plan.iter().any(|p| p.contains("pep_nodes_expiring")), "{plan:?}");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn items_others_published_are_counted_apart() {
        let (db, o) = db();
        db.write_blocking(|t| {
            create(t, &o, "n", &NodeConfig { max_items: 10, ..NodeConfig::default() })?;
            let by = |id: &str, p: Option<&str>| Item { publisher: p.map(String::from), ..item(id) };
            put_item(t, &o, "n", &by("mine", Some("u@h")), 10)?;
            put_item(t, &o, "n", &by("server", None), 10)?;
            put_item(t, &o, "n", &by("c1", Some("x@y")), 10)?;
            put_item(t, &o, "n", &by("c2", Some("x@y")), 10)?;
            assert_eq!(published_by(t, &o, "n", "x@y")?, 2);
            assert_eq!(others_usage(t, &o)?, 2 * item("c1").xml.len() as i64);
            assert_eq!(publisher_of(t, &o, "n", "c1")?, Some(Some("x@y".into())));
            assert_eq!(publisher_of(t, &o, "n", "server")?, Some(None));
            assert_eq!(publisher_of(t, &o, "n", "zz")?, None);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn last_items_come_only_for_the_nodes_asked() {
        let (db, o) = db();
        db.write_blocking(|t| {
            for n in ["a", "b", "c"] {
                create(t, &o, n, &NodeConfig::default())?;
            }
            put_item(t, &o, "a", &item("1"), 5)?;
            put_item(t, &o, "a", &item("2"), 5)?;
            put_item(t, &o, "c", &item("3"), 5)?;
            set_affiliation(t, &o, "a", "x@y", Some(Affiliation::Member))?;
            let wanted: Vec<String> = ["a", "b", "zz"].iter().map(|s| s.to_string()).collect();
            let got = last_items(t, &o, &wanted, "x@y")?;
            assert_eq!(got.len(), 1);
            let (n, _, aff, it) = &got[0];
            assert_eq!((n.as_str(), *aff, it.id.as_str()), ("a", Some(Affiliation::Member), "2"));
            Ok(())
        })
        .unwrap();
    }
}
