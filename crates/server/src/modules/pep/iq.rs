//! The XEP-0060 requests a PEP service answers: publish, retract, items, create, subscribe and
//! the owner's configure, delete, purge, subscriptions and affiliations.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use quark_core::stanza::{error_reply_bare, iq_result, IqType};
use quark_core::{ns, Condition, Element, Jid, StanzaError};

use super::config::{account_only, defaults_for, feed_node, fits_node, NodeConfig, PublishModel, MAX_ITEMS, PUBLISH_OPTIONS};
use super::omemo;
use super::store::{self, Affiliation, Cursor, Item, Owner};
use super::{
    db_err, Origin, State, MAX_ACCOUNT_BYTES, MAX_ITEMS_PER_PUBLISHER, MAX_ITEM_BYTES, MAX_NAME, MAX_NODES, MAX_OTHERS_BYTES,
    MAX_OTHERS_ITEM_BYTES, MAX_PER_NODE,
};
use crate::modules::roster;
use crate::modules::{ok, ok_empty, IqCtx, IqReply, IqResult};
use crate::server::Server;

/// The item id of a node that keeps one item (XEP-0060 singleton nodes).
pub(super) const SINGLETON_ID: &str = "current";

/// Room left in an items reply for the stanza around the payloads.
const REPLY_SLACK: u64 = 4096;

/// Payload bytes an items reply may carry: what fits in a stanza here and on other servers
/// (the configured c2s and s2s stanza limits), so a node full of large items is sent in part
/// rather than in a stanza nobody accepts.
fn reply_budget(srv: &Server) -> usize {
    let l = &srv.config().limits;
    usize::try_from(l.c2s_stanza_bytes.min(l.s2s_stanza_bytes).saturating_sub(REPLY_SLACK).max(1024)).unwrap_or(usize::MAX)
}

/// A pubsub error with its XEP-0060 application condition.
pub(super) fn perr(cond: Condition, app: &str) -> StanzaError {
    StanzaError::new(cond).with_app(Element::new(app, ns::PUBSUB_ERRORS))
}

fn unsupported(feature: &str) -> StanzaError {
    StanzaError::feature_not_implemented().with_app(Element::new("unsupported", ns::PUBSUB_ERRORS).attr_set("feature", feature))
}

fn precondition(var: &str) -> StanzaError {
    perr(Condition::Conflict, "precondition-not-met").with_text(format!("The node's {var} doesn't match the publish options."))
}

fn node_attr(op: &Element) -> Result<&str, StanzaError> {
    match op.attr("node") {
        Some(n) if !n.is_empty() && n.len() <= MAX_NAME => Ok(n),
        Some(n) if !n.is_empty() => Err(StanzaError::new(Condition::NotAcceptable).with_text("That node name is too long.")),
        _ => Err(perr(Condition::BadRequest, "nodeid-required")),
    }
}

/// The data form inside `parent`, if any.
fn form(parent: Option<&Element>) -> Option<&Element> {
    parent?.get_child("x", ns::DATA_FORMS)
}

fn too_many_nodes() -> StanzaError {
    perr(Condition::NotAllowed, "max-nodes-exceeded").with_text("This account has too many nodes.")
}

fn not_found() -> StanzaError {
    StanzaError::item_not_found().with_text("There's no such node.")
}

/// A store that's full by this server's rules. Not `resource-constraint`, which says the
/// server is short of resources and to try again later (RFC 6120 §8.3.3.18): Movim takes that
/// as a precondition failure and reconfigures and republishes in a loop. XEP-0060 has no error
/// for a storage quota, so this is RFC 6120's for a local policy (§8.3.3.12), with the reason.
fn over_quota(text: &str) -> StanzaError {
    StanzaError::new(Condition::PolicyViolation).with_text(text)
}

fn bad_config(b: super::config::BadField) -> StanzaError {
    StanzaError::new(Condition::NotAcceptable).with_text(format!("The value for {} isn't supported.", b.0))
}

/// The request's operation: its first child in its own namespace, leaving out the elements
/// that go along with another (`<configure/>` with `<create/>`, `<publish-options/>` with
/// `<publish/>`, `<options/>` with `<subscribe/>`, XEP-0060 §8.1.3, §7.1.5, §6.3.7) unless one
/// is alone, when it's the operation. Found by name, not position: Movim sends its XEP-0059
/// `<set/>` before `<items/>`.
fn operation(payload: &Element) -> Option<&Element> {
    let own = || payload.children().filter(|c| c.ns() == payload.ns());
    if payload.ns() == ns::PUBSUB {
        if let Some(op) = own().find(|c| !matches!(c.name(), "configure" | "publish-options" | "options")) {
            return Some(op);
        }
    }
    own().next()
}

/// The page a XEP-0059 `<set/>` asks for, and its `<max/>`.
fn rsm_request(set: &Element) -> Result<(Cursor, Option<u32>), StanzaError> {
    let max = match set.child_text("max", ns::RSM) {
        Some(m) => Some(m.trim().parse::<u32>().map_err(|_| StanzaError::bad_request().with_text("The page size must be a number."))?),
        None => None,
    };
    if set.has_child("index", ns::RSM) {
        // XEP-0059 §2.4: a page out of order isn't supported.
        return Err(StanzaError::feature_not_implemented().with_text("Pages can only be asked for after or before an item."));
    }
    let after = set.child_text("after", ns::RSM).filter(|a| !a.is_empty());
    let before = set.child_text("before", ns::RSM).filter(|b| !b.is_empty());
    let cursor = match (after, before) {
        (Some(_), Some(_)) => return Err(StanzaError::bad_request().with_text("Ask for a page after or before an item, not both.")),
        (Some(a), None) => Cursor::After(a),
        (None, Some(b)) => Cursor::Before(b),
        // An empty <before/> is the last page (§2.5): the newest items here.
        (None, None) => Cursor::Newest,
    };
    Ok((cursor, max))
}

/// Who may read a node (XEP-0060 §6.1.3 and §12.1, XEP-0163 §4.3.1). `contact` is the owner's
/// roster item for the asker.
pub(super) fn access(cfg: &NodeConfig, owner: bool, contact: Option<&roster::Item>, aff: Option<Affiliation>) -> Result<(), StanzaError> {
    use super::config::Access;
    if owner {
        return Ok(());
    }
    match aff {
        Some(Affiliation::Outcast) => return Err(perr(Condition::Forbidden, "blocked")),
        Some(_) => return Ok(()),
        None => {}
    }
    let subscribed = contact.is_some_and(|i| i.subscription.sends_to_contact());
    match cfg.access {
        Access::Open => Ok(()),
        Access::Presence if subscribed => Ok(()),
        Access::Presence => Err(perr(Condition::NotAuthorized, "presence-subscription-required")),
        Access::Roster if subscribed && contact.is_some_and(|i| i.groups.iter().any(|g| cfg.roster_groups.contains(g))) => Ok(()),
        Access::Roster => Err(perr(Condition::NotAuthorized, "not-in-roster-group")),
        Access::Whitelist => Err(perr(Condition::NotAllowed, "closed-node")),
    }
}

