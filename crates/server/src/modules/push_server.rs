//! A push app server (XEP-0357) on `pushServer.host`: phones register here, servers (this one
//! or any other) publish to it when a message waits, and it hands a wake-up to the HTTPS gateway
//! in `[push_gateway]`, which holds the app's APNs or FCM key.
//!
//! Registration follows Conversations' p2 app server: the ad-hoc command `register-push-apns`
//! (or `-fcm`) with the device's token and id returns a node and a secret, which the app passes
//! to its own server in `<enable/>`. A device registering again keeps its node and gets a new
//! secret. Only a hash of the secret is stored.
//!
//! A publish counts when it comes from the registering account's domain and carries the secret.
//! What reaches the gateway is the token, the app's topic and environment, the priority, the
//! account label the app chose and the message count: no sender, no text. The request is signed
//! with HMAC-SHA256, and a gateway answer of 410 (the token is dead), or another 4xx about the
//! device, removes the node.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use quark_core::stanza::{error_reply, iq_result, IqType};
use quark_core::{ns, Condition, Element, ErrorType, Jid, StanzaError};
use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::forms::Values;
use super::{Component, Event, Module};
use crate::config::PushGatewaySection;
use crate::db::{params, DbError, Migration, OptionalExtension};
use crate::server::{Host, Server};

pub static MIGRATION: Migration = Migration {
    module: "push_server",
    steps: &["CREATE TABLE push_server_nodes (
        -- The component the node belongs to (push.example.com).
        service TEXT NOT NULL,
        node TEXT NOT NULL,
        -- The bare JID that registered, and its domain, the only one that may publish.
        owner TEXT NOT NULL,
        owner_domain TEXT NOT NULL,
        -- apns or fcm, and the app's own id for the device, so registering again updates it.
        platform TEXT NOT NULL,
        device TEXT NOT NULL,
        token TEXT NOT NULL,
        topic TEXT,
        environment TEXT,
        account TEXT,
        secret_hash BLOB NOT NULL,
        created INTEGER NOT NULL,
        -- Last registration or push, for expiry.
        used INTEGER NOT NULL,
        PRIMARY KEY (service, node),
        UNIQUE (service, owner, platform, device)
    ) WITHOUT ROWID;
    CREATE INDEX push_server_nodes_by_owner ON push_server_nodes (owner, used);
    CREATE INDEX push_server_nodes_by_domain ON push_server_nodes (service, owner_domain);
    CREATE INDEX push_server_nodes_by_used ON push_server_nodes (used);"],
};

pub const PUBLISH_OPTIONS: &str = "http://jabber.org/protocol/pubsub#publish-options";
const SUMMARY: &str = "urn:xmpp:push:summary";
const PRIORITY: &str = "tigase:push:priority:0";
/// What the gateway signature covers starts with this, so it can't be replayed as anything else.
pub const SIGNATURE_CONTEXT: &str = "quark-push-v1";

/// Devices registered from one other server at most, so a hostile one can't fill the table.
const MAX_PER_REMOTE_DOMAIN: i64 = 1000;
/// Gateway requests in flight at once; more are refused for the publisher to retry.
const MAX_IN_FLIGHT: usize = 64;
const GATEWAY_TIMEOUT: Duration = Duration::from_secs(10);
const SWEEP_EVERY: Duration = Duration::from_secs(3600);
const DAY_MS: i64 = 86_400_000;
/// A push refreshes a node's `used` time at most this often, to spare the database.
const TOUCH_EVERY_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Apns,
    Fcm,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Apns => "apns",
            Platform::Fcm => "fcm",
        }
    }
    fn from_str(s: &str) -> Option<Platform> {
        match s {
            "apns" => Some(Platform::Apns),
            "fcm" => Some(Platform::Fcm),
            _ => None,
        }
    }
    /// The form field holding the device id: Conversations sends `android-id` for FCM.
    fn device_field(self) -> &'static str {
        match self {
            Platform::Apns => "device-id",
            Platform::Fcm => "android-id",
        }
    }
}

/// The ad-hoc commands, by node: (register?, platform, name).
const COMMANDS: &[(&str, bool, Platform, &str)] = &[
    ("register-push-apns", true, Platform::Apns, "Register an Apple device"),
    ("unregister-push-apns", false, Platform::Apns, "Unregister an Apple device"),
    ("register-push-fcm", true, Platform::Fcm, "Register an Android device"),
    ("unregister-push-fcm", false, Platform::Fcm, "Unregister an Android device"),
];

/// A registered device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub platform: Platform,
    pub token: String,
    pub topic: Option<String>,
    pub environment: Option<String>,
    pub account: Option<String>,
}

/// One wake-up for the gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wake {
    /// Random, so the gateway can drop a replayed request.
    pub id: String,
    pub ts: i64,
    pub device: Device,
    pub high: bool,
    pub count: u32,
}

