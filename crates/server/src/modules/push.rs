//! Push Notifications (XEP-0357): apps register an app server (`<enable/>`), and when a message
//! arrives for a device that's offline or whose connection dropped (waiting for stream
//! resumption), the server publishes a notification to that app server, which wakes the app.
//!
//! Notifications say only that something arrived: no sender and no text, since they pass through
//! the app vendor's servers and the phone maker's. Each carries a priority
//! (`tigase:push:priority:0`): `high` for what a person should see (a message, a call), `normal`
//! for things that only change what's already shown (read markers, reactions, retractions), so
//! apps can sync those silently. `normal` ones are sent at most once a minute per registration.
//!
//! Apps can ask for more with Tigase's extensions (Siskin does), each advertised on the account
//! and read from `<enable/>` the way Tigase's server reads it (`tigase.xmpp.impl.push`):
//! - `tigase:push:encrypt:0`: the app hands over an AES-128-GCM key, and the sender, the text
//!   and a call's details go in a payload only the app can read. Text never leaves the server
//!   any other way.
//! - `tigase:push:filter:muted:0`: chats the app muted wake nothing.
//! - `tigase:push:filter:groupchat:0`: per room, always, only when mentioned, or never.
//! - `tigase:push:priority:0`, asked for with `<priority/>`: Tigase's `high` or `low`.
//! - `tigase:push:jingle:0`: call invitations (XEP-0353) wake the app as calls.
//!
//! Apps that asked for any of these also hear when offline messages were fetched (a
//! `message-count` of 0), so the account's other devices can clear what they showed.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use parking_lot::Mutex;
use quark_core::stanza::{ErrorType, IqType};
use quark_core::{ns, Condition, Element, Jid, StanzaError};

use super::mam::form;
use super::{ok_empty, Event, Flow, IqCtx, IqResult, IqTarget, Module, StanzaCtx};
use crate::db::{params, DbError, Migration};
use crate::server::{Host, Server};
use crate::sessions::SessionHandle;

pub static MIGRATION: Migration = Migration {
    module: "push",
    steps: &[
        "CREATE TABLE push_registrations (
        host TEXT NOT NULL,
        user TEXT NOT NULL,
        service TEXT NOT NULL,
        node TEXT NOT NULL,
        -- The device that registered, so it isn't woken while it's connected.
        resource TEXT,
        -- The publish-options form (the app server's secret), as XML.
        options TEXT,
        created INTEGER NOT NULL,
        PRIMARY KEY (host, user, service, node),
        FOREIGN KEY (host, user) REFERENCES accounts(host, user) ON DELETE CASCADE
    ) WITHOUT ROWID;",
        // Tigase's extensions the app asked for (encryption key, muted chats, room rules…), as
        // a `<settings/>` element.
        "ALTER TABLE push_registrations ADD COLUMN extensions TEXT;",
    ],
};

/// The priority extension Monal, Siskin and Prosody's `mod_cloud_notify_priority_tag` use.
pub const PRIORITY: &str = "tigase:push:priority:0";
pub const ENCRYPT: &str = "tigase:push:encrypt:0";
pub const AES_128_GCM: &str = "tigase:push:encrypt:aes-128-gcm";
pub const MUTED: &str = "tigase:push:filter:muted:0";
pub const GROUPCHAT: &str = "tigase:push:filter:groupchat:0";
pub const JINGLE: &str = "tigase:push:jingle:0";
pub const SUMMARY: &str = "urn:xmpp:push:summary";
pub const PUBLISH_OPTIONS: &str = "http://jabber.org/protocol/pubsub#publish-options";
const JINGLE_MESSAGE: &str = "urn:xmpp:jingle-message:0";
const JINGLE_RTP: &str = "urn:xmpp:jingle:apps:rtp:1";

/// The media of a call invitation (XEP-0353 `<description media='…'/>`).
fn call_media(action: &Element) -> impl Iterator<Item = &str> {
    action.children().filter(|d| d.is("description", JINGLE_RTP)).filter_map(|d| d.attr("media"))
}

/// Registrations kept per account; the oldest go first.
const MAX_PER_ACCOUNT: usize = 20;
const MAX_OPTIONS_BYTES: usize = 4 * 1024;
/// Muted chats and room rules kept per registration; the rest of a longer list is ignored.
const MAX_LIST: usize = 2_000;
/// The encrypted payload's size when the app doesn't say (`max-size`): Tigase's default, under
/// the 4 KiB APNs and FCM take.
const DEFAULT_MAX_SIZE: usize = 3_000;
const MAX_MAX_SIZE: usize = 4_096;
const MIN_MAX_SIZE: usize = 256;
/// Group chat members woken for one room message, at most.
pub const MAX_ROOM_MEMBERS: usize = 100;
const TIMEOUT: Duration = Duration::from_secs(30);
/// Least time between two `normal` notifications to one registration.
const NORMAL_EVERY_MS: i64 = 60_000;
/// What Tigase puts in the encrypted payload instead of an OMEMO message's fallback text.
const ENCRYPTED_BODY: &str = "New secure message. Open to see the message.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    High,
    Normal,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::High => "high",
            Priority::Normal => "normal",
        }
    }
}

/// Whether a message is worth a notification, and how urgent it is. Follows Prosody's
/// `mod_cloud_notify`: bodies, encrypted messages and call invitations are high; group chat
/// subjects, headlines and errors get nothing.
pub fn priority(msg: &Element) -> Option<Priority> {
    let kind = msg.attr("type").unwrap_or("normal");
    if matches!(kind, "headline" | "error") || msg.child_ns(ns::CARBONS).is_some() || msg.has_child("result", ns::MAM) {
        return None;
    }
    if kind == "groupchat" && msg.get_child("subject", ns::CLIENT).is_some() {
        return None;
    }
    let important = msg.has_child("encrypted", ns::OMEMO)
        || msg.has_child("encrypted", "urn:xmpp:omemo:2")
        || msg.has_child("x", "jabber:x:encrypted")
        || msg.has_child("openpgp", "urn:xmpp:openpgp:0")
        || msg.has_child("propose", JINGLE_MESSAGE)
        || msg.child_text("body", ns::CLIENT).is_some_and(|b| !b.trim().is_empty());
    if important {
        return Some(Priority::High);
    }
    // In a busy room every reaction would wake every phone.
    if kind != "groupchat" && super::mam::archivable(msg) {
        return Some(Priority::Normal);
    }
    None
}

/// The AES-128-GCM key an app gave for its notifications (`tigase:push:encrypt:0`).
#[derive(Clone, PartialEq, Eq)]
pub struct Encrypt {
    pub key: [u8; 16],
    /// The most bytes the encrypted payload may take (`max-size`).
    pub max_size: usize,
}

impl std::fmt::Debug for Encrypt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encrypt").field("max_size", &self.max_size).finish_non_exhaustive()
    }
}

/// When a room's messages wake the app (`tigase:push:filter:groupchat:0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allow {
    Always,
    /// Only messages that mention this nickname.
    Mentioned(String),
}

/// Tigase's push extensions an app asked for in `<enable/>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extensions {
    pub encrypt: Option<Encrypt>,
    /// Chats (bare JIDs) that wake nothing.
    pub muted: Vec<Jid>,
    /// Rules by room; rooms without one wake nothing. None: every room's messages do.
    pub groupchat: Option<Vec<(Jid, Allow)>>,
    /// Asked for Tigase's priorities, `high` or `low`.
    pub priority: bool,
    /// Call invitations wake the app as calls.
    pub jingle: bool,
}