/// Explicit subscribers from other servers one node takes, in all and from any one domain:
/// each publish sends a notification to every one of them.
const MAX_REMOTE_SUBSCRIBERS: usize = 128;
const MAX_SUBSCRIBERS_PER_DOMAIN: usize = 16;

/// Whether a JID on another server may subscribe explicitly. Being able to read an open node
/// isn't enough: it has to be someone the account knows (a contact with a presence
/// subscription either way, or affiliated with the node), so strangers can't sign arbitrary
/// addresses up for a stream of notifications, and only so many per domain and in all.
/// `remote` are the node's current subscribers on other servers.
fn remote_may_subscribe(viewer: &Viewer, jid: &Jid, remote: &[Jid]) -> Result<(), StanzaError> {
    let known = viewer.contact.as_ref().is_some_and(|c| c.subscription.sends_to_contact() || c.subscription.receives_from_contact())
        || !viewer.affs.is_empty();
    if !known {
        return Err(perr(Condition::NotAuthorized, "presence-subscription-required")
            .with_text("Only contacts on other servers can subscribe here."));
    }
    if remote.len() >= MAX_REMOTE_SUBSCRIBERS || remote.iter().filter(|s| s.domain() == jid.domain()).count() >= MAX_SUBSCRIBERS_PER_DOMAIN
    {
        return Err(StanzaError::new(Condition::ResourceConstraint).with_text("This node has too many subscribers from other servers."));
    }
    Ok(())
}

/// Whether `by` (a bare JID), who isn't the account, may publish `item` to `node`
/// (XEP-0060 §7.1.3.1, §16.4.4 `pubsub#publish_model`), and whether it fits in what others may
/// keep there. `replaced` is the size of the stored item with the same id, if any.
fn others_may_publish(
    t: &rusqlite::Connection,
    o: &Owner,
    node: &str,
    cfg: Option<&NodeConfig>,
    by: &str,
    item: &Item,
    replaced: i64,
) -> rusqlite::Result<Result<(), StanzaError>> {
    const OWNER_ONLY: &str = "Only the account itself can publish here.";
    let refuse = |text: &str| Ok(Err(StanzaError::forbidden().with_text(text)));
    // Only the account creates nodes; and a missing node gets the same answer as a closed one,
    // so others can't tell which nodes there are.
    let Some(cfg) = cfg else { return refuse(OWNER_ONLY) };
    // Whatever affiliation the account gave out.
    if account_only(node) {
        return refuse(OWNER_ONLY);
    }
    match store::affiliation(t, o, node, by)? {
        Some(Affiliation::Outcast) => return Ok(Err(perr(Condition::Forbidden, "blocked"))),
        Some(Affiliation::Publisher) => {}
        _ => match cfg.publish_model {
            PublishModel::Open => {}
            PublishModel::Subscribers => {
                let subscribed = store::subscribers(t, o, node)?.iter().any(|s| Jid::parse(s).is_ok_and(|j| j.to_bare().to_string() == by));
                if !subscribed {
                    return refuse("Only the node's subscribers can publish here.");
                }
            }
            PublishModel::Publishers => return refuse(OWNER_ONLY),
        },
    }
    // Comments are their authors' own: nobody else replaces them (the account may).
    let replaces = match store::publisher_of(t, o, node, &item.id)? {
        Some(p) if p.as_deref() != Some(by) => return refuse("Someone else published an item with that id."),
        Some(_) => true,
        None => false,
    };
    if !replaces && store::published_by(t, o, node, by)? >= MAX_ITEMS_PER_PUBLISHER {
        return Ok(Err(over_quota(&format!(
            "You have {MAX_ITEMS_PER_PUBLISHER} items in this node already, the most one person may; remove one first."
        ))));
    }
    let others = store::others_usage(t, o)? - if replaces { replaced } else { 0 } + item.xml.len() as i64;
    if others > MAX_OTHERS_BYTES {
        return Ok(Err(over_quota("This account keeps as much from other people as it takes; it has to remove something first.")));
    }
    Ok(Ok(()))
}

/// How to treat a node that a publish creates or finds.
pub(super) enum Opts {
    /// Defaults for a new node, nothing to check on an existing one.
    None,
    /// publish-options: preconditions on an existing node, settings for a new one.
    Form(Element),
    /// Create with exactly this configuration (server-side syncing).
    Create(NodeConfig),
}

/// A stored publish, ready for notifications.
pub(super) struct Published {
    pub node: String,
    pub cfg: NodeConfig,
    pub item: Item,
    /// Older items the node's limit pushed out.
    pub trimmed: Vec<String>,
    /// A node deleted to make room for this one at the account's node limit.
    pub evicted: Option<store::Deleted>,
}

/// The requester's standing towards an account's nodes.
pub(super) struct Viewer {
    pub owner: bool,
    pub contact: Option<roster::Item>,
    pub affs: HashMap<String, Affiliation>,
}

impl Viewer {
    pub fn may(&self, node: &str, cfg: &NodeConfig) -> Result<(), StanzaError> {
        access(cfg, self.owner, self.contact.as_ref(), self.affs.get(node).copied())
    }
}