impl Wake {
    fn priority(&self) -> &'static str {
        if self.high {
            "high"
        } else {
            "normal"
        }
    }

    /// The text the signature covers: every field of the body, one per line, in a fixed order.
    /// None of them can hold a line break, so no two bodies share it.
    pub fn signed_text(&self, key_id: &str) -> String {
        let d = &self.device;
        [
            SIGNATURE_CONTEXT,
            key_id,
            &self.id,
            &self.ts.to_string(),
            d.platform.as_str(),
            &d.token,
            d.topic.as_deref().unwrap_or_default(),
            d.environment.as_deref().unwrap_or_default(),
            self.priority(),
            d.account.as_deref().unwrap_or_default(),
            &self.count.to_string(),
        ]
        .join("\n")
    }

    pub fn body(&self, key_id: &str) -> serde_json::Value {
        let d = &self.device;
        serde_json::json!({
            "v": 1,
            "key": key_id,
            "id": self.id,
            "ts": self.ts,
            "platform": d.platform.as_str(),
            "token": d.token,
            "topic": d.topic,
            "environment": d.environment,
            "priority": self.priority(),
            "account": d.account,
            "count": self.count,
        })
    }
}

/// The `X-Quark-Signature` header value for a wake-up.
pub fn signature(secret: &str, signed: &str) -> String {
    let mut m = <Hmac<Sha256>>::new_from_slice(secret.as_bytes()).expect("HMAC takes keys of any length");
    m.update(signed.as_bytes());
    format!("v1={}", hex::encode(m.finalize().into_bytes()))
}

fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// Whether `given` is the secret behind `stored`, in time that doesn't depend on where they differ.
fn secret_matches(stored: &[u8], given: &str) -> bool {
    stored.len() == 32 && bool::from(hash(given).ct_eq(stored))
}

fn random(bytes: usize) -> Vec<u8> {
    let mut b = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut b);
    b
}

/// Characters an identifier the app hands us may use: no spaces, no line breaks.
fn plain(s: &str, max: usize, extra: &[u8]) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

/// Reads and checks a registration form. Errors are sentences for the app's developer.
fn parse_device(platform: Platform, v: &Values) -> Result<(String, Device), StanzaError> {
    let bad = |t: &str| StanzaError::bad_request().with_text(t.to_string());
    let get = |k: &str| v.get(k).map(str::trim).filter(|s| !s.is_empty());
    let device_id =
        get(platform.device_field()).or_else(|| get("device-id")).ok_or_else(|| bad("Say which device this is ('device-id')."))?;
    if !plain(device_id, 128, b"._:-") {
        return Err(bad("The device id may only hold letters, digits, dots, colons, dashes and underscores (128 at most)."));
    }
    let token = get("token").ok_or_else(|| bad("Send the device's push token ('token')."))?;
    let token = match platform {
        Platform::Apns if plain(token, 200, b"") && token.len() >= 32 && token.bytes().all(|b| b.is_ascii_hexdigit()) => {
            token.to_ascii_lowercase()
        }
        Platform::Apns => return Err(bad("An APNs token is hexadecimal.")),
        Platform::Fcm if plain(token, 4096, b"_:-") => token.to_string(),
        Platform::Fcm => return Err(bad("That isn't an FCM token.")),
    };
    let topic = get("topic").map(str::to_string);
    if topic.as_deref().is_some_and(|t| !plain(t, 255, b".-_")) {
        return Err(bad("The topic is the app's bundle id, like com.example.app."));
    }
    let environment = match (platform, get("environment")) {
        (Platform::Apns, None | Some("production")) => Some("production".to_string()),
        (Platform::Apns, Some("sandbox" | "development")) => Some("sandbox".to_string()),
        (Platform::Apns, Some(_)) => return Err(bad("The environment is production or sandbox.")),
        (Platform::Fcm, _) => None,
    };
    let account = get("account").map(str::to_string);
    if account.as_deref().is_some_and(|a| !plain(a, 128, b"._:@+=/-")) {
        return Err(bad("The account label may hold letters, digits and ._:@+=/- (128 at most)."));
    }
    Ok((device_id.to_string(), Device { platform, token, topic, environment, account }))
}

/// What a publish asks for: the node, the secret, the priority and the message count.
#[derive(Debug, PartialEq, Eq)]
struct Publish {
    node: String,
    secret: String,
    high: bool,
    count: u32,
}