impl Extensions {
    /// Whether the app asked for none of them (a plain XEP-0357 client).
    fn is_none(&self) -> bool {
        *self == Extensions::default()
    }

    /// Reads the extensions among `<enable/>`'s children (or a stored `<settings/>`'s).
    fn parse(el: &Element) -> Result<Extensions, StanzaError> {
        let mut ext =
            Extensions { priority: el.has_child("priority", PRIORITY), jingle: el.has_child("jingle", JINGLE), ..Default::default() };
        // Like Tigase, an algorithm it doesn't know leaves the notifications unencrypted.
        let aes = |e: &&Element| e.attr("alg").is_some_and(|a| a.eq_ignore_ascii_case("aes-128-gcm"));
        if let Some(e) = el.get_child("encrypt", ENCRYPT).filter(aes) {
            let key = base64::engine::general_purpose::STANDARD
                .decode(e.text_content().trim())
                .ok()
                .and_then(|k| <[u8; 16]>::try_from(k).ok())
                .ok_or_else(|| bad("The encryption key must be 16 bytes, in base64."))?;
            let max_size = e
                .attr("max-size")
                .and_then(|m| m.trim().parse::<usize>().ok())
                .map_or(DEFAULT_MAX_SIZE, |m| m.clamp(MIN_MAX_SIZE, MAX_MAX_SIZE));
            ext.encrypt = Some(Encrypt { key, max_size });
        }
        if let Some(m) = el.get_child("muted", MUTED) {
            ext.muted = m
                .children()
                .filter(|i| i.name() == "item")
                .filter_map(|i| Jid::parse(i.attr("jid")?).ok())
                .map(|j| j.to_bare())
                .take(MAX_LIST)
                .collect();
        }
        if let Some(g) = el.get_child("groupchat", GROUPCHAT) {
            let rule = |r: &Element| {
                let room = Jid::parse(r.attr("jid")?).ok()?.to_bare();
                match r.attr("allow")? {
                    "always" => Some((room, Allow::Always)),
                    "mentioned" => Some((room, Allow::Mentioned(r.attr("nick").filter(|n| !n.is_empty())?.to_string()))),
                    // "never", or anything else: the room is left out, which says the same.
                    _ => None,
                }
            };
            ext.groupchat = Some(g.children().filter(|r| r.name() == "room").filter_map(rule).take(MAX_LIST).collect());
        }
        Ok(ext)
    }

    /// What's stored: the extensions as Tigase's elements, in a `<settings/>`.
    fn to_element(&self) -> Option<Element> {
        if self.is_none() {
            return None;
        }
        let mut s = Element::new("settings", ns::PUSH);
        if let Some(e) = &self.encrypt {
            s.append(
                Element::new("encrypt", ENCRYPT)
                    .attr_set("alg", "aes-128-gcm")
                    .attr_set("max-size", e.max_size.to_string())
                    .text(base64::engine::general_purpose::STANDARD.encode(e.key)),
            );
        }
        if !self.muted.is_empty() {
            let items = self.muted.iter().map(|j| Element::new("item", MUTED).attr_set("jid", j.to_string()));
            s.append(Element::new("muted", MUTED).children_from(items));
        }
        if let Some(rules) = &self.groupchat {
            let rooms = rules.iter().map(|(room, allow)| {
                let r = Element::new("room", GROUPCHAT).attr_set("jid", room.to_string());
                match allow {
                    Allow::Always => r.attr_set("allow", "always"),
                    Allow::Mentioned(nick) => r.attr_set("allow", "mentioned").attr_set("nick", nick.as_str()),
                }
            });
            s.append(Element::new("groupchat", GROUPCHAT).children_from(rooms));
        }
        if self.priority {
            s.append(Element::new("priority", PRIORITY));
        }
        if self.jingle {
            s.append(Element::new("jingle", JINGLE));
        }
        Some(s)
    }

    /// Whether a message from `from` may wake the app (Tigase's muted, group chat and Jingle
    /// filters).
    fn allows(&self, from: &Jid, msg: &Element) -> bool {
        let sender = from.to_bare();
        if self.muted.contains(&sender) {
            return false;
        }
        if let (Some("groupchat"), Some(rules)) = (msg.attr("type"), &self.groupchat) {
            let allowed = rules.iter().find(|(room, _)| *room == sender).is_some_and(|(_, allow)| match allow {
                Allow::Always => true,
                Allow::Mentioned(nick) => msg.child_text("body", ns::CLIENT).is_some_and(|b| mentions(&b, nick)),
            });
            if !allowed {
                return false;
            }
        }
        match msg.child_ns(JINGLE_MESSAGE) {
            // Plain XEP-0357 apps get call signalling as before (an invitation is `high`).
            Some(_) if self.is_none() => true,
            // Tigase's JinglePushNotificationsExtension: call messages wake only apps that asked
            // for calls, and only the invitation does (a VoIP push the app can't report as a call
            // gets it killed by iOS); retract, accept, proceed and the rest wake nothing.
            Some(a) => self.jingle && a.name() == "propose",
            None => true,
        }
    }
}

/// Whether `body` mentions `nick`: case-insensitively, and only where the nickname isn't part of
/// a longer word (no letter or digit right before or after it), so "Al, look" mentions "al" and
/// "also" doesn't. Tigase's GroupchatFilter takes any substring, case and all; this is stricter
/// on purpose, so short nicknames don't wake the phone for every other word.
fn mentions(body: &str, nick: &str) -> bool {
    let (body, nick) = (body.to_lowercase(), nick.to_lowercase());
    !nick.is_empty()
        && body.match_indices(nick.as_str()).any(|(i, m)| {
            !body[..i].chars().next_back().is_some_and(char::is_alphanumeric)
                && !body[i + m.len()..].chars().next().is_some_and(char::is_alphanumeric)
        })
}

/// One app's registration (XEP-0357 §5).
#[derive(Debug, Clone, PartialEq)]
pub struct Registration {
    pub service: Jid,
    pub node: String,
    pub resource: Option<String>,
    pub options: Option<Element>,
    pub ext: Extensions,
    /// When the app last enabled it (`created`, which every `<enable/>` renews), ms.
    pub enabled: i64,
}

impl Registration {
    fn same(&self, other: &Registration) -> bool {
        self.service == other.service && self.node == other.node
    }
}

/// A registration by account, app server and node.
type Key = (Jid, Jid, String);

fn key(account: &Jid, reg: &Registration) -> Key {
    (account.to_bare(), reg.service.clone(), reg.node.clone())
}

#[derive(Default)]
struct State {
    /// Registrations by account; absent until first needed.
    regs: Mutex<HashMap<Jid, Arc<Vec<Registration>>>>,
    /// When each registration last got a `normal` notification.
    last_normal: Mutex<HashMap<Key, i64>>,
    /// The session (`SessionHandle::id`, which stream resumption keeps) that enabled each
    /// registration since this server started, to tell apart devices that bind the same resource.
    owners: Mutex<HashMap<Key, u64>>,
}