impl State {
    pub(super) async fn handle_iq(self: &Arc<Self>, cx: &IqCtx<'_>) -> IqResult {
        // The domain itself has no pubsub service, only its accounts do.
        let Some(owner) = Owner::of(cx.to) else { return Err(StanzaError::service_unavailable()) };
        let is_owner = cx.from.to_bare() == owner.jid();
        let Some(op) = operation(cx.payload) else {
            return Err(StanzaError::bad_request().with_text("The request is empty."));
        };
        if cx.payload.ns() == ns::PUBSUB_OWNER {
            if !is_owner {
                return Err(StanzaError::forbidden().with_text("Only the account itself can manage its nodes."));
            }
            return match (cx.kind, op.name()) {
                (IqType::Get, "configure") => self.get_config(cx.srv, &owner, op).await,
                (IqType::Set, "configure") => self.set_config(cx, &owner, op).await,
                (IqType::Get, "default") => ok(Element::new("pubsub", ns::PUBSUB_OWNER)
                    .child(Element::new("default", ns::PUBSUB_OWNER).child(NodeConfig::default().to_form(None)))),
                (IqType::Set, "delete") => self.delete_node(cx, &owner, op).await,
                (IqType::Set, "purge") => self.purge_node(cx, &owner, op).await,
                (IqType::Get, "subscriptions") => self.node_subscriptions(cx.srv, &owner, op).await,
                (IqType::Set, "subscriptions") => self.set_subscriptions(cx.srv, &owner, op).await,
                (IqType::Get, "affiliations") => self.node_affiliations(cx.srv, &owner, op).await,
                (IqType::Set, "affiliations") => self.set_affiliations(cx.srv, &owner, op).await,
                _ => Err(StanzaError::feature_not_implemented()),
            };
        }
        match (cx.kind, op.name()) {
            (IqType::Set, "publish") => self.publish_iq(cx, &owner, op, is_owner).await,
            (IqType::Set, "retract") => self.retract_iq(cx, &owner, op, is_owner).await,
            (IqType::Set, "create") if is_owner => {
                self.create_iq(cx.srv, &owner, op, form(cx.payload.get_child("configure", ns::PUBSUB))).await
            }
            (IqType::Set, "create") => Err(StanzaError::forbidden()),
            (IqType::Set, "subscribe") => self.subscribe_iq(cx, &owner, op).await,
            (IqType::Set, "unsubscribe") => self.unsubscribe_iq(cx, &owner, op).await,
            (IqType::Get, "items") => match self.items_iq(cx, &owner, op, is_owner).await {
                // Without the request echoed (RFC 6120 §8.3.1 allows either): Dino reads an
                // error carrying `<items/>` as an empty node (0060_pubsub.vala `request_all`), so
                // a passing error on its bookmarks would make it leave every group chat. Not for
                // item-not-found, which does mean there's nothing there.
                Err(e) if e.condition != Condition::ItemNotFound => {
                    if let Some(r) = error_reply_bare(cx.iq, &e) {
                        crate::router::reply(cx.srv, cx.session, r).await;
                    }
                    Ok(IqReply::Handled)
                }
                r => r,
            },
            (IqType::Get, "subscriptions") => self.my_subscriptions(cx, &owner, op).await,
            (IqType::Get, "affiliations") => self.my_affiliations(cx, &owner, op, is_owner).await,
            (_, "options" | "default") => Err(unsupported("subscription-options")),
            _ => Err(StanzaError::feature_not_implemented()),
        }
    }

    /// The requester's roster standing and affiliations, for checking access to many nodes.
    pub(super) async fn viewer(&self, srv: &Arc<Server>, o: &Owner, requester: &Jid) -> Result<Viewer, StanzaError> {
        let bare = requester.to_bare();
        if bare == o.jid() {
            return Ok(Viewer { owner: true, contact: None, affs: HashMap::new() });
        }
        let contact = roster::item(srv, &o.host, &o.user, &bare).await.map_err(db_err)?;
        let (oo, b) = (o.clone(), bare.to_string());
        let affs = srv.db.read(move |c| store::affiliations_of(c, &oo, &b)).await.map_err(db_err)?.into_iter().collect();
        Ok(Viewer { owner: false, contact, affs })
    }

    async fn publish_iq(self: &Arc<Self>, cx: &IqCtx<'_>, o: &Owner, op: &Element, is_owner: bool) -> IqResult {
        let node = node_attr(op)?;
        let mut items = op.children().filter(|c| c.is("item", ns::PUBSUB));
        let (Some(item), None) = (items.next(), items.next()) else {
            return Err(perr(Condition::BadRequest, "item-required").with_text("Publish exactly one item."));
        };
        let mut payloads = item.children();
        let payload = match (payloads.next(), payloads.next()) {
            (Some(p), None) => p,
            (None, _) => return Err(perr(Condition::BadRequest, "payload-required")),
            _ => return Err(perr(Condition::BadRequest, "invalid-payload").with_text("An item holds exactly one element.")),
        };
        let id = match item.attr("id") {
            Some(i) if i.len() > MAX_NAME => return Err(StanzaError::new(Condition::NotAcceptable).with_text("That item id is too long.")),
            Some(i) if !i.is_empty() => i.to_string(),
            _ => quark_core::new_id(),
        };
        let opts = match form(cx.payload.get_child("publish-options", ns::PUBSUB)) {
            Some(f) => {
                let ft = f.children().find(|c| c.attr("var") == Some("FORM_TYPE")).and_then(|c| c.child_text("value", ns::DATA_FORMS));
                if ft.as_deref().is_some_and(|t| t != PUBLISH_OPTIONS) {
                    return Err(StanzaError::bad_request().with_text("Publish options need the publish-options form type."));
                }
                Opts::Form(f.clone())
            }
            None => Opts::None,
        };
        // Taken before the publish: its own notification is about to update it.
        let bookmarks_seen = self.bookmarks_seen_by(cx.from);
        let by = (!is_owner).then(|| cx.from.to_bare());
        let published = self.store_item_by(cx.srv, o, node, id, payload.clone(), opts, by).await?;
        // A client knows the legacy bookmarks it just published, notified of them or not.
        if is_owner && node == super::bookmarks::LEGACY_NODE {
            self.bookmarks_sent(o, cx.from, published.item.payload().as_ref());
        }
        let reply = Element::new("pubsub", ns::PUBSUB).child(
            Element::new("publish", ns::PUBSUB)
                .attr_set("node", node)
                .child(Element::new("item", ns::PUBSUB).attr_set("id", published.item.id.clone())),
        );
        // The publisher hears back before anyone gets the notification.
        crate::router::reply(cx.srv, cx.session, iq_result(cx.iq).child(reply)).await;
        self.after_publish(cx.srv, o, &published, Origin::Client { bookmarks_seen }).await;
        Ok(IqReply::Handled)
    }

    /// Stores an item from the account itself (or the server on its behalf), creating the node
    /// when needed.
    pub(super) async fn store_item(
        &self,
        srv: &Arc<Server>,
        o: &Owner,
        node: &str,
        id: String,
        payload: Element,
        opts: Opts,
    ) -> Result<Published, StanzaError> {
        self.store_item_by(srv, o, node, id, payload, opts, None).await
    }

