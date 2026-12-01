//! The config file (`quark.toml`): where to listen, which domains to serve, and limits.
//!
//! Chat settings people change day to day (sign-up, history, group chats…) live in the database
//! and are changed through the admin API; the config file only seeds them for a new domain.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::PartialSettings;

pub const DEFAULT_CONFIG: &str = "/etc/quark/quark.toml";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: ServerSection,
    #[serde(default, rename = "host")]
    pub hosts: Vec<HostConfig>,
    #[serde(default)]
    pub listen: Listen,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub tls: TlsSection,
    #[serde(default)]
    pub http: HttpSection,
    #[serde(default)]
    pub s2s: S2sSection,
    #[serde(default)]
    pub turn: TurnSection,
    #[serde(default)]
    pub dashboard: DashboardSection,
    #[serde(default)]
    pub update: UpdateSection,
    #[serde(default)]
    pub acme: AcmeSection,
    #[serde(default)]
    pub push_gateway: PushGatewaySection,
    #[serde(default)]
    pub public: PublicSection,
    /// Where this config was read from (not part of the file).
    #[serde(skip)]
    pub path: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSection {
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// `tracing` filter, e.g. `info` or `quark=debug`.
    #[serde(default = "default_log")]
    pub log: String,
}

impl Default for ServerSection {
    fn default() -> Self {
        ServerSection { data_dir: default_data_dir(), log: default_log() }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    pub domain: String,
    /// JIDs with full admin rights on this domain. They outrank roles set through the admin API.
    #[serde(default)]
    pub admins: Vec<String>,
    /// Starting chat settings for a domain the database hasn't seen yet.
    #[serde(default)]
    pub settings: Option<PartialSettings>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Listen {
    /// Client connections with STARTTLS (RFC 6120).
    #[serde(default = "default_c2s")]
    pub c2s: Vec<SocketAddr>,
    /// Client connections with TLS from the first byte (XEP-0368).
    #[serde(default = "default_c2s_tls")]
    pub c2s_tls: Vec<SocketAddr>,
    #[serde(default = "default_s2s")]
    pub s2s: Vec<SocketAddr>,
    #[serde(default = "default_s2s_tls")]
    pub s2s_tls: Vec<SocketAddr>,
    /// WebSocket, BOSH, uploads, invite pages and the admin API. Plain HTTP: put a TLS proxy
    /// (Caddy) in front, or set `http.tls = true`, or add `https` listeners.
    #[serde(default = "default_http")]
    pub http: Vec<SocketAddr>,
    /// The same web listener with TLS of its own (certificates from `tls.cert_dir`). With any,
    /// plain `http` requests are redirected here, except ACME challenges, `/health` and `/metrics`.
    #[serde(default)]
    pub https: Vec<SocketAddr>,
    /// Networks of TCP proxies that put a PROXY protocol v2 header before each connection
    /// (`["172.16.0.0/16"]` on Fly.io), on every TCP listener: clients, servers, web and the
    /// call relay. The header's address then counts as the client's.
    #[serde(default)]
    pub proxy_protocol: Vec<crate::turn::Cidr>,
}

impl Default for Listen {
    fn default() -> Self {
        Listen {
            c2s: default_c2s(),
            c2s_tls: default_c2s_tls(),
            s2s: default_s2s(),
            s2s_tls: default_s2s_tls(),
            http: default_http(),
            https: Vec::new(),
            proxy_protocol: Vec::new(),
        }
    }
}

/// The ports people and other servers reach the listeners at, when they differ from the ones
/// Quark listens on (a container publishing `5322:5222`). Only used to check the domain's SRV
/// records (RFC 6120 §3.2, XEP-0368): each defaults to the port of the first address in the
/// matching `[listen]` list.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSection {
    #[serde(default)]
    pub c2s_port: Option<u16>,
    #[serde(default)]
    pub c2s_tls_port: Option<u16>,
    #[serde(default)]
    pub s2s_port: Option<u16>,
    #[serde(default)]
    pub s2s_tls_port: Option<u16>,
}

/// The public port of each listener, after `[public]` and the `[listen]` defaults. None when
/// the listener is off (its list is empty) or listens on a random port (0).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PublicPorts {
    pub c2s: Option<u16>,
    pub c2s_tls: Option<u16>,
    pub s2s: Option<u16>,
    pub s2s_tls: Option<u16>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default = "default_c2s_stanza")]
    pub c2s_stanza_bytes: u64,
    #[serde(default = "default_s2s_stanza")]
    pub s2s_stanza_bytes: u64,
    /// Sustained bytes per second a client may send before reads slow down.
    #[serde(default = "default_c2s_rate")]
    pub c2s_bytes_per_sec: u64,
    /// Seconds a connection has to finish signing in.
    #[serde(default = "default_auth_timeout")]
    pub auth_timeout_secs: u64,
    /// Seconds a dropped mobile session waits to be resumed (XEP-0198).
    #[serde(default = "default_resume")]
    pub resume_secs: u64,
    /// Stanzas queued for a slow client before it is disconnected.
    #[serde(default = "default_queue")]
    pub max_queue: usize,
    /// Bytes of stanzas a session may hold for its client before it is disconnected: queued for
    /// a slow connection, or kept for one that dropped until it resumes (XEP-0198).
    #[serde(default = "default_queue_bytes")]
    pub max_queue_bytes: usize,
    /// Client connections signing in at once (TCP, WebSocket and BOSH together).
    #[serde(default = "default_unauthenticated")]
    pub max_unauthenticated: usize,
    /// Client connections signing in at once from one address (an IPv6 /64 counts as one).
    #[serde(default = "default_unauthenticated_per_ip")]
    pub max_unauthenticated_per_ip: usize,
    /// Devices one account can have online at once.
    #[serde(default = "default_sessions")]
    pub max_sessions_per_account: usize,
    /// Failed sign-ins from one address per minute before it has to wait.
    #[serde(default = "default_auth_failures")]
    pub auth_failures_per_minute: u32,
    /// Accounts one address can register per hour (in-band registration).
    #[serde(default = "default_registrations")]
    pub registrations_per_hour: u32,
    /// Networks many people connect from at once (a Movim instance, a Trillian relay, a
    /// carrier-grade NAT), as `"203.0.113.0/24"`. From these, failed sign-ins and sign-ups count
    /// per address and username (one address still makes at most 20 times
    /// `registrations_per_hour` accounts an hour), and the per-address cap on connections
    /// signing in doesn't apply (they still count toward `max_unauthenticated`).
    #[serde(default)]
    pub trusted_networks: Vec<crate::turn::Cidr>,
}