impl State {
    /// Forgets what's kept for registrations the account no longer has.
    fn prune(&self, account: &Jid, regs: &[Registration]) {
        let keep = |(a, s, n): &Key| a != account || regs.iter().any(|r| r.service == *s && r.node == *n);
        self.owners.lock().retain(|k, _| keep(k));
        self.last_normal.lock().retain(|k, _| keep(k));
    }
}

fn db_error(e: DbError) -> StanzaError {
    tracing::warn!(error = %e, "push registration storage");
    StanzaError::internal().with_text("Push notifications couldn't be set up right now.")
}

type Row = (String, String, Option<String>, Option<String>, Option<String>, i64);

fn read_rows(c: &rusqlite::Connection, h: &str, u: &str) -> rusqlite::Result<Vec<Registration>> {
    let mut s = c.prepare_cached(
        "SELECT service, node, resource, options, extensions, created FROM push_registrations WHERE host = ?1 AND user = ?2 ORDER BY created",
    )?;
    let rows = s.query_map(params![h, u], |r| -> rusqlite::Result<Row> {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (service, node, resource, options, ext, enabled) = row?;
        let Ok(service) = Jid::parse(&service) else { continue };
        let ext = ext.and_then(|x| Element::parse(&x).ok()).and_then(|x| Extensions::parse(&x).ok()).unwrap_or_default();
        out.push(Registration { service, node, resource, options: options.and_then(|x| Element::parse(&x).ok()), ext, enabled });
    }
    Ok(out)
}

/// The account's registrations, from the cache or the database.
pub async fn registrations(srv: &Server, account: &Jid) -> Result<Arc<Vec<Registration>>, DbError> {
    let account = account.to_bare();
    let st = srv.ext::<State>();
    if let Some(r) = st.regs.lock().get(&account) {
        return Ok(r.clone());
    }
    let (h, u) = (account.domain().to_string(), account.node().unwrap_or_default().to_string());
    let regs = srv.db.read(move |c| read_rows(c, &h, &u)).await?;
    // A change saved while this was loading already put the newer list in place.
    let r = st.regs.lock().entry(account).or_insert_with(|| Arc::new(regs)).clone();
    Ok(r)
}

fn bad(text: &str) -> StanzaError {
    StanzaError::bad_request().with_text(text.to_string())
}

fn service_attr(payload: &Element) -> Result<Jid, StanzaError> {
    let j = payload.attr("jid").ok_or_else(|| bad("Say which app server to use ('jid')."))?;
    Jid::parse(j).map_err(|_| StanzaError::new(Condition::JidMalformed).with_text(format!("'{j}' isn't a valid address.")))
}

/// What an `<enable/>` asks for.
struct Enable {
    service: Jid,
    node: String,
    options: Option<Element>,
    ext: Extensions,
}

/// Reads an `<enable/>`: the app server, its node, the publish options and the extensions.
fn parse_enable(payload: &Element) -> Result<Enable, StanzaError> {
    let service = service_attr(payload)?;
    let node = payload.attr("node").filter(|n| !n.is_empty()).ok_or_else(|| bad("Say which node to publish to ('node')."))?;
    let options = match payload.get_child("x", ns::DATA_FORMS) {
        None => None,
        Some(x) => {
            if form::value(x, "FORM_TYPE").as_deref() != Some(PUBLISH_OPTIONS) {
                return Err(bad("The form must be pubsub#publish-options."));
            }
            let mut x = x.clone();
            x.set_attr("type", "submit");
            x.strip_whitespace();
            if x.to_xml().len() > MAX_OPTIONS_BYTES {
                return Err(StanzaError::new(Condition::NotAcceptable).with_text("The publish options are too large."));
            }
            Some(x)
        }
    };
    Ok(Enable { service, node: node.to_string(), options, ext: Extensions::parse(payload)? })
}

/// What a notification is about: a message and who sent it or, without one, offline messages
/// having been fetched.
#[derive(Clone, Copy)]
pub struct About<'a> {
    pub msg: Option<(&'a Jid, &'a Element)>,
    pub prio: Priority,
}

/// `s` cut to at most `max` bytes, on a character boundary.
fn trim_to(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// The JSON that Tigase's EncryptedPushNotificationExtension encrypts, as Siskin decodes it
/// (`Payload` in Siskin's NotificationsManagerHelper.swift, `VoIPPayload` in CallManager.swift):
/// `unread`, `sender`, `type` (chat, groupchat or call), `nickname`, and a call's `sid`, `media`
/// and `features`; without the text, which goes in `message` (see [`sealed_payload`]). `call` is
/// the invitation when this push rings as a call.
fn payload(from: &Jid, msg: &Element, call: Option<&Element>) -> serde_json::Map<String, serde_json::Value> {
    let mut p = serde_json::Map::new();
    p.insert("unread".into(), 1.into());
    p.insert("sender".into(), from.to_bare().to_string().into());
    if msg.attr("type") == Some("groupchat") {
        p.insert("type".into(), "groupchat".into());
        if let Some(nick) = from.resource() {
            p.insert("nickname".into(), nick.into());
        }
    } else if let Some(a) = call {
        p.insert("type".into(), "call".into());
        // The caller's device, which the app answers.
        p.insert("sender".into(), from.to_string().into());
        p.insert("sid".into(), a.attr("id").into());
        let media: Vec<&str> = call_media(a).collect();
        p.insert("media".into(), media.into());
        let features: Vec<&str> = a.children().filter(|f| f.name() == "feature").map(Element::ns).collect();
        p.insert("features".into(), features.into());
    } else {
        p.insert("type".into(), "chat".into());
    }
    p
}

/// The length of a payload of `json` bytes once sealed (the 16-byte GCM tag appended) and in
/// padded base64: what `max-size` limits.
fn sealed_len(json: usize) -> usize {
    (json + 16).div_ceil(3) * 4
}

/// The payload as it's encrypted, with as much of the text as fits in the app's `max-size`
/// once sealed and in base64: the text is shortened on a character boundary, by a binary search
/// on its length (a dozen steps at most, since it never needs more than `max-size` bytes). None
/// when even the rest doesn't fit; the notification then goes without content.
fn sealed_payload(enc: &Encrypt, from: &Jid, msg: &Element, call: Option<&Element>) -> Option<String> {
    let mut p = payload(from, msg, call);
    let fits = |p: &serde_json::Map<String, serde_json::Value>| {
        let json = serde_json::Value::Object(p.clone()).to_string();
        (sealed_len(json.len()) <= enc.max_size).then_some(json)
    };
    let omemo = msg.has_child("encrypted", ns::OMEMO)
        || msg.has_child("encrypted", "urn:xmpp:omemo:1")
        || msg.has_child("encrypted", "urn:xmpp:omemo:2");
    let body = if omemo { Some(ENCRYPTED_BODY.to_string()) } else { msg.child_text("body", ns::CLIENT) };
    let Some(body) = body else { return fits(&p) };
    let body = trim_to(&body, enc.max_size);
    let with = |p: &mut serde_json::Map<String, serde_json::Value>, n: usize| {
        p.insert("message".into(), trim_to(body, n).into());
        fits(p)
    };
    if let Some(json) = with(&mut p, body.len()) {
        return Some(json);
    }
    let Some(mut best) = with(&mut p, 0) else {
        // Not even an empty text fits: the rest goes without it.
        p.remove("message");
        return fits(&p);
    };
    // The longest cut that fits: `lo` always does, `hi` is the most that might.
    let (mut lo, mut hi) = (0, body.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        match with(&mut p, mid) {
            Some(json) => (lo, best) = (mid, json),
            None => hi = mid - 1,
        }
    }
    Some(best)
}

/// `<encrypted xmlns='tigase:push:encrypt:0' iv='…' [type='voip']>…</encrypted>`: the payload
/// sealed with AES-128-GCM under a random 12-byte IV, the tag appended, both in base64. Only a
/// call invitation to an app that asked for calls (`tigase:push:jingle:0`) is a VoIP push.
fn encrypted(enc: &Encrypt, jingle: bool, from: &Jid, msg: &Element) -> Option<Element> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM as AES};
    let call = msg.get_child("propose", JINGLE_MESSAGE).filter(|_| jingle && msg.attr("type") != Some("groupchat"));
    let key = LessSafeKey::new(UnboundKey::new(&AES, &enc.key).ok()?);
    let iv: [u8; 12] = rand::random();
    let mut data = sealed_payload(enc, from, msg, call)?.into_bytes();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data).ok()?;
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut el = Element::new("encrypted", ENCRYPT).attr_set("iv", b64.encode(iv)).text(b64.encode(&data));
    if call.is_some() {
        el.set_attr("type", "voip");
    }
    Some(el)
}

