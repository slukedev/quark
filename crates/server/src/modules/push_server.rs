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
//! with HMAC-SHA256, and a gateway answer of 410 (the token is dead) removes the node.
//!
//! Publishes never hold up the link they came in on: each is answered from a task of its own,
//! with a bound on how many run at once and on how many wait for the gateway.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use quark_core::stanza::{error_reply, iq_result, IqType};
use quark_core::{ns, Condition, Element, ErrorType, Jid, StanzaError};
use rand::Rng;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use super::forms::Values;
use super::push::{PRIORITY, PUBLISH_OPTIONS, SUMMARY};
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

/// What the gateway signature covers starts with this, so it can't be replayed as anything else.
pub const SIGNATURE_CONTEXT: &str = "quark-push-v1";
pub const SIGNATURE_HEADER: &str = "x-quark-signature";

/// Devices registered from one other server at most, so a hostile one can't fill the table.
const MAX_PER_REMOTE_DOMAIN: i64 = 1000;
/// Devices from all other servers together, since one server can name any number of subdomains.
const MAX_REMOTE: i64 = 50_000;
/// Registrations and unregistrations one account may make per minute (in bursts of as many).
const REGISTRATIONS_PER_MINUTE: u32 = 10;
/// Rate limit entries kept at once; past this, devices and accounts not yet counted wait.
const MAX_BUCKETS: usize = 100_000;
/// Publishes being handled at once; more are refused for the publisher to retry.
const MAX_PUBLISHING: usize = 1024;
/// Gateway requests in flight at once. A publish waits up to `QUEUE_WAIT` for its turn.
const MAX_IN_FLIGHT: usize = 64;
const QUEUE_WAIT: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const GATEWAY_TIMEOUT: Duration = Duration::from_secs(8);
const RETRY_AFTER: Duration = Duration::from_millis(250);
/// What is read of a gateway answer, only so its connection can be used again.
const MAX_ANSWER_BYTES: usize = 16 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// After this many failures in a row the gateway gets a rest, doubling up to `MAX_REST`.
const FAILURES_BEFORE_REST: u32 = 5;
const MAX_REST: Duration = Duration::from_secs(60);
const SWEEP_EVERY: Duration = Duration::from_secs(3600);
const SWEEP_BATCH: i64 = 1000;
const DAY_MS: i64 = 86_400_000;
/// A push refreshes a node's `used` time at most this often, to spare the database.
const TOUCH_EVERY_MS: i64 = 3_600_000;
const MAX_NODE: usize = 256;
const MAX_SECRET: usize = 256;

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
    fn parse(s: &str) -> Option<Platform> {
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
#[derive(Clone, PartialEq, Eq)]
pub struct Device {
    pub platform: Platform,
    pub token: String,
    pub topic: Option<String>,
    pub environment: Option<String>,
    pub account: Option<String>,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Device")
            .field("platform", &self.platform)
            .field("token", &format_args!("<{} characters>", self.token.len()))
            .field("topic", &self.topic)
            .field("environment", &self.environment)
            .field("account", &self.account)
            .finish()
    }
}

/// One wake-up for the gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wake<'a> {
    /// Random, so the gateway can drop a replayed request.
    pub id: String,
    pub ts: i64,
    pub device: &'a Device,
    pub high: bool,
    pub count: u32,
}

impl<'a> Wake<'a> {
    fn new(device: &'a Device, high: bool, count: u32) -> Wake<'a> {
        Wake { id: hex::encode(random(16)), ts: quark_core::time::now_ms(), device, high, count }
    }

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
        let d = self.device;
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
        let d = self.device;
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
    rand::rng().fill_bytes(&mut b);
    b
}

/// Characters an identifier the app hands us may use: no spaces, no line breaks.
fn plain(s: &str, max: usize, extra: &[u8]) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
}

fn bad(text: &str) -> StanzaError {
    StanzaError::bad_request().with_text(text.to_string())
}

/// The device a registration or unregistration names. Errors are sentences for the app's developer.
fn device_id(platform: Platform, v: &Values) -> Result<String, StanzaError> {
    let get = |k: &str| v.get(k).map(str::trim).filter(|s| !s.is_empty());
    let id = get(platform.device_field()).or_else(|| get("device-id")).ok_or_else(|| bad("Say which device this is ('device-id')."))?;
    if !plain(id, 128, b"._:-") {
        return Err(bad("The device id may only hold letters, digits, dots, colons, dashes and underscores (128 at most)."));
    }
    Ok(id.to_string())
}