/// Reads a notification publish (XEP-0357 §7). Anything besides the count and the priority (a
/// sender, a body) is ignored, never forwarded.
fn parse_publish(pubsub: &Element) -> Result<Publish, StanzaError> {
    let publish = pubsub.get_child("publish", ns::PUBSUB).ok_or_else(StanzaError::bad_request)?;
    let node = publish.attr("node").filter(|n| !n.is_empty() && n.len() <= 256).ok_or_else(StanzaError::bad_request)?;
    let secret = pubsub
        .get_child("publish-options", ns::PUBSUB)
        .and_then(|o| o.get_child("x", ns::DATA_FORMS))
        .map(Values::parse)
        .filter(|v| v.form_type() == Some(PUBLISH_OPTIONS))
        .and_then(|v| v.get("secret").map(str::to_string))
        .ok_or_else(|| StanzaError::forbidden().with_text("A push needs the secret from the registration."))?;
    let note = publish.get_child("item", ns::PUBSUB).and_then(|i| i.get_child("notification", ns::PUSH));
    let summary = note.and_then(|n| n.get_child("x", ns::DATA_FORMS)).map(Values::parse).filter(|v| v.form_type() == Some(SUMMARY));
    let count = summary.as_ref().and_then(|v| v.get("message-count")).and_then(|c| c.trim().parse().ok()).unwrap_or(1);
    // Servers that don't say (most but Quark, Tigase and Prosody with the priority tag) get the
    // alert path: a silent push iOS may hold back is worse than an extension finding nothing.
    let high = note.and_then(|n| n.child_text("priority", PRIORITY)).as_deref().map(str::trim) != Some("normal");
    Ok(Publish { node: node.to_string(), secret, high, count })
}

/// What the gateway said.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Delivered,
    /// 410: the token will never work again.
    Unregistered,
    /// Another 4xx about the device (its token, its platform): the wake-up can never work.
    Refused,
    /// 429: slow down.
    Busy,
    Failed,
}

/// What a gateway status means for the device. A 4xx says the wake-up can never work, so the node
/// goes as for a 410, except the ones about this server rather than the device: a wrong secret or
/// clock (401), a firewall (403), a wrong URL (404, 405), a timeout (408), a replay (409), a body
/// the gateway doesn't take (415) and slow down (429). Removing nodes over those would remove every
/// device for one setup mistake.
fn outcome(status: reqwest::StatusCode) -> Outcome {
    match status.as_u16() {
        200..=299 => Outcome::Delivered,
        410 => Outcome::Unregistered,
        429 => Outcome::Busy,
        401 | 403 | 404 | 405 | 408 | 409 | 415 => Outcome::Failed,
        400..=499 => Outcome::Refused,
        _ => Outcome::Failed,
    }
}

/// Per-node token buckets: (tokens left, when last counted).
type Buckets = HashMap<(String, String), (f64, i64)>;

struct State {
    buckets: Mutex<Buckets>,
    in_flight: Arc<tokio::sync::Semaphore>,
    /// The gateway client, and whether it may use plain HTTP (a test gateway on this machine).
    client: Mutex<Option<(bool, reqwest::Client)>>,
}

impl Default for State {
    fn default() -> Self {
        State { buckets: Mutex::default(), in_flight: Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT)), client: Mutex::default() }
    }
}

/// Takes one push from the node's bucket, which holds `per_minute` and refills at that rate.
fn take(buckets: &mut Buckets, key: (String, String), per_minute: u32, now: i64) -> bool {
    let cap = f64::from(per_minute);
    let (tokens, at) = buckets.entry(key).or_insert((cap, now));
    let elapsed = (now - *at).max(0) as f64;
    *tokens = (*tokens + elapsed * cap / 60_000.0).min(cap);
    *at = now;
    if *tokens >= 1.0 {
        *tokens -= 1.0;
        true
    } else {
        false
    }
}

fn client(srv: &Server, url: &str) -> Result<reqwest::Client, reqwest::Error> {
    let local = crate::config::local_test_url(url);
    let st = srv.ext::<State>();
    let mut slot = st.client.lock();
    if let Some((l, c)) = &*slot {
        if *l == local {
            return Ok(c.clone());
        }
    }
    let c = reqwest::Client::builder()
        .user_agent(concat!("quark/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(5))
        .timeout(GATEWAY_TIMEOUT)
        .https_only(!local)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    *slot = Some((local, c.clone()));
    Ok(c)
}

async fn send(srv: &Server, gw: &PushGatewaySection, wake: &Wake) -> Outcome {
    let Some((url, key_id, secret)) = gw.target() else { return Outcome::Failed };
    let c = match client(srv, url) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "couldn't set up the push gateway client");
            return Outcome::Failed;
        }
    };
    let body = wake.body(key_id).to_string();
    let r = c
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("x-quark-signature", signature(secret, &wake.signed_text(key_id)))
        .body(body)
        .send()
        .await;
    match r {
        Ok(r) => {
            let o = outcome(r.status());
            let platform = wake.device.platform.as_str();
            match o {
                Outcome::Refused => tracing::warn!(status = %r.status(), platform, "the push gateway refused a device for good"),
                Outcome::Failed => tracing::warn!(status = %r.status(), platform, "the push gateway refused a wake-up"),
                _ => {}
            }
            o
        }
        Err(e) => {
            tracing::warn!(error = %e.without_url(), "couldn't reach the push gateway");
            Outcome::Failed
        }
    }
}