    /// Stores an item from the account, or from `by` (a bare JID) when someone else publishes
    /// to one of its nodes, which that node's `pubsub#publish_model` must allow.
    #[allow(clippy::too_many_arguments)]
    async fn store_item_by(
        &self,
        srv: &Arc<Server>,
        o: &Owner,
        node: &str,
        id: String,
        mut payload: Element,
        opts: Opts,
        by: Option<Jid>,
    ) -> Result<Published, StanzaError> {
        payload.strip_whitespace();
        let xml = payload.to_xml();
        let limit = if by.is_some() { MAX_OTHERS_ITEM_BYTES } else { MAX_ITEM_BYTES };
        if xml.len() > limit {
            return Err(perr(Condition::NotAcceptable, "payload-too-big").with_text("That item is too big."));
        }
        let by = by.map(|j| j.to_string());
        let publisher = by.clone().unwrap_or_else(|| o.jid().to_string());
        let item = Item { id, publisher: Some(publisher), xml, updated: quark_core::time::now_ms() };
        let (o, node) = (o.clone(), node.to_string());
        srv.db
            .write(move |t| {
                // Checked before anything is written: an error here still commits.
                let (total, this) = store::usage(t, &o, &node, &item.id)?;
                if total - this + item.xml.len() as i64 > MAX_ACCOUNT_BYTES {
                    return Ok(Err(over_quota("This account is storing too much already; remove something first.")));
                }
                let existing = store::node(t, &o, &node)?;
                if let Some(by) = &by {
                    if let Err(e) = others_may_publish(t, &o, &node, existing.as_ref(), by, &item, this)? {
                        return Ok(Err(e));
                    }
                }
                let mut evicted = None;
                let cfg = match existing {
                    Some(cfg) => {
                        if let Opts::Form(f) = &opts {
                            if let Err(bad) = cfg.satisfies(f) {
                                return Ok(Err(precondition(&bad.0)));
                            }
                        }
                        cfg
                    }
                    None => {
                        let cfg = match opts {
                            Opts::Create(c) => c,
                            Opts::None => defaults_for(&node),
                            Opts::Form(f) => {
                                let mut c = defaults_for(&node);
                                if let Err(bad) = c.apply_form(&f).and_then(|()| fits_node(&node, &c)) {
                                    return Ok(Err(precondition(&bad.0)));
                                }
                                c
                            }
                        };
                        if store::node_count(t, &o)? >= MAX_NODES {
                            evicted = omemo::evict_legacy_bundle(t, &o)?;
                            if evicted.is_none() {
                                return Ok(Err(too_many_nodes()));
                            }
                        }
                        store::create(t, &o, &node, &cfg)?;
                        cfg
                    }
                };
                let mut made_room = Vec::new();
                // A limit at the most this server keeps means "as many as possible": the client
                // never asked to lose its oldest bookmark, so a full node refuses instead, except
                // a feed, which drops its oldest post like any other node at its limit. The
                // OMEMO 2 bundles node lets go of bundles of devices no longer listed, and never
                // of a listed device's, whatever its limit: that device would stop receiving.
                let bundles = node == omemo::V2_BUNDLES;
                if cfg.persist && ((cfg.max_items >= MAX_ITEMS && !feed_node(&node)) || bundles) {
                    let (count, replaces) = store::fill(t, &o, &node, &item.id, cfg.live_after(item.updated))?;
                    if !replaces && count >= cfg.keep() {
                        if bundles {
                            made_room.extend(omemo::evict_v2_bundle(t, &o)?);
                        }
                        if made_room.is_empty() {
                            let text = if bundles {
                                format!("This node is full ({} bundles of devices in use); remove a device first.", cfg.keep())
                            } else {
                                format!("This node is full ({MAX_ITEMS} items); remove one first.")
                            };
                            return Ok(Err(StanzaError::new(Condition::ResourceConstraint).with_text(text)));
                        }
                    }
                }
                let mut trimmed = store::put_item(t, &o, &node, &item, cfg.keep())?;
                trimmed.extend(made_room);
                Ok(Ok(Published { node, cfg, item, trimmed, evicted }))
            })
            .await
            .map_err(db_err)?
    }

    /// Notifications and conversions after a publish.
    pub(super) async fn after_publish(self: &Arc<Self>, srv: &Arc<Server>, o: &Owner, p: &Published, origin: Origin) {
        if let Some(d) = &p.evicted {
            self.node_deleted(srv, o, d.clone()).await;
        }
        if p.cfg.deliver_notifications {
            let ev = super::deliver::item_event(&p.node, &p.cfg, &p.item);
            self.notify(srv, o, &p.node, &p.cfg, ev).await;
        }
        // Items the limit pushed out are deleted like retracted ones (XEP-0060 §7.1.2), except
        // on nodes that keep one item: there the new item replaces the old (avatar metadata,
        // nick, mood), and a retract for the old id makes clients that take it as "removed"
        // (as Conversations and Monal do for avatars) clear what was just set. Prosody and
        // ejabberd send none for those either.
        if !p.trimmed.is_empty() && p.cfg.keep() > 1 {
            self.after_retract(srv, o, &p.node, &p.cfg, &p.trimmed, None).await;
        }
        if let Origin::Client { bookmarks_seen } = origin {
            self.node_changed(srv, o, &p.node, bookmarks_seen).await;
        }
    }

