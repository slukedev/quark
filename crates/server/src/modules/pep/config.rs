//! Node configuration (XEP-0060 §16.4.4 `pubsub#node_config`): the stored shape, the data form
//! it is shown and changed as, publish-options preconditions (§7.1.5), and the defaults each
//! well-known PEP node gets.

use quark_core::{ns, Element};
use serde::{Deserialize, Serialize};

/// The most items one node keeps; what `pubsub#max_items = max` means.
pub const MAX_ITEMS: u32 = 1024;

const NODE_CONFIG: &str = "http://jabber.org/protocol/pubsub#node_config";
const META_DATA: &str = "http://jabber.org/protocol/pubsub#meta-data";
pub const PUBLISH_OPTIONS: &str = "http://jabber.org/protocol/pubsub#publish-options";

/// Who may read a node's items and get its notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Open,
    Presence,
    Roster,
    Whitelist,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Open => "open",
            Access::Presence => "presence",
            Access::Roster => "roster",
            Access::Whitelist => "whitelist",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "open" => Access::Open,
            "presence" => Access::Presence,
            "roster" => Access::Roster,
            "whitelist" => Access::Whitelist,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendLast {
    Never,
    OnSub,
    OnSubAndPresence,
}

impl SendLast {
    fn as_str(self) -> &'static str {
        match self {
            SendLast::Never => "never",
            SendLast::OnSub => "on_sub",
            SendLast::OnSubAndPresence => "on_sub_and_presence",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "never" => SendLast::Never,
            "on_sub" => SendLast::OnSub,
            "on_sub_and_presence" => SendLast::OnSubAndPresence,
            _ => return None,
        })
    }
    pub fn on_presence(self) -> bool {
        self == SendLast::OnSubAndPresence
    }
    pub fn on_sub(self) -> bool {
        self != SendLast::Never
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationType {
    Headline,
    Normal,
}

impl NotificationType {
    pub fn as_str(self) -> &'static str {
        match self {
            NotificationType::Headline => "headline",
            NotificationType::Normal => "normal",
        }
    }
}

/// Who may publish to a node (`pubsub#publish_model`, XEP-0060 §16.4.4). The account itself
/// always may; under `Publishers` so may JIDs it gave the publisher affiliation, under
/// `Subscribers` also its explicit subscribers, and under `Open` anyone it hasn't outcast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PublishModel {
    Publishers,
    Subscribers,
    Open,
}

impl PublishModel {
    fn as_str(self) -> &'static str {
        match self {
            PublishModel::Publishers => "publishers",
            PublishModel::Subscribers => "subscribers",
            PublishModel::Open => "open",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "publishers" => PublishModel::Publishers,
            "subscribers" => PublishModel::Subscribers,
            "open" => PublishModel::Open,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemReply {
    Owner,
    Publisher,
}

/// One node's settings, stored as JSON. Unknown or missing fields fall back to the defaults, so
/// adding a field never needs a migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeConfig {
    pub title: Option<String>,
    pub description: Option<String>,
    pub access: Access,
    /// For [`Access::Roster`]: the owner's roster groups whose members may read.
    pub roster_groups: Vec<String>,
    pub max_items: u32,
    pub persist: bool,
    pub send_last: SendLast,
    pub deliver_notifications: bool,
    pub deliver_payloads: bool,
    pub notify_retract: bool,
    pub notify_delete: bool,
    pub notify_config: bool,
    pub notification_type: NotificationType,
    pub payload_type: Option<String>,
    pub itemreply: ItemReply,
    pub publish_model: PublishModel,
    /// Seconds after publishing that an item is gone (`pubsub#item_expire`), if ever.
    pub item_expire: Option<u32>,
}

impl Default for NodeConfig {
    fn default() -> Self {
        NodeConfig {
            title: None,
            description: None,
            access: Access::Presence,
            roster_groups: Vec::new(),
            max_items: 1,
            persist: true,
            send_last: SendLast::OnSubAndPresence,
            deliver_notifications: true,
            deliver_payloads: true,
            notify_retract: true,
            notify_delete: true,
            notify_config: false,
            notification_type: NotificationType::Headline,
            payload_type: None,
            itemreply: ItemReply::Owner,
            publish_model: PublishModel::Publishers,
            item_expire: None,
        }
    }
}

/// A field the form had that can't be used, by `var`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadField(pub String);

/// Longest title, description or payload type kept.
const MAX_TEXT: usize = 1024;
const MAX_GROUPS: usize = 64;

impl NodeConfig {
    /// How many items the node really keeps: one when items aren't persistent (the last one is
    /// still needed for new subscribers and contacts coming online).
    pub fn keep(&self) -> u32 {
        if self.persist {
            self.max_items.clamp(1, MAX_ITEMS)
        } else {
            1
        }
    }