fn db_error(e: DbError) -> StanzaError {
    tracing::warn!(error = %e, "push server storage");
    StanzaError::internal().with_text("The push server can't do that right now.")
}

fn wait(condition: Condition, text: &str) -> StanzaError {
    StanzaError::new(condition).with_type(ErrorType::Wait).with_text(text.to_string())
}

/// Removes devices nobody registered or pushed to for `keep_days`. Returns how many went.
pub async fn sweep(srv: &Arc<Server>, now: i64) -> usize {
    let cutoff = now - i64::from(srv.config().push_gateway.keep_days) * DAY_MS;
    let gone = srv.db.write(move |t| t.execute("DELETE FROM push_server_nodes WHERE used < ?1", [cutoff])).await;
    srv.ext::<State>().buckets.lock().retain(|_, (_, at)| now - *at < 10 * 60_000);
    match gone {
        Ok(n) => {
            if n > 0 {
                tracing::info!(removed = n, "forgot push devices that went unused");
            }
            n
        }
        Err(e) => {
            tracing::warn!(error = %e, "push device expiry failed");
            0
        }
    }
}

/// Devices registered with `service`, for the admin snapshot.
pub async fn count(srv: &Server, service: &str) -> u64 {
    let s = service.to_string();
    srv.db
        .read(move |c| c.query_row("SELECT COUNT(*) FROM push_server_nodes WHERE service = ?1", [s], |r| r.get::<_, i64>(0)))
        .await
        .map_or(0, |n| n.max(0) as u64)
}

pub struct PushServer;

#[async_trait]
impl Module for PushServer {
    fn name(&self) -> &'static str {
        "push_appserver"
    }

    fn migrations(&self) -> Vec<&'static Migration> {
        vec![&MIGRATION]
    }

    fn snapshot_names(&self, host: &Host) -> Vec<&'static str> {
        if host.settings().push_server.on {
            vec!["push_appserver"]
        } else {
            Vec::new()
        }
    }

    fn server_items(&self, host: &Host) -> Vec<Element> {
        let s = host.settings();
        if !s.push_server.on {
            return Vec::new();
        }
        vec![Element::new("item", ns::DISCO_ITEMS).attr_set("jid", s.push_server.host.clone()).attr_set("name", "Push notifications")]
    }

    fn components(&self, _srv: &Arc<Server>, host: &Arc<Host>) -> Vec<Arc<dyn Component>> {
        let s = host.settings();
        if !s.push_server.on {
            return Vec::new();
        }
        vec![Arc::new(Service { domain: s.push_server.host.clone(), host: host.clone() })]
    }

    fn start(&self, srv: &Arc<Server>) {
        let srv = Arc::downgrade(srv);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(SWEEP_EVERY);
            loop {
                tick.tick().await;
                let Some(srv) = srv.upgrade() else { return };
                sweep(&srv, quark_core::time::now_ms()).await;
            }
        });
    }

    async fn on_event(&self, srv: &Arc<Server>, ev: &Event) {
        if let Event::AccountDeleted { jid } = ev {
            let owner = jid.to_bare().to_string();
            if let Err(e) = srv.db.write(move |t| t.execute("DELETE FROM push_server_nodes WHERE owner = ?1", [owner])).await {
                tracing::warn!(error = %e, "couldn't remove a deleted account's push devices");
            }
        }
    }
}

/// The app server on `pushServer.host`.
struct Service {
    domain: String,
    host: Arc<Host>,
}

#[async_trait]
impl Component for Service {
    fn domain(&self) -> &str {
        &self.domain
    }

    async fn handle(&self, srv: &Arc<Server>, from: Jid, to: Jid, stanza: Element) {
        if stanza.name() != "iq" {
            return;
        }
        let Some(kind) = quark_core::stanza::iq_type(&stanza) else { return };
        if matches!(kind, IqType::Result | IqType::Error) {
            return;
        }
        let mut iq = stanza;
        iq.set_attr("from", from.to_string());
        iq.set_attr("to", to.to_string());
        let Some(payload) = iq.first_child().cloned() else {
            return reply(srv, &iq, Err(StanzaError::bad_request())).await;
        };
        if to.node().is_some() || to.resource().is_some() {
            return reply(srv, &iq, Err(StanzaError::service_unavailable())).await;
        }
        let answer = match (payload.ns(), payload.name(), kind) {
            (ns::DISCO_INFO, "query", IqType::Get) => self.disco_info(payload.attr("node")).map(Some),
            (ns::DISCO_ITEMS, "query", IqType::Get) => self.disco_items(payload.attr("node")).map(Some),
            (ns::PING, "ping", IqType::Get) => Ok(None),
            (ns::COMMANDS, "command", IqType::Set) => self.command(srv, &from, &payload).await.map(Some),
            (ns::PUBSUB, "pubsub", IqType::Set) => {
                // The gateway may take seconds; the link this came in on mustn't wait for it.
                let (srv, service, host) = (srv.clone(), self.domain.clone(), self.host.clone());
                tokio::spawn(async move {
                    let r = publish(&srv, &service, &host, &from, &payload).await.map(|()| None);
                    reply(&srv, &iq, r).await;
                });
                return;
            }
            _ => Err(StanzaError::service_unavailable()),
        };
        reply(srv, &iq, answer).await;
    }
}