/// Reads and checks a registration form.
fn parse_device(platform: Platform, v: &Values) -> Result<(String, Device), StanzaError> {
    let get = |k: &str| v.get(k).map(str::trim).filter(|s| !s.is_empty());
    let device_id = device_id(platform, v)?;
    let token = get("token").ok_or_else(|| bad("Send the device's push token ('token')."))?;
    let token = match platform {
        // 32 bytes today; Apple allows for up to 100.
        Platform::Apns if (64..=200).contains(&token.len()) && token.len() % 2 == 0 && token.bytes().all(|b| b.is_ascii_hexdigit()) => {
            token.to_ascii_lowercase()
        }
        Platform::Apns => return Err(bad("An APNs token is 64 to 200 hexadecimal characters.")),
        Platform::Fcm if token.len() >= 32 && plain(token, 4096, b"_:-") => token.to_string(),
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
    Ok((device_id, Device { platform, token, topic, environment, account }))
}

/// What a publish asks for: the node, the secret, the priority and the message count.
#[derive(PartialEq, Eq)]
struct Publish {
    node: String,
    secret: String,
    high: bool,
    count: u32,
}

impl std::fmt::Debug for Publish {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Publish").field("node", &self.node).field("high", &self.high).field("count", &self.count).finish_non_exhaustive()
    }
}

/// Reads a notification publish (XEP-0357 §7). Anything besides the count and the priority (a
/// sender, a body) is ignored, never forwarded.
fn parse_publish(pubsub: &Element) -> Result<Publish, StanzaError> {
    let publish = pubsub.get_child("publish", ns::PUBSUB).ok_or_else(StanzaError::bad_request)?;
    let node = publish.attr("node").filter(|n| !n.is_empty() && n.len() <= MAX_NODE).ok_or_else(StanzaError::bad_request)?;
    let secret = pubsub
        .get_child("publish-options", ns::PUBSUB)
        .and_then(|o| o.get_child("x", ns::DATA_FORMS))
        .map(Values::parse)
        .filter(|v| v.form_type() == Some(PUBLISH_OPTIONS))
        .and_then(|v| v.get("secret").filter(|s| s.len() <= MAX_SECRET).map(str::to_string))
        .ok_or_else(|| StanzaError::forbidden().with_text("A push needs the secret from the registration."))?;
    let note = publish.get_child("item", ns::PUBSUB).and_then(|i| i.get_child("notification", ns::PUSH));
    let summary = note.and_then(|n| n.get_child("x", ns::DATA_FORMS)).map(Values::parse).filter(|v| v.form_type() == Some(SUMMARY));
    let count = summary.as_ref().and_then(|v| v.get("message-count")).and_then(|c| c.trim().parse().ok()).unwrap_or(1);
    // Servers that don't say (most but Quark, Tigase and Prosody with the priority tag) get the
    // alert path: a silent push iOS may hold back is worse than an extension finding nothing.
    // Prosody's tag says `normal` for the rest, Tigase's (for apps that ask) `low`.
    let prio = note.and_then(|n| n.child_text("priority", PRIORITY));
    let high = !matches!(prio.as_deref().map(str::trim), Some("normal" | "low"));
    Ok(Publish { node: node.to_string(), secret, high, count })
}

/// What the gateway said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Delivered,
    /// 410: the token will never work again.
    Unregistered,
    /// 429, with the wait the gateway asked for.
    Busy(Option<Duration>),
    /// Another 4xx: the request itself is wrong (a bad signature, an unknown key), so sending
    /// it again won't help.
    Refused,
    /// No answer, a timeout or a 5xx. `again` when another try soon may well work: the request
    /// never got there, or a proxy in front of the gateway stumbled.
    Down {
        again: bool,
    },
}

/// Per-key token buckets: (tokens left, when last counted).
type Buckets = HashMap<(String, String), (f64, i64)>;