    /// Conversions to keep other representations in step after a client changed `node`;
    /// `bookmarks_seen` is what that client had last received of the legacy bookmarks.
    /// (Boxed: the conversions publish too, which would make this future contain itself.)
    fn node_changed<'a>(
        self: &'a Arc<Self>,
        srv: &'a Arc<Server>,
        o: &'a Owner,
        node: &'a str,
        bookmarks_seen: Option<u64>,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            match node {
                super::avatar::METADATA | super::avatar::DATA => self.avatar_changed(srv, o).await,
                super::bookmarks::NODE => self.bookmarks2_changed(srv, o).await,
                super::bookmarks::LEGACY_NODE => self.legacy_pep_bookmarks_changed(srv, o, bookmarks_seen).await,
                _ => {}
            }
        })
    }

    async fn retract_iq(self: &Arc<Self>, cx: &IqCtx<'_>, o: &Owner, op: &Element, is_owner: bool) -> IqResult {
        let node = node_attr(op)?.to_string();
        let ids: Vec<String> = op
            .children()
            .filter(|c| c.is("item", ns::PUBSUB))
            .filter_map(|c| c.attr("id"))
            .filter(|i| !i.is_empty())
            .map(String::from)
            .collect();
        if ids.is_empty() {
            return Err(perr(Condition::BadRequest, "item-required"));
        }
        let notify = match op.attr("notify") {
            Some("true" | "1") => Some(true),
            Some("false" | "0") => Some(false),
            _ => None,
        };
        let by = (!is_owner).then(|| cx.from.to_bare().to_string());
        let (cfg, removed) = self.remove_items_by(cx.srv, o, &node, ids, by).await?;
        if removed.is_empty() {
            return Err(StanzaError::item_not_found().with_text("There's no such item."));
        }
        crate::router::reply(cx.srv, cx.session, iq_result(cx.iq)).await;
        self.after_retract(cx.srv, o, &node, &cfg, &removed, notify).await;
        if is_owner {
            self.node_changed(cx.srv, o, &node, None).await;
        }
        Ok(IqReply::Handled)
    }

    /// Deletes items, returning the node's configuration and the ids that existed.
    pub(super) async fn remove_items(
        &self,
        srv: &Arc<Server>,
        o: &Owner,
        node: &str,
        ids: Vec<String>,
    ) -> Result<(NodeConfig, Vec<String>), StanzaError> {
        self.remove_items_by(srv, o, node, ids, None).await
    }

    /// [`Self::remove_items`] for the account, or for `by` (a bare JID), who may only remove
    /// items it published itself (XEP-0060 §7.2.3.1); the account may remove any.
    async fn remove_items_by(
        &self,
        srv: &Arc<Server>,
        o: &Owner,
        node: &str,
        ids: Vec<String>,
        by: Option<String>,
    ) -> Result<(NodeConfig, Vec<String>), StanzaError> {
        let (oo, n) = (o.clone(), node.to_string());
        srv.db
            .write(move |t| {
                let Some(cfg) = store::node(t, &oo, &n)? else { return Ok(Err(not_found())) };
                if let Some(by) = &by {
                    if account_only(&n) || store::affiliation(t, &oo, &n, by)? == Some(Affiliation::Outcast) {
                        return Ok(Err(StanzaError::forbidden().with_text("Only the account itself can remove items here.")));
                    }
                    // All checked before any is removed, so a refusal leaves the node as it was.
                    for id in &ids {
                        if store::publisher_of(t, &oo, &n, id)?.is_some_and(|p| p.as_deref() != Some(by.as_str())) {
                            return Ok(Err(
                                StanzaError::forbidden().with_text("Only whoever published an item, or the account, can remove it.")
                            ));
                        }
                    }
                }
                let mut removed = Vec::new();
                for id in ids {
                    if store::retract(t, &oo, &n, &id)? {
                        removed.push(id);
                    }
                }
                Ok(Ok((cfg, removed)))
            })
            .await
            .map_err(db_err)?
    }

    pub(super) async fn after_retract(
        &self,
        srv: &Arc<Server>,
        o: &Owner,
        node: &str,
        cfg: &NodeConfig,
        ids: &[String],
        notify: Option<bool>,
    ) {
        if !cfg.deliver_notifications || !notify.unwrap_or(cfg.notify_retract) {
            return;
        }
        let mut items = Element::new("items", ns::PUBSUB_EVENT).attr_set("node", node);
        for id in ids {
            items.append(Element::new("retract", ns::PUBSUB_EVENT).attr_set("id", id.clone()));
        }
        self.notify(srv, o, node, cfg, Element::new("event", ns::PUBSUB_EVENT).child(items)).await;
    }

    /// Items of a node (XEP-0060 §6.5): all of them, the newest `max_items` (§6.5.7), a page of
    /// them (§6.5.4 with XEP-0059 `after`, `before` and `max`), or those asked for by id. A page
    /// says which part of the node it is, and so does any reply cut short to fit a stanza.
    async fn items_iq(&self, cx: &IqCtx<'_>, o: &Owner, op: &Element, is_owner: bool) -> IqResult {
        let node = node_attr(op)?.to_string();
        let max_items = match op.attr("max_items") {
            Some(m) => Some(
                m.parse::<u32>()
                    .ok()
                    .filter(|m| *m > 0)
                    .ok_or_else(|| StanzaError::bad_request().with_text("max_items must be a positive number."))?,
            ),
            None => None,
        };
        let rsm = cx.payload.get_child("set", ns::RSM);
        let (cursor, rsm_max) = match rsm {
            Some(s) => rsm_request(s)?,
            None => (Cursor::Newest, None),
        };
        let max = match (max_items, rsm_max) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let ids: Vec<String> = op
            .children()
            .filter(|c| c.is("item", ns::PUBSUB))
            .filter_map(|c| c.attr("id"))
            .map(String::from)
            .take(MAX_PER_NODE as usize)
            .collect();
        let requester = cx.from.to_bare();
        let by_id = !ids.is_empty();
        let (oo, n, r) = (o.clone(), node.clone(), requester.to_string());
        let budget = reply_budget(cx.srv);
        let found = cx
            .srv
            .db
            .read(move |c| {
                let Some(cfg) = store::node(c, &oo, &n)? else { return Ok(None) };
                let aff = if is_owner { None } else { store::affiliation(c, &oo, &n, &r)? };
                let now = quark_core::time::now_ms();
                let since = cfg.live_after(now);
                let page = if ids.is_empty() {
                    store::page(c, &oo, &n, &cursor, max, budget, since)?
                } else {
                    let mut items = store::items_by_id(c, &oo, &n, &ids, budget, since)?;
                    // A node with one item calls it "current" (XEP-0060 singleton nodes). Clients
                    // ask for that id (OMEMO 2 device lists) also when another client published
                    // the item under an id of its own.
                    if items.is_empty() && cfg.keep() == 1 && ids.iter().any(|i| i == SINGLETON_ID) {
                        items.extend(store::last_item(c, &oo, &n)?.filter(|i| cfg.live(i.updated, now)));
                    }
                    let count = items.len() as u32;
                    Some(store::Page { items, count, index: 0 })
                };
                Ok(Some((cfg, aff, page)))
            })
            .await
            .map_err(db_err)?;
        let Some((cfg, aff, page)) = found else { return Err(not_found()) };
        if !is_owner {
            let contact = if aff.is_none() && matches!(cfg.access, super::config::Access::Presence | super::config::Access::Roster) {
                roster::item(cx.srv, &o.host, &o.user, &requester).await.map_err(db_err)?
            } else {
                None
            };
            access(&cfg, false, contact.as_ref(), aff)?;
        }
        // XEP-0059 §2.6: the item a page starts from isn't there (any more).
        let Some(mut page) = page else { return Err(StanzaError::item_not_found().with_text("The item to page from isn't there.")) };
        if is_owner && node == super::bookmarks::LEGACY_NODE {
            self.bookmarks_sent(o, cx.from, page.items.first().and_then(Item::payload).as_ref());
        }
        // Without RSM the newest items are listed oldest first, as this server always has and as
        // Prosody does: clients written against it may take the last item for the newest. Only
        // paging (Movim) lists them newest first.
        //
        // Such a reply says it's part of more only when it was cut short to fit a stanza, out of
        // the items asked for (all, or max_items) with the index counted from the oldest of them;
        // not just because max_items left older items out, as ejabberd does too. Movim takes a
        // reply's <last/> for where the next older page starts, which here is the newest item:
        // its "older posts" would show again what it already has.
        let mut part = rsm.is_some();
        if rsm.is_none() && !by_id {
            page.items.reverse();
            let asked = max.map_or(page.count, |m| m.min(page.count));
            part = (page.items.len() as u32) < asked;
            page.count = asked;
            page.index = asked.saturating_sub(page.items.len() as u32);
        }
        let mut el = Element::new("items", ns::PUBSUB).attr_set("node", node);
        for it in &page.items {
            el.append(it.shown(ns::PUBSUB, &cfg, true));
        }
        let mut reply = Element::new("pubsub", ns::PUBSUB).child(el);
        // Say which part this is (XEP-0060 §6.5.4, XEP-0059 §2.1).
        if part {
            let mut set = Element::new("set", ns::RSM);
            if let (Some(first), Some(last)) = (page.items.first(), page.items.last()) {
                set.append(Element::new("first", ns::RSM).attr_set("index", page.index.to_string()).text(first.id.clone()));
                set.append(Element::new("last", ns::RSM).text(last.id.clone()));
            }
            set.append(Element::new("count", ns::RSM).text(page.count.to_string()));
            reply.append(set);
        }
        ok(reply)
    }

    async fn create_iq(&self, srv: &Arc<Server>, o: &Owner, op: &Element, config: Option<&Element>) -> IqResult {
        let (node, instant) = match op.attr("node") {
            Some(n) if !n.is_empty() => (node_attr(op)?.to_string(), false),
            _ => (quark_core::new_id(), true),
        };
        let mut cfg = defaults_for(&node);
        if let Some(f) = config {
            if f.attr("type") != Some("cancel") {
                cfg.apply_form(f).and_then(|()| fits_node(&node, &cfg)).map_err(bad_config)?;
            }
        }
        let (oo, n) = (o.clone(), node.clone());
        let evicted = srv
            .db
            .write(move |t| {
                if store::node(t, &oo, &n)?.is_some() {
                    return Ok(Err(StanzaError::new(Condition::Conflict).with_text("That node already exists.")));
                }
                let mut evicted = None;
                if store::node_count(t, &oo)? >= MAX_NODES {
                    evicted = omemo::evict_legacy_bundle(t, &oo)?;
                    if evicted.is_none() {
                        return Ok(Err(too_many_nodes()));
                    }
                }
                store::create(t, &oo, &n, &cfg)?;
                Ok(Ok(evicted))
            })
            .await
            .map_err(db_err)??;
        if let Some(d) = evicted {
            self.node_deleted(srv, o, d).await;
        }
        if instant {
            return ok(Element::new("pubsub", ns::PUBSUB).child(Element::new("create", ns::PUBSUB).attr_set("node", node)));
        }
        ok_empty()
    }

    async fn subscribe_iq(self: &Arc<Self>, cx: &IqCtx<'_>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let jid = op.attr("jid").and_then(|j| Jid::parse(j).ok()).ok_or_else(|| perr(Condition::BadRequest, "invalid-jid"))?;
        if jid.to_bare() != cx.from.to_bare() {
            return Err(perr(Condition::BadRequest, "invalid-jid").with_text("You can only subscribe yourself."));
        }
        let viewer = self.viewer(cx.srv, o, cx.from).await?;
        let (oo, n, j) = (o.clone(), node.clone(), jid.to_string());
        let cfg = cx
            .srv
            .db
            .read(move |c| {
                let Some(cfg) = store::node(c, &oo, &n)? else { return Ok(None) };
                Ok(Some((cfg, store::subscribers(c, &oo, &n)?)))
            })
            .await
            .map_err(db_err)?;
        let Some((cfg, subs)) = cfg else { return Err(not_found()) };
        viewer.may(&node, &cfg)?;
        if !subs.contains(&j) {
            if subs.len() as u32 >= MAX_PER_NODE {
                return Err(StanzaError::new(Condition::ResourceConstraint).with_text("This node has too many subscribers."));
            }
            if !cx.srv.is_local(jid.domain()) {
                let remote: Vec<Jid> = subs.iter().filter_map(|s| Jid::parse(s).ok()).filter(|s| !cx.srv.is_local(s.domain())).collect();
                remote_may_subscribe(&viewer, &jid, &remote)?;
            }
        }
        let (oo, n) = (o.clone(), node.clone());
        cx.srv.db.write(move |t| store::subscribe(t, &oo, &n, &j)).await.map_err(db_err)?;
        let reply = Element::new("pubsub", ns::PUBSUB).child(
            Element::new("subscription", ns::PUBSUB)
                .attr_set("node", node.clone())
                .attr_set("jid", jid.to_string())
                .attr_set("subscription", "subscribed"),
        );
        crate::router::reply(cx.srv, cx.session, iq_result(cx.iq).child(reply)).await;
        if cfg.send_last.on_sub() && cfg.deliver_notifications {
            self.send_last_item(cx.srv, o, &node, &cfg, &jid).await;
        }
        Ok(IqReply::Handled)
    }

    async fn unsubscribe_iq(&self, cx: &IqCtx<'_>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let jid = op.attr("jid").and_then(|j| Jid::parse(j).ok()).ok_or_else(|| perr(Condition::BadRequest, "invalid-jid"))?;
        if jid.to_bare() != cx.from.to_bare() {
            return Err(perr(Condition::BadRequest, "invalid-jid"));
        }
        let (oo, j) = (o.clone(), jid.to_string());
        let gone = cx
            .srv
            .db
            .write(move |t| {
                if store::node(t, &oo, &node)?.is_none() {
                    return Ok(None);
                }
                store::unsubscribe(t, &oo, &node, &j).map(Some)
            })
            .await
            .map_err(db_err)?;
        match gone {
            None => Err(not_found()),
            Some(false) => Err(perr(Condition::UnexpectedRequest, "not-subscribed")),
            Some(true) => ok_empty(),
        }
    }

    async fn my_subscriptions(&self, cx: &IqCtx<'_>, o: &Owner, op: &Element) -> IqResult {
        let oo = o.clone();
        let all = cx.srv.db.read(move |c| store::all_subscriptions(c, &oo)).await.map_err(db_err)?;
        let me = cx.from.to_bare();
        let only = op.attr("node");
        let mut el = Element::new("subscriptions", ns::PUBSUB).attr_opt("node", only);
        for (node, jid) in all {
            if only.is_some_and(|n| n != node) || Jid::parse(&jid).map(|j| j.to_bare()) != Ok(me.clone()) {
                continue;
            }
            el.append(
                Element::new("subscription", ns::PUBSUB).attr_set("node", node).attr_set("jid", jid).attr_set("subscription", "subscribed"),
            );
        }
        ok(Element::new("pubsub", ns::PUBSUB).child(el))
    }

    async fn my_affiliations(&self, cx: &IqCtx<'_>, o: &Owner, op: &Element, is_owner: bool) -> IqResult {
        let (oo, me) = (o.clone(), cx.from.to_bare().to_string());
        let list: Vec<(String, Affiliation)> = cx
            .srv
            .db
            .read(move |c| {
                if is_owner {
                    Ok(store::nodes(c, &oo)?.into_iter().map(|(n, _)| (n, Affiliation::Owner)).collect())
                } else {
                    store::affiliations_of(c, &oo, &me)
                }
            })
            .await
            .map_err(db_err)?;
        let only = op.attr("node");
        let mut el = Element::new("affiliations", ns::PUBSUB).attr_opt("node", only);
        for (node, a) in list.into_iter().filter(|(n, _)| only.is_none_or(|o| o == n)) {
            el.append(Element::new("affiliation", ns::PUBSUB).attr_set("node", node).attr_set("affiliation", a.as_str()));
        }
        ok(Element::new("pubsub", ns::PUBSUB).child(el))
    }

    async fn load_config(&self, srv: &Arc<Server>, o: &Owner, node: &str) -> Result<NodeConfig, StanzaError> {
        let (oo, n) = (o.clone(), node.to_string());
        srv.db.read(move |c| store::node(c, &oo, &n)).await.map_err(db_err)?.ok_or_else(not_found)
    }

    async fn get_config(&self, srv: &Arc<Server>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?;
        let cfg = self.load_config(srv, o, node).await?;
        ok(Element::new("pubsub", ns::PUBSUB_OWNER)
            .child(Element::new("configure", ns::PUBSUB_OWNER).attr_set("node", node).child(cfg.to_form(Some(node)))))
    }

    async fn set_config(self: &Arc<Self>, cx: &IqCtx<'_>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let Some(f) = op.get_child("x", ns::DATA_FORMS) else {
            return Err(StanzaError::bad_request().with_text("The configuration form is missing."));
        };
        if f.attr("type") == Some("cancel") {
            return ok_empty();
        }
        let mut cfg = self.load_config(cx.srv, o, &node).await?;
        cfg.apply_form(f).and_then(|()| fits_node(&node, &cfg)).map_err(bad_config)?;
        let (oo, n, c2) = (o.clone(), node.clone(), cfg.clone());
        let existed = cx
            .srv
            .db
            .write(move |t| {
                if store::node(t, &oo, &n)?.is_none() {
                    return Ok(None);
                }
                store::configure(t, &oo, &n, &c2).map(Some)
            })
            .await
            .map_err(db_err)?;
        let Some(trimmed) = existed else { return Err(not_found()) };
        crate::router::reply(cx.srv, cx.session, iq_result(cx.iq)).await;
        if !trimmed.is_empty() {
            self.after_retract(cx.srv, o, &node, &cfg, &trimmed, None).await;
        }
        if cfg.notify_config && cfg.deliver_notifications {
            let ev = Element::new("event", ns::PUBSUB_EVENT)
                .child(Element::new("configuration", ns::PUBSUB_EVENT).attr_set("node", node.clone()));
            self.notify(cx.srv, o, &node, &cfg, ev).await;
        }
        // Access may have changed (who sees the avatar, say).
        self.node_changed(cx.srv, o, &node, None).await;
        Ok(IqReply::Handled)
    }

    async fn delete_node(self: &Arc<Self>, cx: &IqCtx<'_>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let (oo, n) = (o.clone(), node.clone());
        let Some(deleted) = cx.srv.db.write(move |t| store::delete_noting(t, &oo, &n)).await.map_err(db_err)? else {
            return Err(not_found());
        };
        crate::router::reply(cx.srv, cx.session, iq_result(cx.iq)).await;
        self.node_deleted(cx.srv, o, deleted).await;
        self.node_changed(cx.srv, o, &node, None).await;
        Ok(IqReply::Handled)
    }

    async fn purge_node(self: &Arc<Self>, cx: &IqCtx<'_>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let (oo, n) = (o.clone(), node.clone());
        let cfg = cx
            .srv
            .db
            .write(move |t| {
                let cfg = store::node(t, &oo, &n)?;
                if cfg.is_some() {
                    store::purge(t, &oo, &n)?;
                }
                Ok(cfg)
            })
            .await
            .map_err(db_err)?
            .ok_or_else(not_found)?;
        crate::router::reply(cx.srv, cx.session, iq_result(cx.iq)).await;
        if cfg.deliver_notifications && cfg.notify_retract {
            let ev = Element::new("event", ns::PUBSUB_EVENT).child(Element::new("purge", ns::PUBSUB_EVENT).attr_set("node", node.clone()));
            self.notify(cx.srv, o, &node, &cfg, ev).await;
        }
        self.node_changed(cx.srv, o, &node, None).await;
        Ok(IqReply::Handled)
    }

    async fn node_subscriptions(&self, srv: &Arc<Server>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let (oo, n) = (o.clone(), node.clone());
        let subs = srv
            .db
            .read(move |c| if store::node(c, &oo, &n)?.is_some() { store::subscribers(c, &oo, &n).map(Some) } else { Ok(None) })
            .await
            .map_err(db_err)?
            .ok_or_else(not_found)?;
        let mut el = Element::new("subscriptions", ns::PUBSUB_OWNER).attr_set("node", node);
        for j in subs {
            el.append(Element::new("subscription", ns::PUBSUB_OWNER).attr_set("jid", j).attr_set("subscription", "subscribed"));
        }
        ok(Element::new("pubsub", ns::PUBSUB_OWNER).child(el))
    }

    async fn set_subscriptions(&self, srv: &Arc<Server>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let mut changes = Vec::new();
        for s in op.children().filter(|c| c.is("subscription", ns::PUBSUB_OWNER)) {
            let jid = s.attr("jid").and_then(|j| Jid::parse(j).ok()).ok_or_else(|| perr(Condition::BadRequest, "invalid-jid"))?;
            let on = match s.attr("subscription") {
                Some("subscribed") => true,
                Some("none") => false,
                _ => {
                    return Err(StanzaError::new(Condition::NotAcceptable).with_text("Subscriptions can only be set to subscribed or none."))
                }
            };
            changes.push((jid.to_string(), on));
        }
        let (oo, n) = (o.clone(), node);
        srv.db
            .write(move |t| {
                if store::node(t, &oo, &n)?.is_none() {
                    return Ok(Err(not_found()));
                }
                for (j, on) in changes {
                    if !on {
                        store::unsubscribe(t, &oo, &n, &j)?;
                    } else if store::subscription_count(t, &oo, &n)? < MAX_PER_NODE {
                        store::subscribe(t, &oo, &n, &j)?;
                    }
                }
                Ok(Ok(()))
            })
            .await
            .map_err(db_err)??;
        ok_empty()
    }

    async fn node_affiliations(&self, srv: &Arc<Server>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let (oo, n) = (o.clone(), node.clone());
        let affs = srv
            .db
            .read(move |c| if store::node(c, &oo, &n)?.is_some() { store::affiliations(c, &oo, &n).map(Some) } else { Ok(None) })
            .await
            .map_err(db_err)?
            .ok_or_else(not_found)?;
        let mut el = Element::new("affiliations", ns::PUBSUB_OWNER).attr_set("node", node);
        el.append(Element::new("affiliation", ns::PUBSUB_OWNER).attr_set("jid", o.jid().to_string()).attr_set("affiliation", "owner"));
        for (j, a) in affs {
            el.append(Element::new("affiliation", ns::PUBSUB_OWNER).attr_set("jid", j).attr_set("affiliation", a.as_str()));
        }
        ok(Element::new("pubsub", ns::PUBSUB_OWNER).child(el))
    }

    async fn set_affiliations(&self, srv: &Arc<Server>, o: &Owner, op: &Element) -> IqResult {
        let node = node_attr(op)?.to_string();
        let mut changes = Vec::new();
        for a in op.children().filter(|c| c.is("affiliation", ns::PUBSUB_OWNER)) {
            let jid = a.attr("jid").and_then(|j| Jid::parse(j).ok()).ok_or_else(|| perr(Condition::BadRequest, "invalid-jid"))?.to_bare();
            if jid == o.jid() {
                return Err(StanzaError::new(Condition::NotAcceptable).with_text("The account always owns its nodes."));
            }
            let aff = match a.attr("affiliation") {
                Some("none") => None,
                Some(s @ ("member" | "publisher" | "outcast")) => Affiliation::parse(s),
                _ => {
                    return Err(
                        StanzaError::new(Condition::NotAcceptable).with_text("Only member, publisher, outcast or none can be given.")
                    )
                }
            };
            changes.push((jid.to_string(), aff));
        }
        let (oo, n) = (o.clone(), node);
        srv.db
            .write(move |t| {
                if store::node(t, &oo, &n)?.is_none() {
                    return Ok(Err(not_found()));
                }
                for (j, a) in changes {
                    if a.is_some() && store::affiliation(t, &oo, &n, &j)?.is_none() && store::affiliation_count(t, &oo, &n)? >= MAX_PER_NODE
                    {
                        return Ok(Err(StanzaError::new(Condition::ResourceConstraint).with_text("This node has too many affiliations.")));
                    }
                    store::set_affiliation(t, &oo, &n, &j, a)?;
                }
                Ok(Ok(()))
            })
            .await
            .map_err(db_err)??;
        ok_empty()
    }

    /// disco#items on the account: the nodes the asker may see, as many as fit in a stanza.
    pub(super) async fn disco_items(&self, cx: &IqCtx<'_>) -> Vec<Element> {
        let Some(o) = Owner::of(cx.to) else { return Vec::new() };
        let Ok(viewer) = self.viewer(cx.srv, &o, cx.from).await else { return Vec::new() };
        let owner_jid = o.jid().to_string();
        let oo = o.clone();
        let Ok(nodes) = cx.srv.db.read(move |c| store::nodes(c, &oo)).await else { return Vec::new() };
        let (budget, mut used) = (reply_budget(cx.srv), 0usize);
        nodes
            .into_iter()
            .filter(|(n, cfg)| viewer.may(n, cfg).is_ok())
            .map(|(n, cfg)| {
                Element::new("item", ns::DISCO_ITEMS).attr_set("jid", owner_jid.clone()).attr_set("node", n).attr_opt("name", cfg.title)
            })
            .take_while(|e| {
                used += e.to_xml().len();
                used <= budget
            })
            .collect()
    }

    /// disco#info or disco#items on one of the account's nodes: a leaf node with its meta-data
    /// (XEP-0060 §5.3, §5.4), or its item ids (§5.5). None, which is item-not-found, for a node
    /// that doesn't exist or that the asker may not see, so the two can't be told apart.
    pub(super) async fn disco_node(&self, cx: &IqCtx<'_>, node: &str) -> Option<Vec<Element>> {
        let o = Owner::of(cx.to)?;
        let viewer = self.viewer(cx.srv, &o, cx.from).await.ok()?;
        let info = cx.payload.ns() == ns::DISCO_INFO;
        let (oo, n) = (o.clone(), node.to_string());
        let (cfg, ids) = cx
            .srv
            .db
            .read(move |c| {
                let Some(cfg) = store::node(c, &oo, &n)? else { return Ok(None) };
                let ids = if info { Vec::new() } else { store::item_ids(c, &oo, &n, cfg.live_after(quark_core::time::now_ms()))? };
                Ok(Some((cfg, ids)))
            })
            .await
            .map_err(db_err)
            .ok()??;
        viewer.may(node, &cfg).ok()?;
        let owner_jid = o.jid().to_string();
        if info {
            return Some(vec![
                Element::new("identity", ns::DISCO_INFO).attr_set("category", "pubsub").attr_set("type", "leaf"),
                Element::new("feature", ns::DISCO_INFO).attr_set("var", ns::PUBSUB),
                cfg.meta_data(&owner_jid),
            ]);
        }
        Some(
            ids.into_iter()
                .map(|id| Element::new("item", ns::DISCO_ITEMS).attr_set("jid", owner_jid.clone()).attr_set("name", id))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::config::Access;
    use super::*;
    use crate::modules::roster::Subscription;

    fn contact(sub: Subscription, groups: &[&str]) -> roster::Item {
        let mut it = roster::Item::new(Jid::bare_unchecked("c", "x"));
        it.subscription = sub;
        it.groups = groups.iter().map(|g| g.to_string()).collect();
        it
    }

    fn cfg(access: Access) -> NodeConfig {
        NodeConfig { access, roster_groups: vec!["Family".into()], ..NodeConfig::default() }
    }

    fn cond(r: Result<(), StanzaError>) -> Option<(Condition, String)> {
        r.err().map(|e| (e.condition, e.app.map(|a| a.name().to_string()).unwrap_or_default()))
    }

    #[test]
    fn access_models() {
        let both = contact(Subscription::Both, &["Family"]);
        let to = contact(Subscription::To, &[]);
        let friend = contact(Subscription::From, &["Friends"]);
        assert!(access(&cfg(Access::Open), false, None, None).is_ok());
        assert!(access(&cfg(Access::Presence), false, Some(&both), None).is_ok());
        assert_eq!(
            cond(access(&cfg(Access::Presence), false, Some(&to), None)),
            Some((Condition::NotAuthorized, "presence-subscription-required".into()))
        );
        assert!(access(&cfg(Access::Roster), false, Some(&both), None).is_ok());
        assert_eq!(
            cond(access(&cfg(Access::Roster), false, Some(&friend), None)),
            Some((Condition::NotAuthorized, "not-in-roster-group".into()))
        );
        assert_eq!(cond(access(&cfg(Access::Whitelist), false, Some(&both), None)), Some((Condition::NotAllowed, "closed-node".into())));
        assert!(access(&cfg(Access::Whitelist), false, None, Some(Affiliation::Member)).is_ok());
        assert!(access(&cfg(Access::Whitelist), true, None, None).is_ok());
        assert_eq!(
            cond(access(&cfg(Access::Open), false, None, Some(Affiliation::Outcast))),
            Some((Condition::Forbidden, "blocked".into()))
        );
    }
}