async fn reply(srv: &Arc<Server>, iq: &Element, r: Result<Option<Element>, StanzaError>) {
    let out = match r {
        Ok(payload) => {
            let mut res = iq_result(iq);
            if let Some(p) = payload {
                res.append(p);
            }
            Some(res)
        }
        Err(e) => error_reply(iq, &e),
    };
    if let Some(o) = out {
        srv.route(o).await;
    }
}

fn feature(var: &str) -> Element {
    Element::new("feature", ns::DISCO_INFO).attr_set("var", var)
}

fn field(var: &str, kind: &str, value: Option<&str>) -> Element {
    let f = Element::new("field", ns::DATA_FORMS).attr_set("var", var).attr_set("type", kind);
    match value {
        Some(v) => f.text_child("value", ns::DATA_FORMS, v),
        None => f,
    }
}

fn identity(category: &str, kind: &str, name: &str) -> Element {
    Element::new("identity", ns::DISCO_INFO).attr_set("category", category).attr_set("type", kind).attr_set("name", name)
}

impl Service {
    fn disco_info(&self, node: Option<&str>) -> Result<Element, StanzaError> {
        let q = Element::new("query", ns::DISCO_INFO).attr_opt("node", node);
        match node {
            None => Ok(q
                .child(identity("pubsub", "push", "Push notifications"))
                .child(feature(ns::DISCO_INFO))
                .child(feature(ns::DISCO_ITEMS))
                .child(feature(ns::PUSH))
                .child(feature(ns::PUBSUB))
                .child(feature(PUBLISH_OPTIONS))
                .child(feature(ns::COMMANDS))),
            Some(ns::COMMANDS) => Ok(q.child(identity("automation", "command-list", "Commands")).child(feature(ns::COMMANDS))),
            Some(n) => {
                let (_, _, _, name) = COMMANDS.iter().find(|c| c.0 == n).ok_or_else(StanzaError::item_not_found)?;
                Ok(q.child(identity("automation", "command-node", name)).child(feature(ns::COMMANDS)).child(feature(ns::DATA_FORMS)))
            }
        }
    }

    fn disco_items(&self, node: Option<&str>) -> Result<Element, StanzaError> {
        let q = Element::new("query", ns::DISCO_ITEMS).attr_opt("node", node);
        match node {
            None => Ok(q),
            Some(ns::COMMANDS) => Ok(q.children_from(COMMANDS.iter().map(|(n, _, _, name)| {
                Element::new("item", ns::DISCO_ITEMS).attr_set("jid", self.domain.clone()).attr_set("node", *n).attr_set("name", *name)
            }))),
            Some(n) if COMMANDS.iter().any(|c| c.0 == n) => Ok(q),
            Some(_) => Err(StanzaError::item_not_found()),
        }
    }