/// Takes one from the bucket for `key`, which holds `per_minute` and refills at that rate. A
/// bucket untouched for a minute is full again, the same as none, so those make room for new ones.
fn take(buckets: &mut Buckets, key: (String, String), per_minute: u32, now: i64) -> bool {
    if buckets.len() >= MAX_BUCKETS && !buckets.contains_key(&key) {
        buckets.retain(|_, (_, at)| now - *at < 60_000);
        if buckets.len() >= MAX_BUCKETS {
            return false;
        }
    }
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

/// Gives a gateway that keeps failing a rest, so a long outage costs each push a quick refusal
/// rather than a connection attempt.
#[derive(Debug, Default)]
struct Breaker {
    failures: u32,
    resting_until: Option<Instant>,
}

impl Breaker {
    fn resting(&self, now: Instant) -> bool {
        self.resting_until.is_some_and(|t| now < t)
    }

    fn note(&mut self, outcome: Outcome, now: Instant) {
        match outcome {
            Outcome::Down { .. } => {
                self.failures = self.failures.saturating_add(1);
                if let Some(over) = self.failures.checked_sub(FAILURES_BEFORE_REST) {
                    let rest = (Duration::from_secs(1) * 2u32.pow(over.min(6))).min(MAX_REST);
                    self.resting_until = Some(now + rest);
                }
            }
            Outcome::Busy(Some(wait)) => {
                let until = now + wait.min(MAX_REST);
                self.resting_until = Some(self.resting_until.map_or(until, |t| t.max(until)));
            }
            Outcome::Busy(None) => {}
            Outcome::Delivered | Outcome::Unregistered | Outcome::Refused => *self = Breaker::default(),
        }
    }
}

struct State {
    pushes: Mutex<Buckets>,
    registrations: Mutex<Buckets>,
    publishing: Arc<Semaphore>,
    in_flight: Semaphore,
    breaker: Mutex<Breaker>,
    https: OnceLock<reqwest::Client>,
    loopback: OnceLock<reqwest::Client>,
}

impl Default for State {
    fn default() -> Self {
        State {
            pushes: Mutex::default(),
            registrations: Mutex::default(),
            publishing: Arc::new(Semaphore::new(MAX_PUBLISHING)),
            in_flight: Semaphore::new(MAX_IN_FLIGHT),
            breaker: Mutex::default(),
            https: OnceLock::new(),
            loopback: OnceLock::new(),
        }
    }
}

impl State {
    /// One client for every gateway request, so connections are kept and reused.
    fn client(&self, plain_http: bool) -> Result<reqwest::Client, reqwest::Error> {
        let slot = if plain_http { &self.loopback } else { &self.https };
        if let Some(c) = slot.get() {
            return Ok(c.clone());
        }
        let c = reqwest::Client::builder()
            .user_agent(concat!("quark/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(GATEWAY_TIMEOUT)
            .https_only(!plain_http)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(slot.get_or_init(|| c).clone())
    }
}

/// One request to the gateway.
async fn post(c: &reqwest::Client, url: &str, key_id: &str, secret: &str, wake: &Wake<'_>) -> Outcome {
    let r = c
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(SIGNATURE_HEADER, signature(secret, &wake.signed_text(key_id)))
        .body(wake.body(key_id).to_string())
        .send()
        .await;
    let mut r = match r {
        Ok(r) => r,
        Err(e) => {
            let again = e.is_connect();
            tracing::warn!(error = %e.without_url(), "couldn't reach the push gateway");
            return Outcome::Down { again };
        }
    };
    let status = r.status();
    let wait = r
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    // Reading a small answer to its end lets the connection serve the next request.
    if r.content_length().is_none_or(|n| n <= MAX_ANSWER_BYTES as u64) {
        let _ = tokio::time::timeout(DRAIN_TIMEOUT, async {
            let mut left = MAX_ANSWER_BYTES;
            while let Ok(Some(chunk)) = r.chunk().await {
                let Some(l) = left.checked_sub(chunk.len()) else { break };
                left = l;
            }
        })
        .await;
    }
    match status {
        s if s.is_success() => Outcome::Delivered,
        StatusCode::GONE => Outcome::Unregistered,
        StatusCode::TOO_MANY_REQUESTS => Outcome::Busy(wait),
        s if s.is_server_error() => {
            tracing::warn!(status = %s, "the push gateway failed");
            Outcome::Down { again: matches!(s, StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT) }
        }
        s if refuses_the_device(s) => {
            tracing::warn!(status = %s, "the push gateway refused a device for good");
            Outcome::Unregistered
        }
        s => {
            tracing::warn!(status = %s, "the push gateway refused a wake-up");
            Outcome::Refused
        }
    }
}

/// A 4xx about the device (its token, its platform) means its wake-ups can never work, so its node
/// goes as for a 410. Not the ones about this server rather than the device: a wrong secret or
/// clock (401), a firewall (403), a wrong URL (404, 405), a timeout (408), a replay (409), a body
/// the gateway doesn't take (415), a version it doesn't speak (501 is a 5xx anyway) and slow down
/// (429). Removing nodes over those would remove every device for one setup mistake.
fn refuses_the_device(status: StatusCode) -> bool {
    status.is_client_error() && !matches!(status.as_u16(), 401 | 403 | 404 | 405 | 408 | 409 | 415 | 429)
}

/// Sends a wake-up for `device`, trying once more after a moment when that may help. The second
/// try is a new request (its own id and time), so the gateway's replay check lets it through.
async fn deliver(st: &State, gw: &PushGatewaySection, device: &Device, high: bool, count: u32) -> Outcome {
    let Some((url, key_id, secret)) = gw.target() else { return Outcome::Refused };
    let c = match st.client(gw.plain_http()) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e.without_url(), "couldn't set up the push gateway client");
            return Outcome::Down { again: false };
        }
    };
    let mut tried = false;
    loop {
        let outcome = post(&c, url, key_id, secret, &Wake::new(device, high, count)).await;
        let again = {
            let mut b = st.breaker.lock();
            b.note(outcome, Instant::now());
            !tried && outcome == (Outcome::Down { again: true }) && !b.resting(Instant::now())
        };
        if !again {
            return outcome;
        }
        tried = true;
        tokio::time::sleep(RETRY_AFTER).await;
    }
}