/// The publish IQ for one notification (XEP-0357 §7).
pub fn notification(account: &Jid, reg: &Registration, about: About<'_>) -> Element {
    let mut note = Element::new("notification", ns::PUSH);
    match about.msg.and_then(|(from, msg)| encrypted(reg.ext.encrypt.as_ref()?, reg.ext.jingle, from, msg)) {
        // Tigase leaves the summary out when it encrypts.
        Some(e) => note.append(e),
        None => note.append(
            Element::new("x", ns::DATA_FORMS)
                .attr_set("type", "submit")
                .child(form::field("FORM_TYPE", SUMMARY))
                .child(form::field("message-count", if about.msg.is_some() { "1" } else { "0" })),
        ),
    }
    // Tigase adds the call beside the payload too, for app servers that ring without reading it.
    let propose = about.msg.filter(|(_, m)| m.attr("type") != Some("groupchat")).and_then(|(_, m)| m.get_child("propose", JINGLE_MESSAGE));
    if let (true, Some(p), Some(sid)) = (reg.ext.jingle, propose, propose.and_then(|p| p.attr("id"))) {
        note.append(
            Element::new("jingle", JINGLE)
                .attr_set("action", "propose")
                .attr_set("sid", sid)
                .children_from(call_media(p).map(|m| Element::new("media", JINGLE).text(m))),
        );
    }
    // Apps that asked get Tigase's two values (push.tigase.im may not know `normal`); the rest
    // get the high/normal of Prosody's `mod_cloud_notify_priority_tag`, which Monal's app
    // server reads without asking.
    let prio = match (reg.ext.priority, about.prio) {
        (true, Priority::High) => "high",
        (true, Priority::Normal) => "low",
        (false, p) => p.as_str(),
    };
    note.append(Element::new("priority", PRIORITY).text(prio));
    let mut pubsub = Element::new("pubsub", ns::PUBSUB)
        .child(Element::new("publish", ns::PUBSUB).attr_set("node", reg.node.clone()).child(Element::new("item", ns::PUBSUB).child(note)));
    if let Some(o) = &reg.options {
        pubsub.append(Element::new("publish-options", ns::PUBSUB).child(o.clone()));
    }
    Element::new("iq", ns::CLIENT)
        .attr_set("type", "set")
        .attr_set("from", account.to_string())
        .attr_set("to", reg.service.to_string())
        .child(pubsub)
}

/// Whether an app server's answer means the registration is dead (the app was removed or the
/// token revoked). Errors from the way there (unreachable server, timeouts) don't count.
fn is_permanent(e: &StanzaError) -> bool {
    matches!(e.kind, ErrorType::Cancel | ErrorType::Auth)
        && matches!(
            e.condition,
            Condition::ItemNotFound | Condition::NotAuthorized | Condition::Forbidden | Condition::RegistrationRequired | Condition::Gone
        )
}

async fn remove(srv: &Server, account: &Jid, service: &Jid, node: Option<&str>) -> Result<(), DbError> {
    let (h, u, s, n) =
        (account.domain().to_string(), account.node().unwrap_or_default().to_string(), service.to_string(), node.map(str::to_string));
    let regs = srv
        .db
        .write(move |t| {
            match &n {
                Some(n) => t.execute(
                    "DELETE FROM push_registrations WHERE host = ?1 AND user = ?2 AND service = ?3 AND node = ?4",
                    params![h, u, s, n],
                )?,
                None => t.execute("DELETE FROM push_registrations WHERE host = ?1 AND user = ?2 AND service = ?3", params![h, u, s])?,
            };
            read_rows(t, &h, &u)
        })
        .await?;
    let st = srv.ext::<State>();
    let bare = account.to_bare();
    st.prune(&bare, &regs);
    st.regs.lock().insert(bare, Arc::new(regs));
    Ok(())
}

/// A push notification this server sends to an app server (a pubsub publish of
/// `<notification xmlns='urn:xmpp:push:0'/>`).
pub fn is_notification(el: &Element) -> bool {
    el.name() == "iq"
        && el.attr("type") == Some("set")
        && el
            .get_child("pubsub", ns::PUBSUB)
            .and_then(|p| p.get_child("publish", ns::PUBSUB))
            .and_then(|p| p.get_child("item", ns::PUBSUB))
            .is_some_and(|i| i.has_child("notification", ns::PUSH))
}

/// Sends one notification, in the background (the app server may be slow, and delivery mustn't
/// wait for it), and drops the registration if the app server says it's gone.
fn send(srv: &Arc<Server>, account: &Jid, reg: &Registration, about: About<'_>) {
    let (srv, account, reg) = (srv.clone(), account.clone(), reg.clone());
    let iq = notification(&account, &reg, about);
    tokio::spawn(async move {
        match srv.request(iq, TIMEOUT).await {
            Ok(_) => {}
            Err(e) if is_permanent(&e) => {
                tracing::info!(account = %account, service = %reg.service, error = %e, "app server refused a push; removing the registration");
                if let Err(e) = remove(&srv, &account, &reg.service, Some(&reg.node)).await {
                    tracing::warn!(error = %e, "couldn't remove a push registration");
                }
            }
            Err(e) => tracing::debug!(account = %account, service = %reg.service, error = %e, "push notification failed"),
        }
    });
}

/// Whether the device behind `reg` is connected now (and not waiting to be resumed).
///
/// Devices are known by the resource they bound, but some apps give every device the same one
/// (every Siskin iPhone binds "iPhone"), and only one of them can be connected under it. So the
/// session that enabled each registration since this server started is remembered, and comes
/// first: a session connected under the resource that enabled another registration is another
/// device. Without that (after a restart, or a device that reconnected without enabling push
/// again), of the registrations under the resource the one enabled last counts as the connected
/// device. That's right when one phone left an old registration behind (its push token changed),
/// the common case; for two phones on one resource it wakes the wrong one until they enable push
/// again, which apps do when they next change their push settings.
fn device_connected(srv: &Server, account: &Jid, reg: &Registration, regs: &[Registration]) -> bool {
    let Some(r) = reg.resource.as_deref() else { return false };
    let Ok(full) = account.with_resource(r) else { return false };
    let Some(s) = srv.sessions.get(&full) else { return false };
    if s.flags.lock().hibernating {
        return false;
    }
    let st = srv.ext::<State>();
    let owners = st.owners.lock();
    let enabled_here = |o: &Registration| owners.get(&key(account, o)) == Some(&s.id);
    if enabled_here(reg) {
        return true;
    }
    if regs.iter().any(|o| !o.same(reg) && enabled_here(o)) {
        return false;
    }
    regs.iter().filter(|o| o.resource == reg.resource).max_by_key(|o| o.enabled).is_none_or(|newest| newest.same(reg))
}