    /// `register-push-*` and `unregister-push-*` (XEP-0050), each done in one step.
    async fn command(&self, srv: &Arc<Server>, from: &Jid, cmd: &Element) -> Result<Element, StanzaError> {
        let node = cmd.attr("node").unwrap_or_default();
        let &(node, register, platform, _) =
            COMMANDS.iter().find(|c| c.0 == node).ok_or_else(|| StanzaError::item_not_found().with_text("There's no such command."))?;
        let done = |status: &str| {
            Element::new("command", ns::COMMANDS)
                .attr_set("node", node)
                .attr_set("sessionid", cmd.attr("sessionid").map_or_else(quark_core::new_id, str::to_string))
                .attr_set("status", status)
        };
        match cmd.attr("action").unwrap_or("execute") {
            "cancel" => return Ok(done("canceled")),
            "execute" | "complete" | "next" => {}
            _ => return Err(StanzaError::bad_request()),
        }
        let settings = self.host.settings();
        let owner = from.to_bare();
        if owner.node().is_none() {
            return Err(StanzaError::forbidden().with_text("Devices are registered by accounts."));
        }
        if owner.domain() != self.host.domain && !settings.push_server.federated {
            return Err(StanzaError::forbidden().with_text(format!("Only accounts on {} can register devices here.", self.host.domain)));
        }
        let gw = srv.config().push_gateway.clone();
        if register && gw.target().is_none() {
            return Err(StanzaError::service_unavailable().with_text("This push server has no gateway set up yet."));
        }
        let Some(x) = cmd.get_child("x", ns::DATA_FORMS) else {
            // Executed without a form: say what to fill in.
            let mut f =
                Element::new("x", ns::DATA_FORMS).attr_set("type", "form").child(field(platform.device_field(), "text-single", None));
            if register {
                f.append(field("token", "text-single", None));
                if platform == Platform::Apns {
                    f.append(field("topic", "text-single", None));
                    f.append(field("environment", "list-single", Some("production")));
                }
                f.append(field("account", "text-single", None));
            }
            return Ok(done("executing").child(f));
        };
        let values = Values::parse(x);
        let (h, o, od, p) = (self.domain.clone(), owner.to_string(), owner.domain().to_string(), platform.as_str());
        if !register {
            let device = values
                .get(platform.device_field())
                .or_else(|| values.get("device-id"))
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .ok_or_else(|| StanzaError::bad_request().with_text("Say which device to unregister ('device-id')."))?
                .to_string();
            let n = srv
                .db
                .write(move |t| {
                    t.execute(
                        "DELETE FROM push_server_nodes WHERE service = ?1 AND owner = ?2 AND platform = ?3 AND device = ?4",
                        params![h, o, p, device],
                    )
                })
                .await
                .map_err(db_error)?;
            if n == 0 {
                return Err(StanzaError::item_not_found().with_text("That device isn't registered."));
            }
            return Ok(done("completed"));
        }
        let (device_id, dev) = parse_device(platform, &values)?;
        let secret = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, random(32));
        let (fresh, secret_hash, now) = (hex::encode(random(16)), hash(&secret), quark_core::time::now_ms());
        let (max, remote) = (i64::from(gw.max_devices), owner.domain() != self.host.domain);
        let saved = srv
            .db
            .write(move |t| {
                let existing: Option<String> = t
                    .prepare_cached("SELECT node FROM push_server_nodes WHERE service = ?1 AND owner = ?2 AND platform = ?3 AND device = ?4")?
                    .query_row(params![h, o, p, device_id], |r| r.get(0))
                    .optional()?;
                if existing.is_none() && remote {
                    let n: i64 = t
                        .prepare_cached("SELECT COUNT(*) FROM push_server_nodes WHERE service = ?1 AND owner_domain = ?2")?
                        .query_row(params![h, od], |r| r.get(0))?;
                    if n >= MAX_PER_REMOTE_DOMAIN {
                        return Ok(None);
                    }
                }
                let node = existing.unwrap_or(fresh);
                // A token moving to a new device id (the app was reinstalled) leaves the old row.
                t.execute(
                    "DELETE FROM push_server_nodes WHERE service = ?1 AND owner = ?2 AND platform = ?3 AND token = ?4 AND node != ?5",
                    params![h, o, p, dev.token, node],
                )?;
                t.execute(
                    "INSERT INTO push_server_nodes (service, node, owner, owner_domain, platform, device, token, topic, environment, account, secret_hash, created, used)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)
                     ON CONFLICT(service, node) DO UPDATE SET token = excluded.token, topic = excluded.topic, environment = excluded.environment,
                       account = excluded.account, secret_hash = excluded.secret_hash, used = excluded.used",
                    params![h, node, o, od, p, device_id, dev.token, dev.topic, dev.environment, dev.account, secret_hash, now],
                )?;
                // The account's least recently used devices beyond the cap go.
                t.execute(
                    "DELETE FROM push_server_nodes WHERE service = ?1 AND owner = ?2 AND node NOT IN
                     (SELECT node FROM push_server_nodes WHERE service = ?1 AND owner = ?2 ORDER BY used DESC, node LIMIT ?3)",
                    params![h, o, max],
                )?;
                Ok(Some(node))
            })
            .await
            .map_err(db_error)?;
        let Some(node) = saved else {
            return Err(wait(Condition::ResourceConstraint, "Too many devices from your server are registered here."));
        };
        let form = Element::new("x", ns::DATA_FORMS)
            .attr_set("type", "result")
            .child(field("jid", "jid-single", Some(&self.domain)))
            .child(field("node", "text-single", Some(&node)))
            .child(field("secret", "text-private", Some(&secret)));
        Ok(done("completed").child(form))
    }
}

/// A node as stored, for a publish.
struct Target {
    owner_domain: String,
    secret_hash: Vec<u8>,
    device: Device,
    used: i64,
}