    /// Items last published at or before this time (ms) have expired (`pubsub#item_expire`).
    pub fn live_after(&self, now_ms: i64) -> i64 {
        self.item_expire.map_or(i64::MIN, |s| now_ms - i64::from(s) * 1000)
    }

    /// Whether an item last published at `updated` is still there at `now_ms`.
    pub fn live(&self, updated: i64, now_ms: i64) -> bool {
        updated > self.live_after(now_ms)
    }

    /// Applies the fields of a submitted form. Fields this server doesn't know are ignored, so
    /// clients can send options from newer specs without failing.
    pub fn apply_form(&mut self, form: &Element) -> Result<(), BadField> {
        for f in form.children().filter(|c| c.is("field", ns::DATA_FORMS)) {
            let Some(var) = f.attr("var") else { continue };
            let values: Vec<String> = f.children().filter(|v| v.is("value", ns::DATA_FORMS)).map(|v| v.text_content()).collect();
            let one = values.first().map(|v| v.trim()).unwrap_or("");
            let bad = || BadField(var.to_string());
            match var {
                "pubsub#title" => self.title = text(one).ok_or_else(bad)?,
                "pubsub#description" => self.description = text(one).ok_or_else(bad)?,
                "pubsub#type" => self.payload_type = text(one).ok_or_else(bad)?,
                "pubsub#access_model" => self.access = Access::parse(one).ok_or_else(bad)?,
                "pubsub#roster_groups_allowed" => {
                    if values.len() > MAX_GROUPS || values.iter().any(|g| g.len() > MAX_TEXT) {
                        return Err(bad());
                    }
                    let mut g = values;
                    g.sort_unstable();
                    g.dedup();
                    self.roster_groups = g;
                }
                "pubsub#max_items" => self.max_items = max_items(one).ok_or_else(bad)?,
                "pubsub#persist_items" => self.persist = boolean(one).ok_or_else(bad)?,
                "pubsub#send_last_published_item" => self.send_last = SendLast::parse(one).ok_or_else(bad)?,
                "pubsub#deliver_notifications" => self.deliver_notifications = boolean(one).ok_or_else(bad)?,
                "pubsub#deliver_payloads" => self.deliver_payloads = boolean(one).ok_or_else(bad)?,
                "pubsub#notify_retract" => self.notify_retract = boolean(one).ok_or_else(bad)?,
                "pubsub#notify_delete" => self.notify_delete = boolean(one).ok_or_else(bad)?,
                "pubsub#notify_config" => self.notify_config = boolean(one).ok_or_else(bad)?,
                "pubsub#notification_type" => {
                    self.notification_type = match one {
                        "headline" => NotificationType::Headline,
                        "normal" => NotificationType::Normal,
                        _ => return Err(bad()),
                    }
                }
                "pubsub#itemreply" => {
                    self.itemreply = match one {
                        "owner" => ItemReply::Owner,
                        "publisher" => ItemReply::Publisher,
                        _ => return Err(bad()),
                    }
                }
                "pubsub#publish_model" => self.publish_model = PublishModel::parse(one).ok_or_else(bad)?,
                "pubsub#item_expire" => self.item_expire = item_expire(one).ok_or_else(bad)?,
                // Supported as given: nothing to store.
                "pubsub#presence_based_delivery" | "pubsub#purge_offline" if boolean(one) == Some(false) => {}
                "pubsub#presence_based_delivery" | "pubsub#purge_offline" => return Err(bad()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Checks publish-options against an existing node (XEP-0060 §7.1.5): every option this
    /// server knows must already hold. Returns the first field that doesn't.
    pub fn satisfies(&self, options: &Element) -> Result<(), BadField> {
        let mut want = self.clone();
        want.apply_form(options)?;
        if want == *self {
            return Ok(());
        }
        // Name the first differing field, for the error text.
        let var = differing_field(self, &want);
        Err(BadField(var.to_string()))
    }

    /// What anyone who may see the node learns about it in disco#info (XEP-0060 §5.4).
    pub fn meta_data(&self, owner: &str) -> Element {
        let mut x = Element::new("x", ns::DATA_FORMS).attr_set("type", "result");
        x.append(field("FORM_TYPE", "hidden", None, &[META_DATA.to_string()]));
        x.append(field("pubsub#owner", "jid-multi", Some("Node owners"), &[owner.to_string()]));
        x.append(field("pubsub#access_model", "list-single", Some("Who may see the items"), &[self.access.as_str().to_string()]));
        x.append(field("pubsub#title", "text-single", Some("A friendly name for the node"), opt(&self.title)));
        x.append(field("pubsub#description", "text-single", Some("A description of the node"), opt(&self.description)));
        x.append(field("pubsub#type", "text-single", Some("Payload type"), opt(&self.payload_type)));
        x
    }

    /// The configuration as a form (`type='form'` for owners to edit).
    pub fn to_form(&self, node: Option<&str>) -> Element {
        let b = |v: bool| if v { "1" } else { "0" }.to_string();
        let max = if self.max_items >= MAX_ITEMS { "max".to_string() } else { self.max_items.to_string() };
        let mut x = Element::new("x", ns::DATA_FORMS).attr_set("type", "form");
        x.append(field("FORM_TYPE", "hidden", None, &[NODE_CONFIG.to_string()]));
        if let Some(n) = node {
            x.append(field("pubsub#node", "fixed", Some("Node"), &[n.to_string()]));
        }
        x.append(field("pubsub#title", "text-single", Some("A friendly name for the node"), opt(&self.title)));
        x.append(field("pubsub#description", "text-single", Some("A description of the node"), opt(&self.description)));
        x.append(options(
            field("pubsub#access_model", "list-single", Some("Who may see the items"), &[self.access.as_str().to_string()]),
            &["open", "presence", "roster", "whitelist"],
        ));
        x.append(field("pubsub#roster_groups_allowed", "list-multi", Some("Roster groups allowed to see the items"), &self.roster_groups));
        x.append(field("pubsub#max_items", "text-single", Some("How many items to keep"), &[max]));
        x.append(field("pubsub#persist_items", "boolean", Some("Keep items"), &[b(self.persist)]));
        x.append(options(
            field(
                "pubsub#send_last_published_item",
                "list-single",
                Some("When to send the last item"),
                &[self.send_last.as_str().to_string()],
            ),
            &["never", "on_sub", "on_sub_and_presence"],
        ));
        x.append(field("pubsub#deliver_notifications", "boolean", Some("Send notifications"), &[b(self.deliver_notifications)]));
        x.append(field("pubsub#deliver_payloads", "boolean", Some("Include the item in notifications"), &[b(self.deliver_payloads)]));
        x.append(field("pubsub#notify_retract", "boolean", Some("Notify when items are removed"), &[b(self.notify_retract)]));
        x.append(field("pubsub#notify_delete", "boolean", Some("Notify when the node is deleted"), &[b(self.notify_delete)]));
        x.append(field("pubsub#notify_config", "boolean", Some("Notify when the configuration changes"), &[b(self.notify_config)]));
        x.append(options(
            field(
                "pubsub#notification_type",
                "list-single",
                Some("Message type of notifications"),
                &[self.notification_type.as_str().to_string()],
            ),
            &["headline", "normal"],
        ));
        x.append(field("pubsub#type", "text-single", Some("Payload type"), opt(&self.payload_type)));
        x.append(options(
            field(
                "pubsub#itemreply",
                "list-single",
                Some("Who replies to items"),
                &[match self.itemreply {
                    ItemReply::Owner => "owner",
                    ItemReply::Publisher => "publisher",
                }
                .to_string()],
            ),
            &["owner", "publisher"],
        ));
        x.append(options(
            field("pubsub#publish_model", "list-single", Some("Who may publish"), &[self.publish_model.as_str().to_string()]),
            &["publishers", "subscribers", "open"],
        ));
        let expire: Vec<String> = self.item_expire.iter().map(u32::to_string).collect();
        x.append(field("pubsub#item_expire", "text-single", Some("Seconds after which items are removed"), &expire));
        x
    }
}

fn differing_field(a: &NodeConfig, b: &NodeConfig) -> &'static str {
    if a.access != b.access {
        "pubsub#access_model"
    } else if a.max_items != b.max_items {
        "pubsub#max_items"
    } else if a.persist != b.persist {
        "pubsub#persist_items"
    } else if a.send_last != b.send_last {
        "pubsub#send_last_published_item"
    } else if a.roster_groups != b.roster_groups {
        "pubsub#roster_groups_allowed"
    } else if a.deliver_notifications != b.deliver_notifications {
        "pubsub#deliver_notifications"
    } else if a.deliver_payloads != b.deliver_payloads {
        "pubsub#deliver_payloads"
    } else if a.notify_retract != b.notify_retract {
        "pubsub#notify_retract"
    } else if a.notify_delete != b.notify_delete {
        "pubsub#notify_delete"
    } else if a.notification_type != b.notification_type {
        "pubsub#notification_type"
    } else if a.title != b.title {
        "pubsub#title"
    } else if a.description != b.description {
        "pubsub#description"
    } else if a.payload_type != b.payload_type {
        "pubsub#type"
    } else if a.itemreply != b.itemreply {
        "pubsub#itemreply"
    } else if a.publish_model != b.publish_model {
        "pubsub#publish_model"
    } else if a.item_expire != b.item_expire {
        "pubsub#item_expire"
    } else {
        "pubsub#notify_config"
    }
}

fn opt(v: &Option<String>) -> &[String] {
    v.as_slice()
}

fn text(v: &str) -> Option<Option<String>> {
    if v.len() > MAX_TEXT {
        return None;
    }
    Some((!v.is_empty()).then(|| v.to_string()))
}

fn boolean(v: &str) -> Option<bool> {
    match v {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// A number, or `max` for the most this server allows. Larger numbers are capped rather than
/// refused: a client asking for 10 000 bookmarks wants "as many as possible". A node at that
/// cap refuses new items once full (`resource-constraint`) instead of dropping its oldest,
/// except a feed ([`feed_node`]).
fn max_items(v: &str) -> Option<u32> {
    if v == "max" {
        return Some(MAX_ITEMS);
    }
    let n: u64 = v.parse().ok()?;
    (n >= 1).then(|| n.min(u64::from(MAX_ITEMS)) as u32)
}

/// The shortest and longest `pubsub#item_expire` taken, in seconds. Expired items are never
/// returned, and a sweep every few minutes deletes them, so anything shorter than a minute
/// couldn't mean much; a year is as good as "keep" for any use of expiry (Movim's stories ask
/// for a day), and a client asking for more is told so instead of losing items sooner than
/// it asked.
pub const MIN_ITEM_EXPIRE: u32 = 60;
pub const MAX_ITEM_EXPIRE: u32 = 365 * 24 * 3600;

/// Seconds, or no expiry for an empty value.
fn item_expire(v: &str) -> Option<Option<u32>> {
    if v.is_empty() {
        return Some(None);
    }
    let n: u32 = v.parse().ok()?;
    (MIN_ITEM_EXPIRE..=MAX_ITEM_EXPIRE).contains(&n).then_some(Some(n))
}

/// Feeds (XEP-0277 microblogs and their comment nodes): a client asking these to keep "as many
/// as possible" (Movim always asks `max`) wants the newest, so a full one lets go of its oldest
/// item, the XEP-0060 §7.1.2.5 default, instead of refusing every new post.
pub fn feed_node(node: &str) -> bool {
    node == "urn:xmpp:microblog:0" || node.starts_with("urn:xmpp:microblog:0:comments/")
}

/// Nodes the server converts to other formats (avatars, bookmarks), keeps private or holds keys
/// in. Only the account writes there: someone else would change its vCard, its rooms or whom
/// its contacts encrypt to. And their items don't expire, since nothing would carry an expiry
/// over to the copies the server keeps from them (the vCard photo, private storage).
pub fn account_only(node: &str) -> bool {
    private_node(node) || key_node(node) || node.starts_with("urn:xmpp:avatar:")
}

/// Whether `node` may take this configuration: see [`account_only`].
pub fn fits_node(node: &str, cfg: &NodeConfig) -> Result<(), BadField> {
    if account_only(node) {
        if cfg.publish_model != PublishModel::Publishers {
            return Err(BadField("pubsub#publish_model".into()));
        }
        if cfg.item_expire.is_some() {
            return Err(BadField("pubsub#item_expire".into()));
        }
    }
    Ok(())
}

pub fn field(var: &str, kind: &str, label: Option<&str>, values: &[String]) -> Element {
    let mut f = Element::new("field", ns::DATA_FORMS).attr_set("var", var).attr_set("type", kind).attr_opt("label", label);
    for v in values {
        f.append(Element::new("value", ns::DATA_FORMS).text(v.clone()));
    }
    f
}

fn options(mut f: Element, opts: &[&str]) -> Element {
    for o in opts {
        f.append(Element::new("option", ns::DATA_FORMS).child(Element::new("value", ns::DATA_FORMS).text(*o)));
    }
    f
}

/// Nodes that hold the account's private data (bookmarks, read markers): nobody else may read
/// them, even when a client forgets to say so.
fn private_node(node: &str) -> bool {
    matches!(node, "storage:bookmarks" | "urn:xmpp:bookmarks:1" | "urn:xmpp:mds:displayed:0" | "urn:xmpp:mds:read:0")
        || node.starts_with("urn:xmpp:bookmarks:")
}

/// Nodes holding public encryption keys: readable by anyone, so people who aren't contacts
/// (in group chats, or before accepting a request) can still start an encrypted chat.
fn key_node(node: &str) -> bool {
    node == "eu.siacs.conversations.axolotl.devicelist"
        || node.starts_with("eu.siacs.conversations.axolotl.bundles:")
        || node == "urn:xmpp:omemo:2:devices"
        || node == "urn:xmpp:omemo:2:bundles"
        || node == "urn:xmpp:openpgp:0:public-keys"
        || node.starts_with("urn:xmpp:openpgp:0:public-keys:")
}

/// Avatar images the data node keeps by default. XEP-0084 §4.2 lets the metadata list one
/// image per format, and Beagle IM and Siskin publish two (JPEG, then PNG); their contacts
/// fetch the JPEG, which a one-item node had already pushed out. Twice that, because a client
/// publishes the new images before the metadata that names them (§4.1): until it does, the old
/// images the current metadata points to must still be there. At most 1 MiB of payloads.
pub const AVATAR_DATA_ITEMS: u32 = 4;

/// The configuration a new node starts with. XEP-0060 leaves defaults to the service; these
/// follow what each well-known node's spec asks clients to request, so a client that forgets
/// publish-options still gets safe, working settings.
pub fn defaults_for(node: &str) -> NodeConfig {
    let mut c = NodeConfig::default();
    if node == "storage:bookmarks" {
        // One document (XEP-0048 §3.3), sent to the owner's own devices as they come online
        // (the XEP-0163 §4.3 default): the only way Beagle IM and Siskin (TigaseSwift's
        // PEPBookmarksModule) ever learn their bookmarks. Whitelist keeps everyone else out.
        c.access = Access::Whitelist;
    } else if private_node(node) {
        c.access = Access::Whitelist;
        c.send_last = SendLast::Never;
        c.max_items = MAX_ITEMS;
    } else if node == "urn:xmpp:avatar:data" {
        c.max_items = AVATAR_DATA_ITEMS;
    } else if key_node(node) {
        c.access = Access::Open;
        if node == "urn:xmpp:omemo:2:bundles" {
            c.max_items = MAX_ITEMS;
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(fields: &[(&str, &str)]) -> Element {
        let mut x = Element::new("x", ns::DATA_FORMS).attr_set("type", "submit");
        x.append(field("FORM_TYPE", "hidden", None, &[PUBLISH_OPTIONS.to_string()]));
        for (k, v) in fields {
            x.append(field(k, "text-single", None, &[v.to_string()]));
        }
        x
    }

    #[test]
    fn preconditions_compare_typed_values() {
        let c = defaults_for("urn:xmpp:bookmarks:1");
        assert!(c
            .satisfies(&form(&[("pubsub#persist_items", "true"), ("pubsub#max_items", "max"), ("pubsub#access_model", "whitelist")]))
            .is_ok());
        assert!(c.satisfies(&form(&[("pubsub#persist_items", "1"), ("pubsub#send_last_published_item", "never")])).is_ok());
        assert_eq!(c.satisfies(&form(&[("pubsub#access_model", "open")])), Err(BadField("pubsub#access_model".into())));
        assert_eq!(c.satisfies(&form(&[("pubsub#max_items", "lots")])), Err(BadField("pubsub#max_items".into())));
        // Options this server doesn't know don't block publishing.
        assert!(c.satisfies(&form(&[("urn:example#whatever", "x")])).is_ok());
    }

    #[test]
    fn max_items_caps_and_rejects_zero() {
        let mut c = NodeConfig::default();
        c.apply_form(&form(&[("pubsub#max_items", "100000")])).unwrap();
        assert_eq!(c.max_items, MAX_ITEMS);
        assert!(c.apply_form(&form(&[("pubsub#max_items", "0")])).is_err());
        c.apply_form(&form(&[("pubsub#persist_items", "false")])).unwrap();
        assert_eq!(c.keep(), 1);
    }

    #[test]
    fn well_known_nodes_get_safe_defaults() {
        assert_eq!(defaults_for("storage:bookmarks").access, Access::Whitelist);
        assert_eq!(defaults_for("urn:xmpp:bookmarks:1").max_items, MAX_ITEMS);
        assert_eq!(defaults_for("eu.siacs.conversations.axolotl.devicelist").access, Access::Open);
        assert_eq!(defaults_for("eu.siacs.conversations.axolotl.bundles:1234").access, Access::Open);
        assert_eq!(defaults_for("urn:xmpp:avatar:data").access, Access::Presence);
        assert_eq!(defaults_for("http://jabber.org/protocol/tune").max_items, 1);
    }

    #[test]
    fn form_round_trips() {
        let mut c = defaults_for("urn:xmpp:omemo:2:bundles");
        c.title = Some("Keys".into());
        let mut f = c.to_form(Some("n"));
        f.set_attr("type", "submit");
        let mut d = NodeConfig::default();
        d.apply_form(&f).unwrap();
        assert_eq!(c, d);
    }

    #[test]
    fn publish_model_and_item_expire() {
        let mut c = NodeConfig::default();
        assert_eq!(c.publish_model, PublishModel::Publishers);
        c.apply_form(&form(&[("pubsub#publish_model", "open"), ("pubsub#item_expire", "86400")])).unwrap();
        assert_eq!((c.publish_model, c.item_expire), (PublishModel::Open, Some(86400)));
        assert_eq!(c.live_after(100_000_000), 100_000_000 - 86_400_000);
        assert!(c.live(100_000_000 - 86_399_999, 100_000_000) && !c.live(100_000_000 - 86_400_000, 100_000_000));
        c.apply_form(&form(&[("pubsub#item_expire", "")])).unwrap();
        assert_eq!((c.item_expire, c.live_after(5)), (None, i64::MIN));
        for bad in ["59", "0", "31536001", "-5", "soon"] {
            assert_eq!(c.apply_form(&form(&[("pubsub#item_expire", bad)])), Err(BadField("pubsub#item_expire".into())), "{bad}");
        }
        assert!(c.apply_form(&form(&[("pubsub#publish_model", "anyone")])).is_err());
        let want = form(&[("pubsub#publish_model", "subscribers")]);
        assert_eq!(NodeConfig::default().satisfies(&want), Err(BadField("pubsub#publish_model".into())));
    }

    #[test]
    fn only_ordinary_nodes_open_publishing() {
        let open = NodeConfig { publish_model: PublishModel::Open, ..NodeConfig::default() };
        assert!(fits_node("urn:xmpp:microblog:0:comments/x", &open).is_ok());
        let expiring = NodeConfig { item_expire: Some(3600), ..NodeConfig::default() };
        assert!(fits_node("urn:xmpp:avatar:metadata", &expiring).is_err());
        assert!(fits_node("urn:xmpp:pubsub-social-feed:stories:0", &expiring).is_ok());
        for node in
            ["urn:xmpp:bookmarks:1", "storage:bookmarks", "urn:xmpp:avatar:data", "urn:xmpp:avatar:metadata", "urn:xmpp:omemo:2:bundles"]
        {
            assert!(fits_node(node, &open).is_err(), "{node}");
            assert!(fits_node(node, &NodeConfig::default()).is_ok(), "{node}");
        }
        assert!(feed_node("urn:xmpp:microblog:0") && feed_node("urn:xmpp:microblog:0:comments/abc"));
        assert!(!feed_node("urn:xmpp:microblog:0:other") && !feed_node("urn:xmpp:bookmarks:1"));
    }

    #[test]
    fn legacy_bookmarks_reach_the_owner_and_avatars_keep_several_formats() {
        let legacy = defaults_for("storage:bookmarks");
        assert_eq!((legacy.access, legacy.send_last, legacy.max_items), (Access::Whitelist, SendLast::OnSubAndPresence, 1));
        assert_eq!(defaults_for("urn:xmpp:bookmarks:1").send_last, SendLast::Never);
        assert_eq!(defaults_for("urn:xmpp:avatar:data").max_items, AVATAR_DATA_ITEMS);
        assert_eq!(defaults_for("urn:xmpp:avatar:metadata").max_items, 1);
    }

    #[test]
    fn stored_json_tolerates_missing_fields() {
        let c: NodeConfig = serde_json::from_str(r#"{"access":"open"}"#).unwrap();
        assert_eq!(c.access, Access::Open);
        assert_eq!(c.max_items, 1);
    }
}