/// Whether the device behind `reg` needs waking for a message to `to`: it's not connected, or
/// its connection dropped and the session waits to be resumed. No `to`: a room message for an
/// offline member, which no device took.
fn needs_wake(srv: &Server, account: &Jid, reg: &Registration, regs: &[Registration], to: Option<&Jid>, msg: &Element) -> bool {
    // Group chat traffic only goes to the device that joined.
    if let Some(to) = to {
        let room_traffic = msg.attr("type") == Some("groupchat") || to.is_full() && msg.has_child("x", ns::MUC_USER);
        if room_traffic && to.resource() != reg.resource.as_deref() {
            return false;
        }
    }
    !device_connected(srv, account, reg, regs)
}

/// Whether a `normal` notification to `reg` must wait: it had one less than a minute ago.
/// Otherwise records this one.
fn throttled(srv: &Server, account: &Jid, reg: &Registration, now: i64) -> bool {
    let st = srv.ext::<State>();
    let mut last = st.last_normal.lock();
    let k = key(account, reg);
    if last.get(&k).is_some_and(|t| now - t < NORMAL_EVERY_MS) {
        return true;
    }
    last.insert(k, now);
    false
}

/// Wakes the devices of `account` that need it for `msg` from `from`, on its way to `to` (the
/// account's bare JID or one of its devices; see [`needs_wake`]).
async fn wake(srv: &Arc<Server>, account: &Jid, from: &Jid, to: Option<&Jid>, msg: &Element) {
    let Some(prio) = priority(msg) else { return };
    let regs = match registrations(srv, account).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't read push registrations");
            return;
        }
    };
    let now = quark_core::time::now_ms();
    for reg in regs.iter() {
        if !reg.ext.allows(from, msg) || !needs_wake(srv, account, reg, &regs, to, msg) {
            continue;
        }
        if prio == Priority::Normal && throttled(srv, account, reg, now) {
            continue;
        }
        send(srv, account, reg, About { msg: Some((from, msg)), prio });
    }
}

/// A room message for members registered as offline members (Tigase's
/// `{http://tigase.org/protocol/muc}offline`, Siskin's per-room switch) with no device in the
/// room: their apps are woken as for a message to them, under their group chat filter, which
/// Siskin sets to always or mentions for such rooms. Accounts on this server with push on only,
/// [`MAX_ROOM_MEMBERS`] at most.
pub async fn room_members(srv: Arc<Server>, members: Vec<Jid>, msg: Element) {
    let Some(from) = msg.attr("from").and_then(|f| Jid::parse(f).ok()) else { return };
    for m in members.iter().take(MAX_ROOM_MEMBERS) {
        if m.node().is_some() && srv.host(m.domain()).is_some_and(|h| h.settings().push) {
            wake(&srv, m, &from, None, &msg).await;
        }
    }
}

/// Offline messages were handed to `session`. Tigase then tells the app servers, with a
/// `message-count` of 0, so the account's other devices can clear the notifications they
/// showed (Siskin does). Only registrations that asked for a Tigase extension get it, since it
/// would wake the others for nothing; never the fetching device's own, nor a connected one's;
/// and like any `normal` one, at most once a minute.
pub async fn offline_fetched(srv: &Arc<Server>, session: &SessionHandle) {
    let account = session.jid.to_bare();
    if !srv.host(account.domain()).is_some_and(|h| h.settings().push) {
        return;
    }
    let regs = match registrations(srv, &account).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't read push registrations");
            return;
        }
    };
    let now = quark_core::time::now_ms();
    for reg in regs.iter() {
        let mine = srv.ext::<State>().owners.lock().get(&key(&account, reg)) == Some(&session.id);
        if reg.ext.is_none() || mine || device_connected(srv, &account, reg, &regs) || throttled(srv, &account, reg, now) {
            continue;
        }
        send(srv, &account, reg, About { msg: None, prio: Priority::Normal });
    }
}

pub struct Push;