async fn publish(srv: &Arc<Server>, service: &str, host: &Host, from: &Jid, pubsub: &Element) -> Result<(), StanzaError> {
    let p = parse_publish(pubsub)?;
    if from.resource().is_some() {
        return Err(StanzaError::forbidden().with_text("Pushes come from the account's server, not a device."));
    }
    let (s, n) = (service.to_string(), p.node.clone());
    let target = srv
        .db
        .read(move |c| {
            c.prepare_cached(
                "SELECT owner_domain, secret_hash, platform, token, topic, environment, account, used FROM push_server_nodes WHERE service = ?1 AND node = ?2",
            )?
            .query_row(params![s, n], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            })
            .optional()
        })
        .await
        .map_err(db_error)?
        .and_then(|(owner_domain, secret_hash, platform, token, topic, environment, account, used)| {
            let platform = Platform::from_str(&platform)?;
            Some(Target { owner_domain, secret_hash, device: Device { platform, token, topic, environment, account }, used })
        });
    // Another server's publish to a node it doesn't own looks like one to no node at all.
    let federated = host.settings().push_server.federated;
    let gone = || StanzaError::item_not_found().with_text("There's no such push node.");
    let Some(t) = target.filter(|t| t.owner_domain == from.domain() && (federated || t.owner_domain == host.domain)) else {
        return Err(gone());
    };
    if !secret_matches(&t.secret_hash, &p.secret) {
        return Err(StanzaError::forbidden().with_text("That isn't the node's secret."));
    }
    let gw = srv.config().push_gateway.clone();
    if gw.target().is_none() {
        return Err(wait(Condition::ServiceUnavailable, "This push server has no gateway set up."));
    }
    let now = quark_core::time::now_ms();
    let st = srv.ext::<State>();
    if !take(&mut st.buckets.lock(), (service.to_string(), p.node.clone()), gw.pushes_per_minute, now) {
        return Err(wait(Condition::ResourceConstraint, "Too many pushes to this device; try again in a minute."));
    }
    let Ok(_permit) = st.in_flight.clone().try_acquire_owned() else {
        return Err(wait(Condition::ResourceConstraint, "The push server is busy; try again shortly."));
    };
    let wake = Wake { id: hex::encode(random(16)), ts: now, device: t.device, high: p.high, count: p.count };
    let (s, n) = (service.to_string(), p.node);
    match send(srv, &gw, &wake).await {
        Outcome::Delivered => {
            if now - t.used > TOUCH_EVERY_MS {
                if let Err(e) = srv
                    .db
                    .write(move |tx| {
                        tx.execute("UPDATE push_server_nodes SET used = ?3 WHERE service = ?1 AND node = ?2", params![s, n, now])
                    })
                    .await
                {
                    tracing::warn!(error = %e, "couldn't note a push device's use");
                }
            }
            Ok(())
        }
        Outcome::Unregistered | Outcome::Refused => {
            tracing::info!(owner_domain = %t.owner_domain, "the push gateway says a device can't be woken; removing its node");
            srv.db
                .write(move |tx| tx.execute("DELETE FROM push_server_nodes WHERE service = ?1 AND node = ?2", params![s, n]))
                .await
                .map_err(db_error)?;
            Err(gone())
        }
        Outcome::Busy => Err(wait(Condition::ResourceConstraint, "The push gateway is busy; try again shortly.")),
        Outcome::Failed => Err(wait(Condition::InternalServerError, "The push gateway couldn't be reached; try again later.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(xml: &str) -> Element {
        Element::parse(xml).unwrap()
    }

    fn form(fields: &[(&str, &str)]) -> Values {
        let mut x = Element::new("x", ns::DATA_FORMS).attr_set("type", "submit");
        for (k, v) in fields {
            x.append(Element::new("field", ns::DATA_FORMS).attr_set("var", *k).text_child("value", ns::DATA_FORMS, *v));
        }
        Values::parse(&x)
    }

    const TOKEN: &str = "A1B2C3D4E5F60718293A4B5C6D7E8F90A1B2C3D4E5F60718293A4B5C6D7E8F90";

    #[test]
    fn registrations_are_checked() {
        let (id, d) = parse_device(
            Platform::Apns,
            &form(&[
                ("device-id", "6F1D-22"),
                ("token", TOKEN),
                ("topic", "dev.xenia.matrix"),
                ("environment", "sandbox"),
                ("account", "acct-1"),
            ]),
        )
        .unwrap();
        assert_eq!(id, "6F1D-22");
        assert_eq!(d.token, TOKEN.to_ascii_lowercase());
        assert_eq!(d.environment.as_deref(), Some("sandbox"));
        assert_eq!(d.account.as_deref(), Some("acct-1"));
        let (_, d) = parse_device(Platform::Apns, &form(&[("device-id", "x"), ("token", TOKEN)])).unwrap();
        assert_eq!(d.environment.as_deref(), Some("production"));
        let (id, d) = parse_device(Platform::Fcm, &form(&[("android-id", "92afd7a91cdba9a0"), ("token", "eeDX:APA91b-x_y")])).unwrap();
        assert_eq!((id.as_str(), d.environment), ("92afd7a91cdba9a0", None));

        for bad in [
            form(&[("token", TOKEN)]),
            form(&[("device-id", "x")]),
            form(&[("device-id", "x"), ("token", "../../3/device")]),
            form(&[("device-id", "x"), ("token", "abc")]),
            form(&[("device-id", "a b"), ("token", TOKEN)]),
            form(&[("device-id", "x"), ("token", TOKEN), ("environment", "staging")]),
            form(&[("device-id", "x"), ("token", TOKEN), ("account", "line\nbreak")]),
            form(&[("device-id", "x"), ("token", TOKEN), ("topic", "a b")]),
        ] {
            assert!(parse_device(Platform::Apns, &bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn publishes_give_node_secret_priority_and_count_only() {
        let p = parse_publish(&el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish node='n1'><item>\
            <notification xmlns='urn:xmpp:push:0'><x xmlns='jabber:x:data' type='submit'>\
            <field var='FORM_TYPE'><value>urn:xmpp:push:summary</value></field>\
            <field var='message-count'><value>3</value></field>\
            <field var='last-message-body'><value>secret plans</value></field></x>\
            <priority xmlns='tigase:push:priority:0'>normal</priority></notification></item></publish>\
            <publish-options><x xmlns='jabber:x:data' type='submit'>\
            <field var='FORM_TYPE'><value>http://jabber.org/protocol/pubsub#publish-options</value></field>\
            <field var='secret'><value>s3</value></field></x></publish-options></pubsub>"))
        .unwrap();
        assert_eq!(p, Publish { node: "n1".into(), secret: "s3".into(), high: false, count: 3 });

        // ejabberd and Prosody without the priority tag: an alert, one message.
        let p = parse_publish(&el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish node='n1'><item>\
            <notification xmlns='urn:xmpp:push:0'/></item></publish><publish-options><x xmlns='jabber:x:data' type='submit'>\
            <field var='FORM_TYPE'><value>http://jabber.org/protocol/pubsub#publish-options</value></field>\
            <field var='secret'><value>s3</value></field></x></publish-options></pubsub>"))
        .unwrap();
        assert!(p.high);
        assert_eq!(p.count, 1);

        let no_secret = el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish node='n1'/></pubsub>");
        assert_eq!(parse_publish(&no_secret).unwrap_err().condition, Condition::Forbidden);
        let no_node = el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish/></pubsub>");
        assert_eq!(parse_publish(&no_node).unwrap_err().condition, Condition::BadRequest);
    }

    #[test]
    fn secrets_are_compared_by_hash() {
        let h = hash("right");
        assert!(secret_matches(&h, "right"));
        assert!(!secret_matches(&h, "wrong"));
        assert!(!secret_matches(&h, ""));
        assert!(!secret_matches(&[], "right"));
    }

    #[test]
    fn the_signature_covers_every_field() {
        let w = Wake {
            id: "00ff".into(),
            ts: 1_700_000_000_000,
            device: Device {
                platform: Platform::Apns,
                token: "ab".repeat(32),
                topic: Some("dev.xenia.matrix".into()),
                environment: Some("production".into()),
                account: Some("acct-1".into()),
            },
            high: true,
            count: 2,
        };
        assert_eq!(
            w.signed_text("k1"),
            format!("quark-push-v1\nk1\n00ff\n1700000000000\napns\n{}\ndev.xenia.matrix\nproduction\nhigh\nacct-1\n2", "ab".repeat(32))
        );
        let body = w.body("k1");
        assert_eq!(body["priority"], "high");
        assert_eq!(body["account"], "acct-1");
        assert_eq!(body.as_object().map(|o| o.len()), Some(11));
        // HMAC-SHA256("key", "The quick brown fox jumps over the lazy dog"), RFC 4231 style check.
        assert_eq!(
            signature("key", "The quick brown fox jumps over the lazy dog"),
            "v1=f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
        let mut other = w.clone();
        other.high = false;
        assert_ne!(signature("s", &w.signed_text("k1")), signature("s", &other.signed_text("k1")));
    }

    #[test]
    fn gateway_answers_about_the_device_remove_it_and_the_rest_are_retried() {
        let o = |s: u16| outcome(reqwest::StatusCode::from_u16(s).unwrap());
        assert_eq!(o(200), Outcome::Delivered);
        assert_eq!(o(204), Outcome::Delivered);
        assert_eq!(o(410), Outcome::Unregistered);
        for s in [400, 413, 422] {
            assert_eq!(o(s), Outcome::Refused, "{s}");
        }
        assert_eq!(o(429), Outcome::Busy);
        for s in [401, 403, 404, 405, 408, 409, 415, 500, 502, 503, 504] {
            assert_eq!(o(s), Outcome::Failed, "{s} is about this server or the moment, not the device");
        }
    }

    #[test]
    fn buckets_allow_bursts_then_refill() {
        let mut b = Buckets::new();
        let key = || ("push.a".to_string(), "n".to_string());
        for _ in 0..3 {
            assert!(take(&mut b, key(), 3, 0));
        }
        assert!(!take(&mut b, key(), 3, 0));
        assert!(!take(&mut b, key(), 3, 10_000));
        assert!(take(&mut b, key(), 3, 20_000), "one comes back every 20 seconds at 3 a minute");
        assert!(take(&mut b, ("push.a".into(), "other".into()), 3, 20_000), "each node has its own");
    }
}