impl Limits {
    /// Whether `ip` is on one of [`Limits::trusted_networks`].
    pub fn trusted(&self, ip: Option<std::net::IpAddr>) -> bool {
        ip.is_some_and(|ip| self.trusted_networks.iter().any(|n| n.contains(ip.to_canonical())))
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            c2s_stanza_bytes: default_c2s_stanza(),
            s2s_stanza_bytes: default_s2s_stanza(),
            c2s_bytes_per_sec: default_c2s_rate(),
            auth_timeout_secs: default_auth_timeout(),
            resume_secs: default_resume(),
            max_queue: default_queue(),
            max_queue_bytes: default_queue_bytes(),
            max_unauthenticated: default_unauthenticated(),
            max_unauthenticated_per_ip: default_unauthenticated_per_ip(),
            max_sessions_per_account: default_sessions(),
            auth_failures_per_minute: default_auth_failures(),
            registrations_per_hour: default_registrations(),
            trusted_networks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TlsSection {
    /// `<domain>.crt` + `<domain>.key` (or `<domain>/fullchain.pem` + `privkey.pem`), watched and
    /// reloaded when they change.
    #[serde(default = "default_cert_dir")]
    pub cert_dir: PathBuf,
    /// Clients must use TLS before signing in.
    #[serde(default = "yes")]
    pub require_c2s: bool,
    /// Make a self-signed certificate for a domain without one, so TLS always works.
    #[serde(default = "yes")]
    pub self_signed_fallback: bool,
}

impl Default for TlsSection {
    fn default() -> Self {
        TlsSection { cert_dir: default_cert_dir(), require_c2s: true, self_signed_fallback: true }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HttpSection {
    /// The public base URL clients reach the web listener at, e.g. `https://chat.example.com`.
    /// Defaults to `https://<domain>`.
    #[serde(default)]
    pub public_url: Option<String>,
    /// Serve the admin API over HTTP (bearer token in `<data_dir>/admin.token`).
    #[serde(default)]
    pub admin_api: bool,
    /// Prometheus metrics at `/metrics`: for direct requests from loopback, requests from a
    /// trusted proxy on behalf of a private address, or with `metrics_token` for whoever
    /// presents it.
    #[serde(default = "yes")]
    pub metrics: bool,
    /// Reverse proxies whose `X-Forwarded-For` and `X-Forwarded-Proto` are believed, as
    /// networks (`"172.17.0.0/16"`). Only loopback by default: a private address alone proves
    /// nothing (under Docker every client arrives from the bridge address). Connections from
    /// these don't count toward the per-address connection cap.
    #[serde(default = "default_trusted_proxies")]
    pub trusted_proxies: Vec<crate::turn::Cidr>,
    /// A bearer token `/metrics` then requires from everyone, so scrapers can come through a
    /// reverse proxy (or from anywhere) without the proxy making every request look local.
    #[serde(default)]
    pub metrics_token: Option<String>,
    /// Strip EXIF, XMP, IPTC and comments from JPEG uploads as they stream in. Off by default:
    /// the stored file then differs from what the uploader sent, so the hash and size clients
    /// share with the link (XEP-0446/0447: Dino, Gajim) no longer match and the download is
    /// refused as corrupt. Most phone apps strip location data before uploading anyway.
    #[serde(default)]
    pub strip_photo_metadata: bool,
    /// Serve the web listener over TLS itself (certificates from `tls.cert_dir`) instead of
    /// behind a TLS proxy.
    #[serde(default)]
    pub tls: bool,
}

impl Default for HttpSection {
    fn default() -> Self {
        HttpSection {
            public_url: None,
            admin_api: false,
            metrics: true,
            trusted_proxies: default_trusted_proxies(),
            metrics_token: None,
            strip_photo_metadata: false,
            tls: false,
        }
    }
}

fn default_trusted_proxies() -> Vec<crate::turn::Cidr> {
    vec![crate::turn::Cidr::v4([127, 0, 0, 0], 8), crate::turn::Cidr::v6([0, 0, 0, 0, 0, 0, 0, 1], 128)]
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct S2sSection {
    /// Remote servers must present a valid certificate or prove themselves with dialback over TLS.
    #[serde(default = "yes")]
    pub require_tls: bool,
    /// Seconds an idle server-to-server link stays open.
    #[serde(default = "default_s2s_idle")]
    pub idle_secs: u64,
    /// Domains never talked to (their subdomains included).
    #[serde(default)]
    pub blocked: Vec<String>,
    /// Fixed addresses for remote domains instead of DNS, for private deployments and tests:
    /// `"chat.example" = "10.0.0.5:5269"` (STARTTLS) or `"tls://10.0.0.5:5270"` (direct TLS).
    #[serde(default)]
    pub routes: BTreeMap<String, String>,
    /// Networks other servers may be reached at through DNS besides public addresses, e.g.
    /// `["10.0.0.0/8"]` for a federation inside a private network. Without a route, loopback,
    /// private, link-local, cloud metadata and reserved addresses are refused, so a hostile
    /// domain's DNS can't point this server at its own network. Routes are always followed.
    #[serde(default)]
    pub allow_networks: Vec<crate::turn::Cidr>,
    /// PEM files with certificates to trust for federation besides the public CAs: a private
    /// CA, or another server's self-signed certificate.
    #[serde(default)]
    pub trusted_certs: Vec<PathBuf>,
    /// Let servers without a certificate we trust prove who they are with dialback (XEP-0220).
    #[serde(default = "yes")]
    pub dialback: bool,
    /// Only believe a remote server whose certificate we can verify: links are only opened to
    /// servers with a valid certificate, and dialback is only believed when the server called
    /// back has one. Off by default, so servers with self-signed certificates can federate
    /// through dialback, which then trusts DNS to find the real server.
    #[serde(default)]
    pub require_valid_certs: bool,
    /// The secret dialback keys are made from. Made and stored on first start when unset; set
    /// the same one on every node of a cluster.
    #[serde(default)]
    pub dialback_secret: Option<String>,
    /// Seconds a server that couldn't be reached is remembered, so messages to it fail fast.
    #[serde(default = "default_s2s_retry")]
    pub retry_secs: u64,
    /// Incoming server connections at once.
    #[serde(default = "default_s2s_incoming")]
    pub max_incoming: usize,
    /// Other servers being connected to or linked with at once. Every new domain a message
    /// names starts a link, so without a cap one account could use up the server's sockets.
    #[serde(default = "default_s2s_outgoing")]
    pub max_outgoing: usize,
    /// Seconds to reach another server and sign in before giving up on it.
    #[serde(default = "default_s2s_timeout")]
    pub timeout_secs: u64,
}

impl Default for S2sSection {
    fn default() -> Self {
        S2sSection {
            require_tls: true,
            idle_secs: default_s2s_idle(),
            blocked: Vec::new(),
            routes: BTreeMap::new(),
            allow_networks: Vec::new(),
            trusted_certs: Vec::new(),
            dialback: true,
            require_valid_certs: false,
            dialback_secret: None,
            retry_secs: default_s2s_retry(),
            max_incoming: default_s2s_incoming(),
            max_outgoing: default_s2s_outgoing(),
            timeout_secs: default_s2s_timeout(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TurnSection {
    /// Run the built-in STUN/TURN relay for calls (XEP-0215). Used when calls are on and no
    /// external relay secret is set.
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "default_turn_listen")]
    pub listen: SocketAddr,
    /// Where UDP binds instead of `listen`'s address, as an IP or a host name looked up at
    /// start: Fly.io only delivers UDP to `fly-global-services`. TCP stays on `listen`.
    #[serde(default)]
    pub udp_bind: Option<String>,
    /// The address phones are told to reach the relay at, when it differs from the domain.
    #[serde(default)]
    pub public_host: Option<String>,
    /// The public IPv4 the relay advertises for relayed addresses, when behind NAT.
    #[serde(default)]
    pub external_ip: Option<std::net::IpAddr>,
    #[serde(default = "default_relay_min")]
    pub relay_min: u16,
    #[serde(default = "default_relay_max")]
    pub relay_max: u16,
    /// Hours the relay credentials handed to clients (XEP-0215) stay valid.
    #[serde(default = "default_credential_hours")]
    pub credential_hours: u32,
    #[serde(default)]
    pub quota: TurnQuota,
    /// Which peers the relay may send to (it must never become a way into the server's network).
    #[serde(default)]
    pub peers: TurnPeers,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TurnQuota {
    /// Relayed addresses open at once, in total.
    #[serde(default = "default_turn_allocations")]
    pub allocations: usize,
    /// Relayed addresses open at once per account. Never more than an eighth of the relay port
    /// range (and at least two), so a few accounts can't take every port.
    #[serde(default = "default_turn_per_user")]
    pub allocations_per_user: usize,
    /// Kilobits per second one relayed address may carry (both directions); 0 for no limit.
    #[serde(default = "default_turn_kbps")]
    pub kbps: u32,
    /// The longest a client may ask a relayed address to live without refreshing it.
    #[serde(default = "default_turn_lifetime")]
    pub max_lifetime_secs: u32,
}

impl Default for TurnQuota {
    fn default() -> Self {
        TurnQuota {
            allocations: default_turn_allocations(),
            allocations_per_user: default_turn_per_user(),
            kbps: default_turn_kbps(),
            max_lifetime_secs: default_turn_lifetime(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TurnPeers {
    /// Relay to private (LAN) addresses. Off by default: it would let any account reach every
    /// device on the server's networks (routers, NAS boxes, docker services). Phones on the same
    /// Wi-Fi still reach each other without it, through each other's relayed addresses, which
    /// the relay connects internally.
    #[serde(default)]
    pub allow_private: bool,
    /// Relay to loopback addresses. Only for tests: it exposes services on the server itself.
    #[serde(default)]
    pub allow_loopback: bool,
    /// Networks always allowed (`"10.1.0.0/16"`), checked before everything else.
    #[serde(default)]
    pub allow: Vec<crate::turn::Cidr>,
    /// Networks never relayed to.
    #[serde(default)]
    pub deny: Vec<crate::turn::Cidr>,
}

impl Default for TurnSection {
    fn default() -> Self {
        TurnSection {
            enabled: true,
            listen: default_turn_listen(),
            udp_bind: None,
            public_host: None,
            external_ip: None,
            relay_min: default_relay_min(),
            relay_max: default_relay_max(),
            credential_hours: default_credential_hours(),
            quota: TurnQuota::default(),
            peers: TurnPeers::default(),
        }
    }
}

/// The web dashboard at `/dashboard` on the web listener (docs/dashboard.md).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardSection {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Read so configs from 0.3.0 still load, and otherwise ignored: the dashboard is same-origin only.
    #[serde(default, rename = "origins", skip_serializing)]
    pub legacy_origins: Option<toml::Value>,
    /// Hours a dashboard session lasts without being used. Sessions end after a week whatever.
    #[serde(default = "default_session_hours")]
    pub session_hours: u32,
}

impl Default for DashboardSection {
    fn default() -> Self {
        DashboardSection { enabled: true, legacy_origins: None, session_hours: default_session_hours() }
    }
}

/// Longest a dashboard session lives, used or not.
pub const DASHBOARD_MAX_HOURS: u32 = 24 * 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoUpdate {
    Off,
    Notify,
    Install,
}

impl AutoUpdate {
    pub fn as_str(self) -> &'static str {
        match self {
            AutoUpdate::Off => "off",
            AutoUpdate::Notify => "notify",
            AutoUpdate::Install => "install",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    /// Tagged releases.
    Stable,
    /// A build of every commit on main (the `edge` pre-release CI keeps up to date).
    Edge,
}

/// Checking for new builds, and installing them (docs/dashboard.md#updates).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSection {
    #[serde(default = "default_auto_update")]
    pub auto: AutoUpdate,
    #[serde(default = "default_channel")]
    pub channel: UpdateChannel,
    /// The GitHub releases API to read (a mirror, or a test server).
    #[serde(default = "default_releases_url")]
    pub releases_url: String,
}

impl Default for UpdateSection {
    fn default() -> Self {
        UpdateSection { auto: default_auto_update(), channel: default_channel(), releases_url: default_releases_url() }
    }
}

/// Certificates from an ACME CA such as Let's Encrypt (docs/config.md#acme), answered over
/// HTTP-01 on the web listener. Off by default.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcmeSection {
    #[serde(default)]
    pub enabled: bool,
    /// The CA's directory URL, or `"letsencrypt"` / `"letsencrypt-staging"`.
    #[serde(default = "default_acme_directory")]
    pub directory: String,
    /// A contact address for the CA account (optional).
    #[serde(default)]
    pub email: Option<String>,
    /// Renew this many days before a certificate expires.
    #[serde(default = "default_renew_days")]
    pub renew_days: u32,
    /// A PEM file with the CA certificate the directory's HTTPS uses, for a private ACME CA.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
}

impl Default for AcmeSection {
    fn default() -> Self {
        AcmeSection { enabled: false, directory: default_acme_directory(), email: None, renew_days: default_renew_days(), ca_file: None }
    }
}

/// Where the push app server (the `pushServer` setting) sends its wake-ups: an HTTPS gateway that
/// holds the app's APNs or FCM key (docs/config.md#push-app-server).
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PushGatewaySection {
    /// `https://…`; the app server takes no registrations without it.
    #[serde(default)]
    pub url: Option<String>,
    /// Names this server to the gateway, which may trust several servers with a secret each.
    #[serde(default)]
    pub key_id: Option<String>,
    /// The HMAC-SHA256 key shared with the gateway, at least 32 characters.
    #[serde(default)]
    pub secret: Option<String>,
    /// Devices neither registered nor pushed to for this many days are forgotten.
    #[serde(default = "default_push_keep_days")]
    pub keep_days: u32,
    /// Devices one account may register; the least recently used goes first.
    #[serde(default = "default_push_devices")]
    pub max_devices: u32,
    /// Wake-ups one device gets per minute at most (in bursts of as many).
    #[serde(default = "default_push_per_minute")]
    pub pushes_per_minute: u32,
}

impl PushGatewaySection {
    /// The URL, key id and secret, when all three are set.
    pub fn target(&self) -> Option<(&str, &str, &str)> {
        Some((self.url.as_deref()?, self.key_id.as_deref()?, self.secret.as_deref()?))
    }

    /// Whether the gateway is reached over plain HTTP, which [`Self::normalize`] allows only to
    /// a loopback address.
    pub fn plain_http(&self) -> bool {
        self.url.as_deref().is_some_and(|u| u.starts_with("http://"))
    }

    fn normalize(&mut self) -> Result<(), ConfigError> {
        let bad = |m: &str| Err(ConfigError::Invalid(format!("push_gateway.{m}")));
        for v in [&mut self.url, &mut self.key_id, &mut self.secret] {
            *v = v.take().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        }
        let given = [self.url.is_some(), self.key_id.is_some(), self.secret.is_some()];
        if given.contains(&true) && given.contains(&false) {
            return bad("url, key_id and secret go together: set all three or none.");
        }
        if let Some(u) = &self.url {
            // The URL parser quietly repairs some mistakes (dropping line breaks, `https:///x` as
            // `https://x/`), so the text is checked as written first.
            let authority = u.split_once("://").map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default());
            let written = authority.is_some_and(|a| !a.is_empty())
                && u.len() <= 2048
                && !u.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\');
            let parsed = written.then(|| reqwest::Url::parse(u).ok()).flatten();
            let Some(p) = parsed else { return bad("url isn't a valid address.") };
            if !(p.scheme() == "https" || (p.scheme() == "http" && is_loopback(&p))) {
                return bad("url must be an https:// address (plain http:// only to this machine).");
            }
            if p.host_str().is_none_or(str::is_empty) || !p.username().is_empty() || p.password().is_some() || p.fragment().is_some() {
                return bad("url must name a host, with no user name, password or #fragment.");
            }
        }
        if let Some(k) = &self.key_id {
            if k.len() > 64 || !k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
                return bad("key_id may only hold letters, digits, dots, dashes and underscores (64 at most).");
            }
        }
        if let Some(sec) = &self.secret {
            if sec.len() < 32 || sec.len() > 512 {
                return bad("secret must be 32 to 512 characters long.");
            }
        }
        if !(1..=3650).contains(&self.keep_days) {
            return bad("keep_days must be between 1 and 3650.");
        }
        if !(1..=100).contains(&self.max_devices) {
            return bad("max_devices must be between 1 and 100.");
        }
        if !(1..=600).contains(&self.pushes_per_minute) {
            return bad("pushes_per_minute must be between 1 and 600.");
        }
        Ok(())
    }
}

/// Keeps the secret out of logs and `{:?}` dumps of the config.
impl std::fmt::Debug for PushGatewaySection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushGatewaySection")
            .field("url", &self.url)
            .field("key_id", &self.key_id)
            .field("secret", &self.secret.as_ref().map(|_| "…"))
            .field("keep_days", &self.keep_days)
            .field("max_devices", &self.max_devices)
            .field("pushes_per_minute", &self.pushes_per_minute)
            .finish()
    }
}

impl Default for PushGatewaySection {
    fn default() -> Self {
        PushGatewaySection {
            url: None,
            key_id: None,
            secret: None,
            keep_days: default_push_keep_days(),
            max_devices: default_push_devices(),
            pushes_per_minute: default_push_per_minute(),
        }
    }
}

fn is_loopback(u: &reqwest::Url) -> bool {
    let h = u.host_str().unwrap_or_default();
    h == "localhost" || h.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn default_push_keep_days() -> u32 {
    30
}
fn default_push_devices() -> u32 {
    10
}
fn default_push_per_minute() -> u32 {
    20
}

pub const LETSENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
pub const LETSENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";

fn default_acme_directory() -> String {
    LETSENCRYPT.into()
}
fn default_renew_days() -> u32 {
    30
}

/// Whether `url` may be fetched over plain HTTP: only a test server on this machine.
/// `http.public_url` without a trailing slash, or None when empty. It's the start of every upload
/// and invite link, so anything a client couldn't put a path after is refused.
fn normalize_public_url(u: &str) -> Result<Option<String>, ConfigError> {
    let u = u.trim().trim_end_matches('/');
    if u.is_empty() {
        return Ok(None);
    }
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"));
    let authority = rest.map(|r| r.split('/').next().unwrap_or_default());
    let ok = authority.is_some_and(|a| !a.is_empty() && !a.contains('@')) && !u.contains(['?', '#', ' ', '\t', '"', '<', '>', '\\']);
    if !ok {
        return Err(ConfigError::Invalid(format!(
            "http.public_url: \"{u}\" isn't a base address like https://chat.example.com or https://chat.example.com:5443."
        )));
    }
    Ok(Some(u.to_string()))
}

pub(crate) fn local_test_url(url: &str) -> bool {
    url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost") || url.starts_with("http://[::1]")
}

pub const RELEASES_URL: &str = "https://api.github.com/repos/slukedev/quark/releases";

fn default_session_hours() -> u32 {
    12
}
fn default_auto_update() -> AutoUpdate {
    AutoUpdate::Notify
}
fn default_channel() -> UpdateChannel {
    UpdateChannel::Stable
}
fn default_releases_url() -> String {
    RELEASES_URL.into()
}

fn yes() -> bool {
    true
}
fn default_data_dir() -> PathBuf {
    PathBuf::from("/var/lib/quark")
}
fn default_cert_dir() -> PathBuf {
    PathBuf::from("/etc/quark/certs")
}
fn default_log() -> String {
    "info".into()
}
fn addrs(port: u16) -> Vec<SocketAddr> {
    vec![SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 0], port))]
}
fn default_c2s() -> Vec<SocketAddr> {
    addrs(5222)
}
fn default_c2s_tls() -> Vec<SocketAddr> {
    addrs(5223)
}
fn default_s2s() -> Vec<SocketAddr> {
    addrs(5269)
}
fn default_s2s_tls() -> Vec<SocketAddr> {
    addrs(5270)
}
fn default_http() -> Vec<SocketAddr> {
    addrs(5280)
}
fn default_c2s_stanza() -> u64 {
    256 * 1024
}
fn default_s2s_stanza() -> u64 {
    512 * 1024
}
fn default_c2s_rate() -> u64 {
    64 * 1024
}
fn default_auth_timeout() -> u64 {
    60
}
fn default_resume() -> u64 {
    600
}
fn default_queue() -> usize {
    10_000
}
fn default_queue_bytes() -> usize {
    8 * 1024 * 1024
}
fn default_unauthenticated() -> usize {
    2_000
}
fn default_unauthenticated_per_ip() -> usize {
    64
}
fn default_sessions() -> usize {
    64
}
fn default_auth_failures() -> u32 {
    10
}
fn default_registrations() -> u32 {
    5
}
fn default_s2s_idle() -> u64 {
    900
}
fn default_s2s_retry() -> u64 {
    60
}
fn default_s2s_incoming() -> usize {
    2000
}
fn default_s2s_outgoing() -> usize {
    2000
}
fn default_s2s_timeout() -> u64 {
    30
}
fn default_turn_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 3478))
}
fn default_relay_min() -> u16 {
    49160
}
fn default_relay_max() -> u16 {
    49200
}
fn default_credential_hours() -> u32 {
    24
}
fn default_turn_allocations() -> usize {
    1000
}
fn default_turn_per_user() -> usize {
    16
}
fn default_turn_kbps() -> u32 {
    10_000
}
fn default_turn_lifetime() -> u32 {
    3600
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("couldn't read {path}: {source}")]
    Read { path: PathBuf, source: std::io::Error },
    #[error("{message}")]
    Parse { message: String, line: Option<usize> },
    #[error("{0}")]
    Invalid(String),
}