#[async_trait]
impl Module for Push {
    fn name(&self) -> &'static str {
        "cloud_notify"
    }

    fn migrations(&self) -> Vec<&'static Migration> {
        vec![&MIGRATION]
    }

    fn snapshot_names(&self, host: &Host) -> Vec<&'static str> {
        if host.settings().push {
            vec!["cloud_notify"]
        } else {
            Vec::new()
        }
    }

    /// Siskin asks for encryption only when the muted and group chat filters and priorities are
    /// all listed (`SiskinPushNotificationsModule.prepareExtensions`).
    fn account_features(&self, host: &Host) -> Vec<&'static str> {
        if host.settings().push {
            vec![ns::PUSH, PRIORITY, ENCRYPT, AES_128_GCM, MUTED, GROUPCHAT, JINGLE]
        } else {
            Vec::new()
        }
    }

    /// XEP-0357 puts the feature on the account, but some clients (ChatSecure) only look at the
    /// server's disco#info and report "no push support" without it, so it's listed there too,
    /// as ejabberd and Prosody do.
    fn server_features(&self, host: &Host) -> Vec<&'static str> {
        self.account_features(host)
    }

    fn iq_namespaces(&self) -> &'static [(&'static str, IqTarget)] {
        &[(ns::PUSH, IqTarget::Account), (ns::PUSH, IqTarget::Server)]
    }

    async fn handle_iq(&self, cx: &IqCtx<'_>) -> IqResult {
        let Some(account) = cx.local_sender() else { return Err(StanzaError::service_unavailable()) };
        if cx.to.node().is_some() && !cx.from_self() {
            return Err(StanzaError::forbidden().with_text("Only the account itself can set up its push notifications."));
        }
        if cx.kind != IqType::Set {
            return Err(StanzaError::bad_request());
        }
        let (h, u) = (account.domain().to_string(), account.node().unwrap_or_default().to_string());
        match cx.payload.name() {
            "enable" => {
                if !cx.host.settings().push {
                    return Err(StanzaError::service_unavailable().with_text("Push notifications are turned off on this server."));
                }
                let e = parse_enable(cx.payload)?;
                let k = (account.clone(), e.service.clone(), e.node.clone());
                let (s, node, resource) = (e.service.to_string(), e.node, cx.from.resource().map(str::to_string));
                let (options, ext) = (e.options.map(|o| o.to_xml()), e.ext.to_element().map(|x| x.to_xml()));
                let now = quark_core::time::now_ms();
                let regs = cx
                    .srv
                    .db
                    .write(move |t| {
                        t.execute(
                            "INSERT INTO push_registrations (host, user, service, node, resource, options, created, extensions)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                             ON CONFLICT(host, user, service, node) DO UPDATE SET resource = excluded.resource,
                                 options = excluded.options, created = excluded.created, extensions = excluded.extensions",
                            params![h, u, s, node, resource, options, now, ext],
                        )?;
                        t.execute(
                            "DELETE FROM push_registrations WHERE host = ?1 AND user = ?2 AND (service, node) NOT IN
                             (SELECT service, node FROM push_registrations WHERE host = ?1 AND user = ?2 ORDER BY created DESC LIMIT ?3)",
                            params![h, u, MAX_PER_ACCOUNT as i64],
                        )?;
                        read_rows(t, &h, &u)
                    })
                    .await
                    .map_err(db_error)?;
                let st = cx.srv.ext::<State>();
                st.prune(&account, &regs);
                if let Some(session) = cx.session {
                    st.owners.lock().insert(k, session.id);
                }
                st.regs.lock().insert(account, Arc::new(regs));
                ok_empty()
            }
            "disable" => {
                let service = service_attr(cx.payload)?;
                let node = cx.payload.attr("node").filter(|n| !n.is_empty());
                remove(cx.srv, &account, &service, node).await.map_err(db_error)?;
                ok_empty()
            }
            _ => Err(StanzaError::bad_request()),
        }
    }

    async fn message_in(&self, cx: &StanzaCtx<'_>, msg: &mut Element) -> Flow {
        if !cx.host.settings().push {
            return Flow::Continue;
        }
        let account = cx.to.to_bare();
        // What the account sends itself (notes to self) already shows on the sending device.
        if cx.from.to_bare() == account {
            return Flow::Continue;
        }
        wake(cx.srv, &account, cx.from, Some(cx.to), msg).await;
        Flow::Continue
    }

    async fn on_event(&self, srv: &Arc<Server>, ev: &Event) {
        if let Event::AccountDeleted { jid } = ev {
            let bare = jid.to_bare();
            let st = srv.ext::<State>();
            st.regs.lock().remove(&bare);
            st.prune(&bare, &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(xml: &str) -> Element {
        Element::parse(xml).unwrap()
    }

    fn j(s: &str) -> Jid {
        Jid::parse(s).unwrap()
    }

    fn reg(ext: Extensions) -> Registration {
        Registration { service: j("push.example"), node: "n1".into(), resource: Some("phone".into()), options: None, ext, enabled: 0 }
    }

    fn note(iq: &Element) -> &Element {
        iq.get_child("pubsub", ns::PUBSUB)
            .and_then(|p| p.get_child("publish", ns::PUBSUB))
            .and_then(|p| p.get_child("item", ns::PUBSUB))
            .and_then(|i| i.get_child("notification", ns::PUSH))
            .unwrap()
    }

    fn decrypt(key: &[u8; 16], enc: &Element) -> serde_json::Value {
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM as AES};
        let b64 = base64::engine::general_purpose::STANDARD;
        let iv: [u8; 12] = b64.decode(enc.attr("iv").unwrap()).unwrap().try_into().unwrap();
        let mut data = b64.decode(enc.text_content()).unwrap();
        let k = LessSafeKey::new(UnboundKey::new(&AES, key).unwrap());
        let plain = k.open_in_place(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut data).unwrap();
        serde_json::from_slice(plain).unwrap()
    }

    #[test]
    fn priorities_follow_what_people_see() {
        assert_eq!(priority(&msg("<message xmlns='jabber:client' type='chat'><body>hi</body></message>")), Some(Priority::High));
        assert_eq!(
            priority(&msg("<message xmlns='jabber:client' type='chat'><encrypted xmlns='eu.siacs.conversations.axolotl'/></message>")),
            Some(Priority::High)
        );
        assert_eq!(
            priority(&msg("<message xmlns='jabber:client'><propose xmlns='urn:xmpp:jingle-message:0' id='c1'/></message>")),
            Some(Priority::High)
        );
        assert_eq!(
            priority(&msg("<message xmlns='jabber:client' type='chat'><displayed xmlns='urn:xmpp:chat-markers:0' id='m1'/></message>")),
            Some(Priority::Normal)
        );
        assert_eq!(
            priority(&msg(
                "<message xmlns='jabber:client' type='chat'><composing xmlns='http://jabber.org/protocol/chatstates'/></message>"
            )),
            None
        );
        // An empty body is nothing to read, but still part of the conversation.
        assert_eq!(priority(&msg("<message xmlns='jabber:client' type='chat'><body>  </body></message>")), Some(Priority::Normal));
        assert_eq!(priority(&msg("<message xmlns='jabber:client' type='headline'><body>x</body></message>")), None);
        assert_eq!(priority(&msg("<message xmlns='jabber:client' type='groupchat'><subject>t</subject><body>x</body></message>")), None);
        assert_eq!(priority(&msg("<message xmlns='jabber:client' type='groupchat'><body>x</body></message>")), Some(Priority::High));
        assert_eq!(
            priority(&msg("<message xmlns='jabber:client' type='groupchat'><reactions xmlns='urn:xmpp:reactions:0' id='a'/></message>")),
            None
        );
    }

    #[test]
    fn enable_needs_a_service_node_and_the_right_form() {
        let e = msg("<enable xmlns='urn:xmpp:push:0' jid='Push.Example' node='n1'><x xmlns='jabber:x:data' type='submit'>\
             <field var='FORM_TYPE'><value>http://jabber.org/protocol/pubsub#publish-options</value></field>\
             <field var='secret'><value>s3</value></field></x></enable>");
        let e = parse_enable(&e).unwrap();
        assert_eq!(e.service.to_string(), "push.example");
        assert_eq!(e.node, "n1");
        assert_eq!(e.options.as_ref().and_then(|o| form::value(o, "secret")).as_deref(), Some("s3"));
        assert_eq!(e.ext, Extensions::default());
        assert!(parse_enable(&msg("<enable xmlns='urn:xmpp:push:0' jid='push.example'/>")).is_err());
        assert!(parse_enable(&msg("<enable xmlns='urn:xmpp:push:0' node='n'/>")).is_err());
        assert!(parse_enable(&msg(
            "<enable xmlns='urn:xmpp:push:0' jid='p.example' node='n'><x xmlns='jabber:x:data'><field var='FORM_TYPE'><value>other</value></field></x></enable>"
        ))
        .is_err());
    }

    /// Siskin's `<enable/>`, as Martin's TigasePushNotificationsModule writes it.
    const SISKIN_ENABLE: &str = "<enable xmlns='urn:xmpp:push:0' jid='push.tigase.im' node='n1'>\
        <groupchat xmlns='tigase:push:filter:groupchat:0'><room jid='Tea@rooms.example' allow='always'/>\
        <room jid='work@rooms.example' allow='mentioned' nick='bob'/><room jid='x@rooms.example' allow='never'/></groupchat>\
        <muted xmlns='tigase:push:filter:muted:0'><item jid='noisy@example/phone'/></muted>\
        <priority xmlns='tigase:push:priority:0'/>\
        <encrypt xmlns='tigase:push:encrypt:0' alg='aes-128-gcm' max-size='2000'>AAECAwQFBgcICQoLDA0ODw==</encrypt>\
        <jingle xmlns='tigase:push:jingle:0'/></enable>";

    #[test]
    fn tigase_extensions_are_read_and_stored_as_sent() {
        let ext = parse_enable(&msg(SISKIN_ENABLE)).unwrap().ext;
        assert_eq!(ext.encrypt, Some(Encrypt { key: core::array::from_fn(|i| i as u8), max_size: 2000 }));
        assert_eq!(ext.muted, vec![j("noisy@example")]);
        assert_eq!(
            ext.groupchat,
            Some(vec![(j("tea@rooms.example"), Allow::Always), (j("work@rooms.example"), Allow::Mentioned("bob".into()))])
        );
        assert!(ext.priority && ext.jingle);
        let stored = Element::parse(&ext.to_element().unwrap().to_xml()).unwrap();
        assert_eq!(Extensions::parse(&stored).unwrap(), ext);
        assert!(Extensions::default().to_element().is_none());

        let bad_key = "<enable xmlns='urn:xmpp:push:0' jid='p' node='n'><encrypt xmlns='tigase:push:encrypt:0' alg='aes-128-gcm'>AAEC</encrypt></enable>";
        assert!(parse_enable(&msg(bad_key)).is_err());
        let other_alg =
            "<enable xmlns='urn:xmpp:push:0' jid='p' node='n'><encrypt xmlns='tigase:push:encrypt:0' alg='rot13'>x</encrypt></enable>";
        assert_eq!(parse_enable(&msg(other_alg)).unwrap().ext.encrypt, None);
    }

    #[test]
    fn the_filters_follow_tigase() {
        let ext = parse_enable(&msg(SISKIN_ENABLE)).unwrap().ext;
        let gc = |body: &str| msg(&format!("<message xmlns='jabber:client' type='groupchat'><body>{body}</body></message>"));
        let chat = msg("<message xmlns='jabber:client' type='chat'><body>hi</body></message>");
        assert!(ext.allows(&j("tea@rooms.example/al"), &gc("anything")));
        assert!(!ext.allows(&j("work@rooms.example/al"), &gc("anything")));
        assert!(ext.allows(&j("work@rooms.example/al"), &gc("hey bob, look")));
        assert!(!ext.allows(&j("x@rooms.example/al"), &gc("bob")), "never");
        assert!(!ext.allows(&j("other@rooms.example/al"), &gc("bob")), "rooms without a rule");
        assert!(!ext.allows(&j("noisy@example/laptop"), &chat), "muted");
        assert!(ext.allows(&j("alice@example/laptop"), &chat));
        // Call signalling: only the invitation, and only to apps that asked for calls.
        let alice = j("alice@example/laptop");
        let jmi =
            |action: &str| msg(&format!("<message xmlns='jabber:client'><{action} xmlns='urn:xmpp:jingle-message:0' id='c1'/></message>"));
        assert!(ext.allows(&alice, &jmi("propose")));
        for action in ["retract", "accept", "proceed", "reject"] {
            assert!(!ext.allows(&alice, &jmi(action)), "{action}");
        }
        let no_calls = Extensions { priority: true, ..Default::default() };
        assert!(!no_calls.allows(&alice, &jmi("propose")));
        assert!(!no_calls.allows(&alice, &jmi("retract")));
        // Without extensions, everything goes as before.
        assert!(Extensions::default().allows(&j("x@rooms.example/al"), &gc("hi")));
        assert!(Extensions::default().allows(&alice, &jmi("propose")));
        assert!(Extensions::default().allows(&alice, &jmi("retract")));
    }

    #[test]
    fn mentions_are_whole_words_in_any_case() {
        assert!(mentions("hey bob, look", "bob"));
        assert!(mentions("Al, look", "al"));
        assert!(mentions("BOB!", "Bob"));
        assert!(mentions("ask Éva", "éva"));
        assert!(mentions("bob", "bob"));
        assert!(mentions("also al", "al"), "a later whole-word use still counts");
        assert!(!mentions("also", "al"));
        assert!(!mentions("bobby", "bob"));
        assert!(!mentions("al2", "al"));
        assert!(!mentions("anything", ""));
    }

    #[test]
    fn notifications_carry_no_content_but_do_carry_the_secret_and_priority() {
        let mut r = reg(Extensions::default());
        r.options = Some(msg("<x xmlns='jabber:x:data' type='submit'><field var='FORM_TYPE'><value>http://jabber.org/protocol/pubsub#publish-options</value></field><field var='secret'><value>s3</value></field></x>"));
        let m = msg("<message xmlns='jabber:client' type='chat'><body>the plan</body></message>");
        let alice = j("alice@quark.test/laptop");
        let iq = notification(&j("bob@quark.test"), &r, About { msg: Some((&alice, &m)), prio: Priority::High });
        assert_eq!(iq.attr("to"), Some("push.example"));
        assert_eq!(iq.attr("from"), Some("bob@quark.test"));
        let pubsub = iq.get_child("pubsub", ns::PUBSUB).unwrap();
        assert_eq!(pubsub.get_child("publish", ns::PUBSUB).unwrap().attr("node"), Some("n1"));
        let n = note(&iq);
        assert_eq!(n.child_text("priority", PRIORITY).as_deref(), Some("high"));
        let summary = n.get_child("x", ns::DATA_FORMS).unwrap();
        assert_eq!(form::value(summary, "FORM_TYPE").as_deref(), Some(SUMMARY));
        assert_eq!(form::value(summary, "message-count").as_deref(), Some("1"));
        assert!(!iq.to_xml().contains("plan") && !iq.to_xml().contains("alice"), "{iq}");
        let opts = pubsub.get_child("publish-options", ns::PUBSUB).unwrap().get_child("x", ns::DATA_FORMS).unwrap();
        assert_eq!(form::value(opts, "secret").as_deref(), Some("s3"));
        let iq = notification(&j("bob@quark.test"), &r, About { msg: Some((&alice, &m)), prio: Priority::Normal });
        assert_eq!(note(&iq).child_text("priority", PRIORITY).as_deref(), Some("normal"));
    }

    #[test]
    fn apps_that_ask_get_tigase_priorities() {
        let r = reg(Extensions { priority: true, ..Default::default() });
        let m = msg("<message xmlns='jabber:client' type='chat'><body>x</body></message>");
        let alice = j("alice@quark.test/laptop");
        let iq = notification(&j("bob@quark.test"), &r, About { msg: Some((&alice, &m)), prio: Priority::High });
        assert_eq!(note(&iq).child_text("priority", PRIORITY).as_deref(), Some("high"));
        let iq = notification(&j("bob@quark.test"), &r, About { msg: None, prio: Priority::Normal });
        assert_eq!(note(&iq).child_text("priority", PRIORITY).as_deref(), Some("low"));
        let summary = note(&iq).get_child("x", ns::DATA_FORMS).unwrap();
        assert_eq!(form::value(summary, "message-count").as_deref(), Some("0"));
    }

    #[test]
    fn encrypted_notifications_hold_what_siskin_reads() {
        let key = [7u8; 16];
        let r = reg(Extensions { encrypt: Some(Encrypt { key, max_size: 3000 }), jingle: true, ..Default::default() });
        let bob = j("bob@quark.test");

        let m = msg("<message xmlns='jabber:client' type='chat'><body>the plan</body></message>");
        let alice = j("alice@quark.test/laptop");
        let iq = notification(&bob, &r, About { msg: Some((&alice, &m)), prio: Priority::High });
        let n = note(&iq);
        assert!(n.get_child("x", ns::DATA_FORMS).is_none(), "{n}");
        let enc = n.get_child("encrypted", ENCRYPT).unwrap();
        assert_eq!(enc.attr("type"), None);
        let p = decrypt(&key, enc);
        assert_eq!(p, serde_json::json!({"unread": 1, "sender": "alice@quark.test", "type": "chat", "message": "the plan"}));

        let m = msg("<message xmlns='jabber:client' type='groupchat'><body>hi all</body></message>");
        let room = j("tea@rooms.quark.test/Al");
        let iq = notification(&bob, &r, About { msg: Some((&room, &m)), prio: Priority::High });
        let p = decrypt(&key, note(&iq).get_child("encrypted", ENCRYPT).unwrap());
        assert_eq!(p["type"], "groupchat");
        assert_eq!(p["sender"], "tea@rooms.quark.test");
        assert_eq!(p["nickname"], "Al");
        assert_eq!(p["message"], "hi all");

        let m = msg("<message xmlns='jabber:client' type='chat'><body>I sent you an OMEMO encrypted message</body>\
            <encrypted xmlns='eu.siacs.conversations.axolotl'/></message>");
        let iq = notification(&bob, &r, About { msg: Some((&alice, &m)), prio: Priority::High });
        assert_eq!(decrypt(&key, note(&iq).get_child("encrypted", ENCRYPT).unwrap())["message"], ENCRYPTED_BODY);

        let call = msg("<message xmlns='jabber:client'><propose xmlns='urn:xmpp:jingle-message:0' id='c1'>\
            <description xmlns='urn:xmpp:jingle:apps:rtp:1' media='audio'/><description xmlns='urn:xmpp:jingle:apps:rtp:1' media='video'/>\
            </propose></message>");
        let iq = notification(&bob, &r, About { msg: Some((&alice, &call)), prio: Priority::High });
        let enc = note(&iq).get_child("encrypted", ENCRYPT).unwrap();
        assert_eq!(enc.attr("type"), Some("voip"));
        let p = decrypt(&key, enc);
        assert_eq!(p["type"], "call");
        assert_eq!(p["sender"], "alice@quark.test/laptop");
        assert_eq!(p["sid"], "c1");
        assert_eq!(p["media"], serde_json::json!(["audio", "video"]));
        let jingle = note(&iq).get_child("jingle", JINGLE).unwrap();
        assert_eq!((jingle.attr("action"), jingle.attr("sid")), (Some("propose"), Some("c1")));

        // Call signalling other than the invitation is never a VoIP push, nor is an invitation
        // to an app that didn't ask for calls.
        let accept = msg("<message xmlns='jabber:client'><accept xmlns='urn:xmpp:jingle-message:0' id='c1'/></message>");
        let iq = notification(&bob, &r, About { msg: Some((&alice, &accept)), prio: Priority::High });
        let enc = note(&iq).get_child("encrypted", ENCRYPT).unwrap();
        assert_eq!(enc.attr("type"), None);
        assert_eq!(decrypt(&key, enc), serde_json::json!({"unread": 1, "sender": "alice@quark.test", "type": "chat"}));
        assert!(note(&iq).get_child("jingle", JINGLE).is_none());
        let no_calls = reg(Extensions { encrypt: Some(Encrypt { key, max_size: 3000 }), ..Default::default() });
        let iq = notification(&bob, &no_calls, About { msg: Some((&alice, &call)), prio: Priority::High });
        let enc = note(&iq).get_child("encrypted", ENCRYPT).unwrap();
        assert_eq!(enc.attr("type"), None);
        assert_eq!(decrypt(&key, enc)["type"], "chat");
        // An invitation in a group chat isn't a call to this person.
        let gc_call = msg("<message xmlns='jabber:client' type='groupchat'><propose xmlns='urn:xmpp:jingle-message:0' id='c2'/></message>");
        let room = j("tea@rooms.quark.test/Al");
        let iq = notification(&bob, &r, About { msg: Some((&room, &gc_call)), prio: Priority::High });
        assert!(note(&iq).get_child("jingle", JINGLE).is_none());
        assert_eq!(note(&iq).get_child("encrypted", ENCRYPT).unwrap().attr("type"), None);
    }

    #[test]
    fn encrypted_notifications_fit_the_apps_size() {
        let key = [7u8; 16];
        let r = reg(Extensions { encrypt: Some(Encrypt { key, max_size: 256 }), ..Default::default() });
        let bob = j("bob@quark.test");
        // Escaping doubles quotes and newlines, and the sender and nickname take room too.
        let body = "\"quoted\"\n\u{e9}".repeat(100);
        let m = Element::new("message", ns::CLIENT).attr_set("type", "groupchat").text_child("body", ns::CLIENT, body.as_str());
        let from = j(&format!("{}@rooms.quark.test/{}", "r".repeat(40), "n".repeat(40)));
        let iq = notification(&bob, &r, About { msg: Some((&from, &m)), prio: Priority::High });
        let enc = note(&iq).get_child("encrypted", ENCRYPT).unwrap();
        assert!(enc.text_content().len() <= 256, "{}", enc.text_content().len());
        let p = decrypt(&key, enc);
        let text = p["message"].as_str().unwrap();
        assert!(!text.is_empty() && body.starts_with(text), "{text:?}");
        assert_eq!(p["nickname"], "n".repeat(40));
        // As much as fits: one more character wouldn't.
        let next = body[text.len()..].chars().next().unwrap();
        let mut more = payload(&from, &m, None);
        more.insert("message".into(), format!("{text}{next}").into());
        assert!(sealed_len(serde_json::Value::Object(more).to_string().len()) > 256);

        // With no room for any text, it goes without; with no room for the rest either, the
        // notification says nothing at all.
        let rest = |from: &Jid| serde_json::Value::Object(payload(from, &m, None)).to_string().len();
        let from = (1..200)
            .map(|n| j(&format!("r@rooms.quark.test/{}", "n".repeat(n))))
            .find(|f| sealed_len(rest(f)) <= 256 && sealed_len(rest(f) + r#","message":"""#.len()) > 256)
            .unwrap();
        let p = sealed_payload(&Encrypt { key, max_size: 256 }, &from, &m, None).unwrap();
        assert!(!p.contains("message"), "{p}");
        let from = j(&format!("{}@rooms.quark.test/{}", "r".repeat(100), "n".repeat(100)));
        let iq = notification(&bob, &r, About { msg: Some((&from, &m)), prio: Priority::High });
        assert!(note(&iq).get_child("encrypted", ENCRYPT).is_none());
        assert!(!iq.to_xml().contains("quoted"), "{iq}");
        assert_eq!(form::value(note(&iq).get_child("x", ns::DATA_FORMS).unwrap(), "message-count").as_deref(), Some("1"));
    }

    #[test]
    fn only_the_app_servers_own_refusals_remove_a_registration() {
        assert!(is_permanent(&StanzaError::item_not_found()));
        assert!(is_permanent(&StanzaError::new(Condition::NotAuthorized)));
        assert!(!is_permanent(&StanzaError::new(Condition::RemoteServerNotFound)));
        assert!(!is_permanent(&StanzaError::new(Condition::RemoteServerTimeout)));
        assert!(!is_permanent(&StanzaError::item_not_found().with_type(ErrorType::Wait)));
        assert!(!is_permanent(&StanzaError::internal()));
    }
}