fn db_error(e: DbError) -> StanzaError {
    tracing::warn!(error = %e, "push server storage");
    StanzaError::internal().with_text("The push server can't do that right now.")
}

fn wait(condition: Condition, text: &str) -> StanzaError {
    StanzaError::new(condition).with_type(ErrorType::Wait).with_text(text.to_string())
}

/// Removes devices nobody registered or pushed to for `keep_days`, a batch at a time so other
/// writes never wait long. Returns how many went.
pub async fn sweep(srv: &Arc<Server>, now: i64) -> usize {
    let cutoff = now - i64::from(srv.config().push_gateway.keep_days) * DAY_MS;
    let st = srv.ext::<State>();
    for b in [&st.pushes, &st.registrations] {
        b.lock().retain(|_, (_, at)| now - *at < 60_000);
    }
    let mut removed = 0;
    loop {
        let gone = srv
            .db
            .write(move |t| {
                t.execute(
                    "DELETE FROM push_server_nodes WHERE (service, node) IN
                     (SELECT service, node FROM push_server_nodes WHERE used < ?1 LIMIT ?2)",
                    params![cutoff, SWEEP_BATCH],
                )
            })
            .await;
        match gone {
            Ok(n) => {
                removed += n;
                if (n as i64) < SWEEP_BATCH {
                    break;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "push device expiry failed");
                break;
            }
        }
    }
    if removed > 0 {
        tracing::info!(removed, "forgot push devices that went unused");
    }
    removed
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
        let mut shutdown = srv.shutdown_signal();
        let srv = Arc::downgrade(srv);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(SWEEP_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = shutdown.changed() => return,
                }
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
                let Ok(permit) = srv.ext::<State>().publishing.clone().try_acquire_owned() else {
                    return reply(srv, &iq, Err(wait(Condition::ResourceConstraint, "The push server is busy; try again shortly."))).await;
                };
                // The gateway may take seconds; the link this came in on mustn't wait for it.
                let (srv, service, host) = (srv.clone(), self.domain.clone(), self.host.clone());
                tokio::spawn(async move {
                    let _permit = permit;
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
        let owner = from.to_bare();
        if owner.node().is_none() {
            return Err(StanzaError::forbidden().with_text("Devices are registered by accounts."));
        }
        if owner.domain() != self.host.domain && !self.host.settings().push_server.federated {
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
        let device = if register { parse_device(platform, &values).map(Some)? } else { None };
        let device_id = match &device {
            Some((id, _)) => id.clone(),
            None => device_id(platform, &values)?,
        };
        let key = (self.domain.clone(), owner.to_string());
        if !take(&mut srv.ext::<State>().registrations.lock(), key, REGISTRATIONS_PER_MINUTE, quark_core::time::now_ms()) {
            return Err(wait(Condition::ResourceConstraint, "Too many registrations from this account; try again in a minute."));
        }
        let Some((_, dev)) = device else {
            self.unregister(srv, &owner, platform, device_id).await?;
            return Ok(done("completed"));
        };
        let (node, secret) = self.register(srv, &owner, device_id, dev, gw.max_devices).await?;
        let form = Element::new("x", ns::DATA_FORMS)
            .attr_set("type", "result")
            .child(field("jid", "jid-single", Some(&self.domain)))
            .child(field("node", "text-single", Some(&node)))
            .child(field("secret", "text-private", Some(&secret)));
        Ok(done("completed").child(form))
    }

    async fn unregister(&self, srv: &Server, owner: &Jid, platform: Platform, device: String) -> Result<(), StanzaError> {
        let (h, o, p) = (self.domain.clone(), owner.to_string(), platform.as_str());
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
        Ok(())
    }

    /// Stores the device under its node (kept from an earlier registration, or new) with a new
    /// secret, and returns both. One transaction, so registrations racing each other end up as
    /// one row per device.
    async fn register(&self, srv: &Server, owner: &Jid, device_id: String, dev: Device, max: u32) -> Result<(String, String), StanzaError> {
        let secret = base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, random(32));
        let (fresh, secret_hash, now) = (hex::encode(random(16)), hash(&secret), quark_core::time::now_ms());
        let (h, o, od, here) = (self.domain.clone(), owner.to_string(), owner.domain().to_string(), self.host.domain.clone());
        let p = dev.platform.as_str();
        let saved = srv
            .db
            .write(move |t| {
                let existing: Option<String> = t
                    .prepare_cached("SELECT node FROM push_server_nodes WHERE service = ?1 AND owner = ?2 AND platform = ?3 AND device = ?4")?
                    .query_row(params![h, o, p, device_id], |r| r.get(0))
                    .optional()?;
                if existing.is_none() && od != here {
                    let count = |sql: &str, other: &str| {
                        t.prepare_cached(sql)?.query_row(params![h, other], |r| r.get::<_, i64>(0))
                    };
                    let from_there = count("SELECT COUNT(*) FROM push_server_nodes WHERE service = ?1 AND owner_domain = ?2", &od)?;
                    let from_all = count("SELECT COUNT(*) FROM push_server_nodes WHERE service = ?1 AND owner_domain != ?2", &here)?;
                    if from_there >= MAX_PER_REMOTE_DOMAIN || from_all >= MAX_REMOTE {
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
                     ON CONFLICT(service, owner, platform, device) DO UPDATE SET token = excluded.token, topic = excluded.topic,
                       environment = excluded.environment, account = excluded.account, secret_hash = excluded.secret_hash, used = excluded.used",
                    params![h, node, o, od, p, device_id, dev.token, dev.topic, dev.environment, dev.account, secret_hash, now],
                )?;
                // The account's least recently used devices beyond the cap go, never this one.
                t.execute(
                    "DELETE FROM push_server_nodes WHERE service = ?1 AND owner = ?2 AND node NOT IN
                     (SELECT node FROM push_server_nodes WHERE service = ?1 AND owner = ?2 ORDER BY node = ?4 DESC, used DESC, node LIMIT ?3)",
                    params![h, o, i64::from(max), node],
                )?;
                Ok(Some(node))
            })
            .await
            .map_err(db_error)?;
        let Some(node) = saved else {
            return Err(wait(Condition::ResourceConstraint, "Too many devices from your server are registered here."));
        };
        Ok((node, secret))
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
            let platform = Platform::parse(&platform)?;
            Some(Target { owner_domain, secret_hash, device: Device { platform, token, topic, environment, account }, used })
        });
    // `from` is the address the link this came in on proved (or this server's own), so another
    // server's publish to a node it doesn't own looks like one to no node at all.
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
    let st = srv.ext::<State>();
    let unreachable = || wait(Condition::InternalServerError, "The push gateway couldn't be reached; try again later.");
    if st.breaker.lock().resting(Instant::now()) {
        return Err(unreachable());
    }
    let now = quark_core::time::now_ms();
    if !take(&mut st.pushes.lock(), (service.to_string(), p.node.clone()), gw.pushes_per_minute, now) {
        return Err(wait(Condition::ResourceConstraint, "Too many pushes to this device; try again in a minute."));
    }
    let busy = || wait(Condition::ResourceConstraint, "The push gateway is busy; try again shortly.");
    let Ok(Ok(_turn)) = tokio::time::timeout(QUEUE_WAIT, st.in_flight.acquire()).await else {
        return Err(busy());
    };
    let (s, n, token) = (service.to_string(), p.node, t.device.token.clone());
    match deliver(&st, &gw, &t.device, p.high, p.count).await {
        Outcome::Delivered => {
            if now - t.used > TOUCH_EVERY_MS {
                let touched = srv
                    .db
                    .write(move |tx| {
                        tx.execute("UPDATE push_server_nodes SET used = ?3 WHERE service = ?1 AND node = ?2", params![s, n, now])
                    })
                    .await;
                if let Err(e) = touched {
                    tracing::warn!(error = %e, "couldn't note a push device's use");
                }
            }
            Ok(())
        }
        Outcome::Unregistered => {
            tracing::info!(owner_domain = %t.owner_domain, "the push gateway says a device token is dead; removing its node");
            // Only while it still holds that token: the device may have registered a new one meanwhile.
            srv.db
                .write(move |tx| {
                    tx.execute("DELETE FROM push_server_nodes WHERE service = ?1 AND node = ?2 AND token = ?3", params![s, n, token])
                })
                .await
                .map_err(db_error)?;
            Err(gone())
        }
        Outcome::Busy(_) => Err(busy()),
        Outcome::Refused => Err(wait(Condition::InternalServerError, "The push gateway refused the wake-up; try again later.")),
        Outcome::Down { .. } => Err(unreachable()),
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
        let fcm = "eeDX:APA91bHun4MxP5egoKMwt2KZFBaFUH-1RYqx";
        let (id, d) = parse_device(Platform::Fcm, &form(&[("android-id", "92afd7a91cdba9a0"), ("token", fcm)])).unwrap();
        assert_eq!((id.as_str(), d.environment), ("92afd7a91cdba9a0", None));

        let long_hex = "ab".repeat(101);
        let odd_hex = &TOKEN[1..];
        let long_id = "d".repeat(129);
        let long_label = "a".repeat(129);
        let long_topic = format!("com.{}", "x".repeat(252));
        for bad in [
            form(&[("token", TOKEN)]),
            form(&[("device-id", "x")]),
            form(&[("device-id", "x"), ("token", "../../3/device")]),
            form(&[("device-id", "x"), ("token", "abc")]),
            form(&[("device-id", "x"), ("token", &"ab".repeat(16))]),
            form(&[("device-id", "x"), ("token", &long_hex)]),
            form(&[("device-id", "x"), ("token", odd_hex)]),
            form(&[("device-id", "a b"), ("token", TOKEN)]),
            form(&[("device-id", &long_id), ("token", TOKEN)]),
            form(&[("device-id", "x"), ("token", TOKEN), ("environment", "staging")]),
            form(&[("device-id", "x"), ("token", TOKEN), ("account", "line\nbreak")]),
            form(&[("device-id", "x"), ("token", TOKEN), ("account", &long_label)]),
            form(&[("device-id", "x"), ("token", TOKEN), ("topic", "a b")]),
            form(&[("device-id", "x"), ("token", TOKEN), ("topic", &long_topic)]),
        ] {
            assert!(parse_device(Platform::Apns, &bad).is_err(), "{bad:?}");
        }
        let huge = "a".repeat(4097);
        for bad in ["short:token", "has space in it but is long enough to pass", huge.as_str()] {
            assert!(parse_device(Platform::Fcm, &form(&[("device-id", "x"), ("token", bad)])).is_err(), "{bad}");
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
            <field var='secret'><value>s3cr3t-value</value></field></x></publish-options></pubsub>"))
        .unwrap();
        assert_eq!(p, Publish { node: "n1".into(), secret: "s3cr3t-value".into(), high: false, count: 3 });
        assert!(!format!("{p:?}").contains("s3cr3t-value"), "the secret stays out of logs");

        // ejabberd and Prosody without the priority tag: an alert, one message.
        let p = parse_publish(&el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish node='n1'><item>\
            <notification xmlns='urn:xmpp:push:0'/></item></publish><publish-options><x xmlns='jabber:x:data' type='submit'>\
            <field var='FORM_TYPE'><value>http://jabber.org/protocol/pubsub#publish-options</value></field>\
            <field var='secret'><value>s3</value></field></x></publish-options></pubsub>"))
        .unwrap();
        assert!(p.high);
        assert_eq!(p.count, 1);

        // Tigase's priorities, which apps ask for: `low` is quiet too.
        let p = parse_publish(&el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish node='n1'><item>\
            <notification xmlns='urn:xmpp:push:0'><priority xmlns='tigase:push:priority:0'>low</priority></notification></item></publish>\
            <publish-options><x xmlns='jabber:x:data' type='submit'>\
            <field var='FORM_TYPE'><value>http://jabber.org/protocol/pubsub#publish-options</value></field>\
            <field var='secret'><value>s3</value></field></x></publish-options></pubsub>"))
        .unwrap();
        assert!(!p.high);

        let no_secret = el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish node='n1'/></pubsub>");
        assert_eq!(parse_publish(&no_secret).unwrap_err().condition, Condition::Forbidden);
        let no_node = el("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish/></pubsub>");
        assert_eq!(parse_publish(&no_node).unwrap_err().condition, Condition::BadRequest);
        let long_node = el(&format!("<pubsub xmlns='http://jabber.org/protocol/pubsub'><publish node='{}'/></pubsub>", "n".repeat(257)));
        assert_eq!(parse_publish(&long_node).unwrap_err().condition, Condition::BadRequest);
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
        let device = Device {
            platform: Platform::Apns,
            token: "ab".repeat(32),
            topic: Some("dev.xenia.matrix".into()),
            environment: Some("production".into()),
            account: Some("acct-1".into()),
        };
        let w = Wake { id: "00ff".into(), ts: 1_700_000_000_000, device: &device, high: true, count: 2 };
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
        assert!(!format!("{w:?}").contains(&device.token), "tokens stay out of logs");
        let (a, b) = (Wake::new(&device, true, 1), Wake::new(&device, true, 1));
        assert_ne!(a.id, b.id, "every request has its own id");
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
        assert!(!take(&mut b, key(), 3, 5_000), "a clock going back refills nothing");
    }

    #[test]
    fn buckets_are_bounded_and_full_ones_make_room() {
        let mut b = Buckets::new();
        let key = |i: usize| ("push.a".to_string(), i.to_string());
        for i in 0..MAX_BUCKETS {
            assert!(take(&mut b, key(i), 2, 0));
        }
        assert!(!take(&mut b, key(MAX_BUCKETS), 2, 59_999), "every bucket is still refilling");
        assert!(take(&mut b, key(0), 2, 59_999), "known ones keep working");
        assert_eq!(b.len(), MAX_BUCKETS);
        assert!(take(&mut b, key(MAX_BUCKETS), 2, 60_000), "the full ones are dropped for it");
        assert_eq!(b.len(), 2, "only those still refilling are kept");
    }

    #[test]
    fn a_failing_gateway_gets_a_growing_rest_and_a_working_one_none() {
        let t0 = Instant::now();
        let mut b = Breaker::default();
        let down = Outcome::Down { again: true };
        for _ in 0..FAILURES_BEFORE_REST - 1 {
            b.note(down, t0);
            assert!(!b.resting(t0), "a few failures are just bad luck");
        }
        b.note(down, t0);
        assert!(b.resting(t0) && !b.resting(t0 + Duration::from_secs(1)));
        b.note(down, t0);
        assert!(b.resting(t0 + Duration::from_millis(1500)), "the rest doubles");
        for _ in 0..20 {
            b.note(down, t0);
        }
        assert!(b.resting(t0 + MAX_REST - Duration::from_millis(1)) && !b.resting(t0 + MAX_REST), "and stops growing");
        b.note(Outcome::Refused, t0);
        assert!(!b.resting(t0), "an answer, even a refusal, means it's up");
        b.note(Outcome::Busy(Some(Duration::from_secs(3600))), t0);
        assert!(b.resting(t0 + MAX_REST - Duration::from_millis(1)) && !b.resting(t0 + MAX_REST), "Retry-After, within reason");
        b.note(Outcome::Delivered, t0);
        b.note(Outcome::Busy(None), t0);
        assert!(!b.resting(t0));
    }
}