impl ConfigError {
    /// The 1-based line the problem is on, when known.
    pub fn line(&self) -> Option<usize> {
        match self {
            ConfigError::Parse { line, .. } => *line,
            _ => None,
        }
    }
}

impl Config {
    /// Parses and checks config text. `path` is only recorded.
    pub fn parse(text: &str, path: &Path) -> Result<Config, ConfigError> {
        let mut cfg: Config = toml::from_str(text).map_err(|e| {
            let line = e.span().map(|s| text[..s.start.min(text.len())].matches('\n').count() + 1);
            ConfigError::Parse { message: e.message().to_string(), line }
        })?;
        cfg.path = path.to_path_buf();
        cfg.normalize()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read { path: path.to_path_buf(), source })?;
        Config::parse(&text, path)
    }

    /// Logs, once per run, the settings in the file that no longer do anything.
    pub fn warn_ignored(&self) {
        static WARNED: std::sync::Once = std::sync::Once::new();
        let keys = self.ignored_keys();
        if !keys.is_empty() {
            WARNED.call_once(|| tracing::warn!(?keys, file = %self.path.display(), "ignoring settings Quark no longer uses; remove them"));
        }
    }

    /// Settings still accepted in the file that no longer do anything.
    pub fn ignored_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if self.dashboard.legacy_origins.is_some() {
            keys.push("dashboard.origins");
        }
        keys
    }

    /// Lowercases domains and admin JIDs and checks they're valid and unique.
    fn normalize(&mut self) -> Result<(), ConfigError> {
        let mut seen = std::collections::HashSet::new();
        for h in &mut self.hosts {
            let d = quark_core::Jid::domain_jid(&h.domain)
                .map_err(|e| ConfigError::Invalid(format!("\"{}\" isn't a valid domain ({e}).", h.domain)))?;
            h.domain = d.domain().to_string();
            if !seen.insert(h.domain.clone()) {
                return Err(ConfigError::Invalid(format!("{} is listed twice.", h.domain)));
            }
            for a in &mut h.admins {
                let j = quark_core::Jid::parse(a).map_err(|_| ConfigError::Invalid(format!("Admin \"{a}\" isn't a valid address.")))?;
                if j.node().is_none() {
                    return Err(ConfigError::Invalid(format!("Admin \"{a}\" needs a name before the @.")));
                }
                *a = j.to_bare().to_string();
            }
        }
        let routes = std::mem::take(&mut self.s2s.routes);
        for (d, target) in routes {
            let domain = quark_core::Jid::domain_jid(&d)
                .map_err(|e| ConfigError::Invalid(format!("s2s.routes: \"{d}\" isn't a valid domain ({e}).")))?;
            crate::s2s::Target::parse_route(&target).map_err(|e| ConfigError::Invalid(format!("s2s.routes.\"{d}\": {e}")))?;
            self.s2s.routes.insert(domain.domain().to_string(), target);
        }
        for b in &mut self.s2s.blocked {
            *b = b.trim().trim_end_matches('.').to_ascii_lowercase();
        }
        if self.turn.relay_min > self.turn.relay_max {
            return Err(ConfigError::Invalid("turn.relay_min is above turn.relay_max.".into()));
        }
        if self.turn.credential_hours == 0 || self.turn.credential_hours > 24 * 30 {
            return Err(ConfigError::Invalid("turn.credential_hours must be between 1 and 720.".into()));
        }
        if self.turn.quota.max_lifetime_secs < 600 {
            return Err(ConfigError::Invalid("turn.quota.max_lifetime_secs must be at least 600.".into()));
        }
        if self.dashboard.session_hours == 0 || self.dashboard.session_hours > DASHBOARD_MAX_HOURS {
            return Err(ConfigError::Invalid(format!("dashboard.session_hours must be between 1 and {DASHBOARD_MAX_HOURS}.")));
        }
        if !self.update.releases_url.starts_with("https://") && !self.update.releases_url.starts_with("http://127.0.0.1") {
            return Err(ConfigError::Invalid("update.releases_url must be an https:// address.".into()));
        }
        match self.acme.directory.trim() {
            "letsencrypt" => self.acme.directory = LETSENCRYPT.into(),
            "letsencrypt-staging" => self.acme.directory = LETSENCRYPT_STAGING.into(),
            d if d.starts_with("https://") || local_test_url(d) => self.acme.directory = d.to_string(),
            _ => {
                return Err(ConfigError::Invalid(
                    "acme.directory must be an https:// address, \"letsencrypt\" or \"letsencrypt-staging\".".into(),
                ))
            }
        }
        if let Some(e) = &self.acme.email {
            let e = e.trim();
            if !e.is_empty() && (!e.contains('@') || e.contains([' ', ',', '\n']) || e.len() > 254) {
                return Err(ConfigError::Invalid(format!("acme.email: \"{e}\" isn't an email address.")));
            }
            self.acme.email = (!e.is_empty()).then(|| e.to_string());
        }
        if let Some(u) = self.http.public_url.take() {
            self.http.public_url = normalize_public_url(&u)?;
        }
        if !(1..=60).contains(&self.acme.renew_days) {
            return Err(ConfigError::Invalid("acme.renew_days must be between 1 and 60.".into()));
        }
        self.push_gateway.normalize()?;
        let p = &self.public;
        for (key, port) in
            [("c2s_port", p.c2s_port), ("c2s_tls_port", p.c2s_tls_port), ("s2s_port", p.s2s_port), ("s2s_tls_port", p.s2s_tls_port)]
        {
            if port == Some(0) {
                return Err(ConfigError::Invalid(format!("public.{key} must be a port between 1 and 65535.")));
            }
        }
        if let Some(h) = &self.turn.udp_bind {
            let name = !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
            if !name && h.parse::<std::net::IpAddr>().is_err() {
                return Err(ConfigError::Invalid(format!("turn.udp_bind: \"{h}\" isn't an IP address or a host name.")));
            }
        }
        Ok(())
    }

    /// Applies environment overrides, for containers: `QUARK_DOMAIN` (comma separated) adds
    /// domains, `QUARK_ADMINS` adds admins to them, `QUARK_DATA_DIR` and `QUARK_CERT_DIR` move
    /// the data and the certificates, `QUARK_LISTEN_HTTPS` and `QUARK_PROXY_PROTOCOL` set
    /// `listen.https` and `listen.proxy_protocol` (comma separated), `QUARK_PUBLIC_URL` sets
    /// `http.public_url`, `QUARK_ACME` turns ACME on
    /// with a directory (`letsencrypt`, `letsencrypt-staging`, a URL) or `off`,
    /// `QUARK_ACME_EMAIL` sets its contact, `QUARK_TURN_UDP_BIND` sets `turn.udp_bind`, and
    /// `QUARK_TURN_EXTERNAL_IP` sets `turn.external_ip` (in a container the relay can't see the
    /// host's public address, only its bridge network's), and `QUARK_TURN_PORT`,
    /// `QUARK_TURN_RELAY_MIN` and `QUARK_TURN_RELAY_MAX` move the relay, which must use the same
    /// port numbers inside and outside a container because it tells clients where to send.
    /// `QUARK_PUSH_GATEWAY_SECRET` sets `push_gateway.secret`, so it can live in a secret store.
    /// `QUARK_TRUSTED_PROXIES` (comma separated IPs or networks) replaces `http.trusted_proxies`.
    /// `QUARK_PUBLIC_C2S_PORT`, `QUARK_PUBLIC_C2S_TLS_PORT`, `QUARK_PUBLIC_S2S_PORT` and
    /// `QUARK_PUBLIC_S2S_TLS_PORT` set the `[public]` ports, for a container that publishes the
    /// listeners on other port numbers.
    pub fn apply_env(&mut self, env: impl Fn(&str) -> Option<String>) -> Result<(), ConfigError> {
        let env = |k: &str| env(k).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(dir) = env("QUARK_DATA_DIR") {
            self.server.data_dir = PathBuf::from(dir);
        }
        if let Some(dir) = env("QUARK_CERT_DIR") {
            self.tls.cert_dir = PathBuf::from(dir);
        }
        if let Some(list) = env("QUARK_LISTEN_HTTPS") {
            self.listen.https = list
                .split(',')
                .map(|a| {
                    a.trim()
                        .parse()
                        .map_err(|_| ConfigError::Invalid(format!("QUARK_LISTEN_HTTPS: \"{a}\" isn't an address like [::]:5443.")))
                })
                .collect::<Result<_, _>>()?;
        }
        if let Some(url) = env("QUARK_PUBLIC_URL") {
            self.http.public_url = Some(url);
        }
        let networks = |k: &str, list: String| -> Result<Vec<crate::turn::Cidr>, ConfigError> {
            let entries = list.split(',').map(str::trim).filter(|n| !n.is_empty());
            entries.map(|n| n.parse().map_err(|e| ConfigError::Invalid(format!("{k}: {e}")))).collect()
        };
        if let Some(list) = env("QUARK_PROXY_PROTOCOL") {
            self.listen.proxy_protocol = networks("QUARK_PROXY_PROTOCOL", list)?;
        }
        if let Some(list) = env("QUARK_TRUSTED_PROXIES") {
            self.http.trusted_proxies = networks("QUARK_TRUSTED_PROXIES", list)?;
        }
        if let Some(host) = env("QUARK_TURN_UDP_BIND") {
            self.turn.udp_bind = Some(host);
        }
        match env("QUARK_ACME").as_deref() {
            None => {}
            Some("off") => self.acme.enabled = false,
            Some(dir) => {
                self.acme.enabled = true;
                self.acme.directory = dir.to_string();
            }
        }
        if let Some(email) = env("QUARK_ACME_EMAIL") {
            self.acme.email = Some(email);
        }
        if let Some(secret) = env("QUARK_PUSH_GATEWAY_SECRET") {
            self.push_gateway.secret = Some(secret);
        }
        if let Some(ip) = env("QUARK_TURN_EXTERNAL_IP") {
            let ip = ip.parse().map_err(|_| ConfigError::Invalid(format!("QUARK_TURN_EXTERNAL_IP: \"{ip}\" isn't an IP address.")))?;
            self.turn.external_ip = Some(ip);
        }
        let port = |k: &str| -> Result<Option<u16>, ConfigError> {
            match env(k) {
                None => Ok(None),
                Some(v) => v
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p > 0)
                    .map(Some)
                    .ok_or_else(|| ConfigError::Invalid(format!("{k}: \"{v}\" isn't a port number."))),
            }
        };
        if let Some(p) = port("QUARK_TURN_PORT")? {
            self.turn.listen.set_port(p);
        }
        if let Some(p) = port("QUARK_TURN_RELAY_MIN")? {
            self.turn.relay_min = p;
        }
        if let Some(p) = port("QUARK_TURN_RELAY_MAX")? {
            self.turn.relay_max = p;
        }
        for (k, slot) in [
            ("QUARK_PUBLIC_C2S_PORT", &mut self.public.c2s_port),
            ("QUARK_PUBLIC_C2S_TLS_PORT", &mut self.public.c2s_tls_port),
            ("QUARK_PUBLIC_S2S_PORT", &mut self.public.s2s_port),
            ("QUARK_PUBLIC_S2S_TLS_PORT", &mut self.public.s2s_tls_port),
        ] {
            if let Some(p) = port(k)? {
                *slot = Some(p);
            }
        }
        if let Some(domains) = env("QUARK_DOMAIN") {
            for d in domains.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let d = d.to_ascii_lowercase();
                if !self.hosts.iter().any(|h| h.domain == d) {
                    self.hosts.push(HostConfig { domain: d, admins: Vec::new(), settings: None });
                }
            }
        }
        if let Some(admins) = env("QUARK_ADMINS") {
            for a in admins.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let Ok(j) = quark_core::Jid::parse(a) else { continue };
                if let Some(h) = self.hosts.iter_mut().find(|h| h.domain == j.domain()) {
                    let bare = j.to_bare().to_string();
                    if !h.admins.contains(&bare) {
                        h.admins.push(bare);
                    }
                }
            }
        }
        self.normalize()
    }

    /// Where each listener is reached from outside: the `[public]` port, else the port of the
    /// first address in its `[listen]` list.
    pub fn public_ports(&self) -> PublicPorts {
        let pick = |set: Option<u16>, addrs: &[SocketAddr]| addrs.first().and_then(|a| set.or(Some(a.port()))).filter(|p| *p > 0);
        let (p, l) = (&self.public, &self.listen);
        PublicPorts {
            c2s: pick(p.c2s_port, &l.c2s),
            c2s_tls: pick(p.c2s_tls_port, &l.c2s_tls),
            s2s: pick(p.s2s_port, &l.s2s),
            s2s_tls: pick(p.s2s_tls_port, &l.s2s_tls),
        }
    }

    pub fn host(&self, domain: &str) -> Option<&HostConfig> {
        self.hosts.iter().find(|h| h.domain == domain)
    }

    pub fn is_admin(&self, bare: &str) -> bool {
        self.hosts.iter().any(|h| h.admins.iter().any(|a| a == bare))
    }

    /// The config file a fresh install starts with.
    pub fn starter(domains: &[String], admins: &[String]) -> String {
        let mut s = String::from(
            "# Quark, the XMPP server. Chat settings (sign-up, history, group chats, files, calls)\n\
             # are changed live with `quark ctl` or Gluon; this file is for the server itself.\n\
             # Every key is optional. See docs/config.md for the full list.\n\n\
             [server]\ndata_dir = \"/var/lib/quark\"\nlog = \"info\"\n\n\
             [tls]\ncert_dir = \"/etc/quark/certs\"\n\n",
        );
        for d in domains {
            let mine: Vec<String> = admins.iter().filter(|a| a.ends_with(&format!("@{d}"))).map(|a| format!("\"{a}\"")).collect();
            s.push_str(&format!("[[host]]\ndomain = \"{d}\"\nadmins = [{}]\n\n", mine.join(", ")));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_config_uses_defaults() {
        let c = Config::parse("", Path::new("x")).unwrap();
        assert_eq!(c.listen.c2s[0].port(), 5222);
        assert!(c.tls.require_c2s);
    }

    #[test]
    fn ipv4_mapped_networks_match_peers_wherever_networks_are_listed() {
        let text = "[limits]\ntrusted_networks = [\"::ffff:203.0.113.0/120\"]\n[listen]\nproxy_protocol = [\"::ffff:10.0.0.0/104\"]\n[http]\ntrusted_proxies = [\"::ffff:127.0.0.1\"]\n";
        let c = Config::parse(text, Path::new("x")).unwrap();
        for peer in ["203.0.113.7", "::ffff:203.0.113.7"] {
            assert!(c.limits.trusted(Some(peer.parse().unwrap())), "{peer}");
        }
        assert!(!c.limits.trusted(Some("198.51.100.1".parse().unwrap())));
        assert!(crate::proxy::from_proxy(&c.listen.proxy_protocol, "[::ffff:10.9.8.7]:1234".parse().unwrap()));
        assert!(crate::proxy::from_proxy(&c.listen.proxy_protocol, "10.9.8.7:1234".parse().unwrap()));
        assert!(c.http.trusted_proxies[0].contains("127.0.0.1".parse().unwrap()));
        let err = Config::parse("[limits]\ntrusted_networks = [\"::ffff:0:0/64\"]\n", Path::new("x")).unwrap_err().to_string();
        assert!(err.contains("IPv4 network instead"), "{err}");
    }

    #[test]
    fn hosts_are_normalized() {
        let c =
            Config::parse("[[host]]\ndomain = \"Chat.Example.COM\"\nadmins = [\"Admin@Chat.Example.com/x\"]\n", Path::new("x")).unwrap();
        assert_eq!(c.hosts[0].domain, "chat.example.com");
        assert_eq!(c.hosts[0].admins[0], "admin@chat.example.com");
    }

    #[test]
    fn the_push_gateway_needs_https_and_a_long_secret_and_never_shows_it() {
        let secret = "0123456789abcdef0123456789abcdef";
        let ok = format!("[push_gateway]\nurl = \"https://push.example/api/xmpp\"\nkey_id = \"chat.example\"\nsecret = \"{secret}\"\n");
        let c = Config::parse(&ok, Path::new("x")).unwrap();
        assert_eq!(c.push_gateway.target(), Some(("https://push.example/api/xmpp", "chat.example", secret)));
        assert!(!format!("{c:?}").contains(secret));
        assert!(Config::parse("", Path::new("x")).unwrap().push_gateway.target().is_none());
        for bad in [
            ok.replace("https://", "http://"),
            ok.replace("https://push.example", "https://me@push.example"),
            ok.replace("https://push.example", "https://me:pw@push.example"),
            ok.replace("https://push.example", "http://127.0.0.1.push.example"),
            ok.replace("https://push.example", "http://localhost.push.example"),
            ok.replace("https://push.example", "http://10.0.0.5"),
            ok.replace("https://push.example", "https://push.exa\\tmple"),
            ok.replace("https://push.example/api/xmpp", "https://push.example/api#xmpp"),
            ok.replace("https://push.example", "https://"),
            ok.replace("https://push.example", "ftp://push.example"),
            ok.replace(secret, "short"),
            ok.replace("chat.example", "chat example"),
            "[push_gateway]\nurl = \"https://push.example\"\n".to_string(),
            format!("{ok}max_devices = 0\n"),
        ] {
            assert!(Config::parse(&bad, Path::new("x")).is_err(), "{bad}");
        }
        for local in ["http://127.0.0.1:9", "http://[::1]:9", "http://localhost:9"] {
            let c = Config::parse(&ok.replace("https://push.example", local), Path::new("x")).expect("a gateway on this machine");
            assert!(c.push_gateway.plain_http());
        }
        assert!(!c.push_gateway.plain_http());
        let mut c = Config::parse("", Path::new("x")).unwrap();
        c.push_gateway.url = Some("https://push.example".into());
        c.push_gateway.key_id = Some("k".into());
        c.apply_env(|k| (k == "QUARK_PUSH_GATEWAY_SECRET").then(|| secret.to_string())).unwrap();
        assert_eq!(c.push_gateway.secret.as_deref(), Some(secret));
    }

    #[test]
    fn errors_have_lines() {
        let e = Config::parse("[server]\nlog = \"info\"\nbogus = 1\n", Path::new("x")).unwrap_err();
        assert_eq!(e.line(), Some(3));
    }

    #[test]
    fn env_adds_domains_and_admins() {
        let mut c = Config::parse("", Path::new("x")).unwrap();
        c.apply_env(|k| match k {
            "QUARK_DOMAIN" => Some("a.test, b.test".into()),
            "QUARK_ADMINS" => Some("root@a.test".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(c.hosts.len(), 2);
        assert_eq!(c.hosts[0].admins, vec!["root@a.test".to_string()]);
    }

    #[test]
    fn env_sets_the_relay_external_ip() {
        let mut c = Config::parse("[turn]\nexternal_ip = \"192.0.2.1\"\n", Path::new("x")).unwrap();
        c.apply_env(|k| (k == "QUARK_TURN_EXTERNAL_IP").then(|| " 203.0.113.7 ".into())).unwrap();
        assert_eq!(c.turn.external_ip, Some("203.0.113.7".parse().unwrap()));
        let mut c = Config::parse("", Path::new("x")).unwrap();
        assert!(c.apply_env(|k| (k == "QUARK_TURN_EXTERNAL_IP").then(|| "turn.example".into())).is_err());
    }

    #[test]
    fn public_ports_default_to_the_first_listener() {
        let c = Config::parse("", Path::new("x")).unwrap();
        assert_eq!(c.public_ports(), PublicPorts { c2s: Some(5222), c2s_tls: Some(5223), s2s: Some(5269), s2s_tls: Some(5270) });
        let c = Config::parse(
            "[public]\nc2s_port = 5322\ns2s_tls_port = 5371\n[listen]\nc2s = [\"[::]:5222\", \"0.0.0.0:6222\"]\nc2s_tls = [\"[::]:7223\"]\ns2s = []\ns2s_tls = []\n",
            Path::new("x"),
        )
        .unwrap();
        // A listener that's off has no public port, even with one set.
        assert_eq!(c.public_ports(), PublicPorts { c2s: Some(5322), c2s_tls: Some(7223), s2s: None, s2s_tls: None });
        // A random port (tests) can't be checked.
        let c = Config::parse("[listen]\nc2s = [\"127.0.0.1:0\"]\n", Path::new("x")).unwrap();
        assert_eq!(c.public_ports().c2s, None);
        for bad in
            ["[public]\nc2s_port = 0\n", "[public]\ns2s_port = 70000\n", "[public]\nc2s_port = \"5322\"\n", "[public]\nhttp_port = 1\n"]
        {
            assert!(Config::parse(bad, Path::new("x")).is_err(), "{bad}");
        }
        assert!(Config::parse("[public]\nc2s_port = 0\n", Path::new("x")).unwrap_err().to_string().contains("public.c2s_port"));
    }

    #[test]
    fn env_sets_the_public_ports() {
        let mut c = Config::parse("[public]\ns2s_tls_port = 5371\n", Path::new("x")).unwrap();
        c.apply_env(|k| match k {
            "QUARK_PUBLIC_C2S_PORT" => Some(" 5322 ".into()),
            "QUARK_PUBLIC_C2S_TLS_PORT" => Some("5323".into()),
            "QUARK_PUBLIC_S2S_PORT" => Some("5369".into()),
            "QUARK_PUBLIC_S2S_TLS_PORT" => Some("".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(c.public_ports(), PublicPorts { c2s: Some(5322), c2s_tls: Some(5323), s2s: Some(5369), s2s_tls: Some(5371) });
        for (k, v) in [
            ("QUARK_PUBLIC_C2S_PORT", "0"),
            ("QUARK_PUBLIC_S2S_PORT", "fivek"),
            ("QUARK_PUBLIC_C2S_TLS_PORT", "65536"),
            ("QUARK_PUBLIC_S2S_TLS_PORT", "-1"),
        ] {
            let mut c = Config::parse("", Path::new("x")).unwrap();
            let e = c.apply_env(|x| (x == k).then(|| v.into())).unwrap_err().to_string();
            assert!(e.contains(k) && e.contains(v), "{e}");
        }
    }

    #[test]
    fn env_replaces_the_trusted_proxies() {
        let mut c = Config::parse("[http]\ntrusted_proxies = [\"10.0.0.0/8\"]\n", Path::new("x")).unwrap();
        c.apply_env(|k| (k == "QUARK_TRUSTED_PROXIES").then(|| " 172.19.0.5 , 172.20.0.0/16,::1,".into())).unwrap();
        let got: Vec<String> = c.http.trusted_proxies.iter().map(ToString::to_string).collect();
        assert_eq!(got, ["172.19.0.5/32", "172.20.0.0/16", "::1/128"], "replaced, not merged");
        // Unset or empty: the file's list stays.
        for v in [None, Some(""), Some("  ")] {
            let mut c = Config::parse("[http]\ntrusted_proxies = [\"10.0.0.0/8\"]\n", Path::new("x")).unwrap();
            c.apply_env(|k| (k == "QUARK_TRUSTED_PROXIES").then(|| v.map(String::from)).flatten()).unwrap();
            assert_eq!(c.http.trusted_proxies.iter().map(ToString::to_string).collect::<Vec<_>>(), ["10.0.0.0/8"]);
        }
        let mut c = Config::parse("", Path::new("x")).unwrap();
        let e = c.apply_env(|k| (k == "QUARK_TRUSTED_PROXIES").then(|| "172.19.0.0/16, caddy".into())).unwrap_err().to_string();
        assert!(e.contains("QUARK_TRUSTED_PROXIES") && e.contains("caddy"), "{e}");
    }

    #[test]
    fn env_moves_the_relay_ports() {
        let mut c = Config::parse("", Path::new("x")).unwrap();
        c.apply_env(|k| match k {
            "QUARK_TURN_PORT" => Some("3479".into()),
            "QUARK_TURN_RELAY_MIN" => Some("49210".into()),
            "QUARK_TURN_RELAY_MAX" => Some("49250".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!((c.turn.listen.port(), c.turn.relay_min, c.turn.relay_max), (3479, 49210, 49250));
        let mut c = Config::parse("", Path::new("x")).unwrap();
        assert!(c.apply_env(|k| (k == "QUARK_TURN_PORT").then(|| "nope".into())).is_err());
        let mut c = Config::parse("", Path::new("x")).unwrap();
        assert!(c.apply_env(|k| (k == "QUARK_TURN_RELAY_MIN").then(|| "60000".into())).is_err(), "min above max is refused");
    }

    #[test]
    fn env_sets_up_a_proxied_host_like_fly() {
        let mut c = Config::parse("", Path::new("x")).unwrap();
        c.apply_env(|k| {
            let v = match k {
                "QUARK_CERT_DIR" => "/var/lib/quark/certs",
                "QUARK_LISTEN_HTTPS" => "[::]:5443, 0.0.0.0:8443",
                "QUARK_PROXY_PROTOCOL" => "172.16.0.0/16",
                "QUARK_TURN_UDP_BIND" => "fly-global-services",
                "QUARK_ACME" => "letsencrypt-staging",
                "QUARK_ACME_EMAIL" => " ops@example.com ",
                _ => return None,
            };
            Some(v.to_string())
        })
        .unwrap();
        assert_eq!(c.tls.cert_dir, PathBuf::from("/var/lib/quark/certs"));
        assert_eq!(c.listen.https.iter().map(|a| a.port()).collect::<Vec<_>>(), vec![5443, 8443]);
        assert!(c.listen.proxy_protocol[0].contains("172.16.9.9".parse().unwrap()));
        assert_eq!(c.turn.udp_bind.as_deref(), Some("fly-global-services"));
        assert!(c.acme.enabled);
        assert_eq!((c.acme.directory.as_str(), c.acme.email.as_deref()), (LETSENCRYPT_STAGING, Some("ops@example.com")));

        let mut off = Config::parse("[acme]\nenabled = true\n", Path::new("x")).unwrap();
        off.apply_env(|k| (k == "QUARK_ACME").then(|| "off".into())).unwrap();
        assert!(!off.acme.enabled);
        for (k, v) in [("QUARK_LISTEN_HTTPS", "5443"), ("QUARK_PROXY_PROTOCOL", "fly"), ("QUARK_ACME", "http://ca.example/dir")] {
            let mut c = Config::parse("", Path::new("x")).unwrap();
            assert!(c.apply_env(|x| (x == k).then(|| v.into())).is_err(), "{k}={v}");
        }
    }

    #[test]
    fn acme_settings_are_checked() {
        let c = Config::parse("[acme]\nenabled = true\ndirectory = \"letsencrypt\"\nemail = \"\"\n", Path::new("x")).unwrap();
        assert_eq!((c.acme.directory.as_str(), c.acme.email.as_deref(), c.acme.renew_days), (LETSENCRYPT, None, 30));
        assert!(!Config::parse("", Path::new("x")).unwrap().acme.enabled, "off unless asked for");
        assert!(Config::parse("[acme]\ndirectory = \"http://127.0.0.1:14000/dir\"\n", Path::new("x")).is_ok(), "a local test CA");
        for bad in ["directory = \"ftp://x\"", "email = \"nobody\"", "email = \"a@b.test, c@d.test\"", "renew_days = 0", "renew_days = 90"]
        {
            assert!(Config::parse(&format!("[acme]\n{bad}\n"), Path::new("x")).is_err(), "{bad}");
        }
        assert!(Config::parse("[turn]\nudp_bind = \"10.0.0.1\"\n", Path::new("x")).is_ok());
        assert!(Config::parse("[turn]\nudp_bind = \"bad host\"\n", Path::new("x")).is_err());
    }

    #[test]
    fn s2s_routes_are_checked() {
        let c = Config::parse("[s2s.routes]\n\"B.Test\" = \"127.0.0.1:5269\"\n", Path::new("x")).unwrap();
        assert_eq!(c.s2s.routes.get("b.test").map(String::as_str), Some("127.0.0.1:5269"));
        assert!(Config::parse("[s2s.routes]\n\"b.test\" = \"nowhere\"\n", Path::new("x")).is_err());
    }

    #[test]
    fn old_dashboard_origins_still_load_and_are_ignored() {
        for value in ["[\"https://dash.example\"]", "[]", "\"not even a list\""] {
            let c = Config::parse(&format!("[dashboard]\norigins = {value}\nsession_hours = 6\n"), Path::new("x")).unwrap();
            assert_eq!((c.ignored_keys(), c.dashboard.session_hours), (vec!["dashboard.origins"], 6), "{value}");
            assert!(!toml::to_string(&c).unwrap().contains("origins"), "never written back");
        }
        assert!(Config::parse("", Path::new("x")).unwrap().ignored_keys().is_empty());
        assert!(Config::parse("[dashboard]\norigin = []\n", Path::new("x")).is_err(), "other unknown keys are still refused");
    }

    #[test]
    fn dashboard_session_hours_are_capped_at_a_week() {
        assert!(Config::parse("[dashboard]\nsession_hours = 169\n", Path::new("x")).is_err());
        assert!(Config::parse("[dashboard]\nsession_hours = 0\n", Path::new("x")).is_err());
        assert_eq!(Config::parse("[dashboard]\nsession_hours = 168\n", Path::new("x")).unwrap().dashboard.session_hours, 168);
    }

    #[test]
    fn update_section_parses() {
        let c = Config::parse("[update]\nauto = \"install\"\nchannel = \"edge\"\n", Path::new("x")).unwrap();
        assert_eq!((c.update.auto, c.update.channel), (AutoUpdate::Install, UpdateChannel::Edge));
        assert_eq!(Config::parse("", Path::new("x")).unwrap().update.auto, AutoUpdate::Notify);
        assert!(Config::parse("[update]\nauto = \"sometimes\"\n", Path::new("x")).is_err());
        assert!(Config::parse("[update]\nreleases_url = \"http://evil.test/\"\n", Path::new("x")).is_err());
    }

    #[test]
    fn public_urls_are_checked_and_trimmed() {
        let c = Config::parse("[http]\npublic_url = \" https://chat.example.com:5443/ \"\n", Path::new("x")).unwrap();
        assert_eq!(c.http.public_url.as_deref(), Some("https://chat.example.com:5443"));
        let c = Config::parse("[http]\npublic_url = \"\"\n", Path::new("x")).unwrap();
        assert_eq!(c.http.public_url, None);
        for bad in ["chat.example.com", "https://", "https:///x", "ftp://chat.example.com", "https://a.test/?x=1", "https://me@a.test"] {
            assert!(Config::parse(&format!("[http]\npublic_url = \"{bad}\"\n"), Path::new("x")).is_err(), "{bad}");
        }
        let mut c = Config::parse("", Path::new("x")).unwrap();
        c.apply_env(|k| (k == "QUARK_PUBLIC_URL").then(|| "https://chat.example.com/".into())).unwrap();
        assert_eq!(c.http.public_url.as_deref(), Some("https://chat.example.com"));
        let mut c = Config::parse("", Path::new("x")).unwrap();
        assert!(c.apply_env(|k| (k == "QUARK_PUBLIC_URL").then(|| "chat.example.com:443".into())).is_err());
    }

    #[test]
    fn starter_parses() {
        let s = Config::starter(&["a.test".into()], &["me@a.test".into()]);
        let c = Config::parse(&s, Path::new("x")).unwrap();
        assert_eq!(c.hosts[0].admins, vec!["me@a.test".to_string()]);
    }
}
