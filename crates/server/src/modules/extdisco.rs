//! External service discovery (XEP-0215): STUN and TURN servers for calls, with short-lived
//! TURN credentials (TURN REST scheme) for the built-in relay or an external one set through the
//! admin API. Only local accounts get credentials.
//!
//! The relay is listed by name and, first, by IP address: QXmpp (Kaidan) reads each `host` as
//! an IP literal and never looks a name up, so with names alone it has no STUN or TURN at all.
//! XEP-0215 §3 allows either; other clients just get the same relay twice.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::Mutex;
use quark_core::stanza::IqType;
use quark_core::{ns, Element, StanzaError};

use super::{ok, IqCtx, IqResult, IqTarget, Module};
use crate::server::Host;
use crate::turn::{self, Credentials};

/// How long looking up the relay's name may take, and how long the answer is kept: a name that
/// doesn't resolve is tried again sooner.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
const LOOKUP_TTL: Duration = Duration::from_secs(300);
const LOOKUP_FAILED_TTL: Duration = Duration::from_secs(30);
/// Names kept (they come from the config and the admin API, so there are only ever a few).
const LOOKUP_CACHE: usize = 16;

#[derive(Default)]
pub struct ExtDisco {
    /// Relay names looked up: their addresses (at most one IPv4 and one IPv6) and until when.
    resolved: Mutex<HashMap<String, (Vec<IpAddr>, Instant)>>,
}

impl ExtDisco {
    /// The addresses to list the relay under besides `host`: `external_ip` when the config sets
    /// one for the built-in relay, else what `host` resolves to. None when `host` is an address.
    async fn addresses(&self, host: &str, port: u16, external_ip: Option<IpAddr>) -> Vec<IpAddr> {
        if host.parse::<IpAddr>().is_ok() {
            return Vec::new();
        }
        if let Some(ip) = external_ip {
            return vec![ip];
        }
        let now = Instant::now();
        if let Some((ips, until)) = self.resolved.lock().get(host) {
            if *until > now {
                return ips.clone();
            }
        }
        let found = match tokio::time::timeout(LOOKUP_TIMEOUT, tokio::net::lookup_host((host, port))).await {
            Ok(Ok(addrs)) => {
                let addrs: Vec<IpAddr> = addrs.map(|a| a.ip().to_canonical()).collect();
                // One of each family, IPv4 first: it works on more networks.
                [addrs.iter().find(|a| a.is_ipv4()), addrs.iter().find(|a| a.is_ipv6())].into_iter().flatten().copied().collect()
            }
            Ok(Err(e)) => {
                tracing::debug!(host, error = %e, "extdisco: the relay's name doesn't resolve");
                Vec::new()
            }
            Err(_) => {
                tracing::debug!(host, "extdisco: looking up the relay's name timed out");
                Vec::new()
            }
        };
        let ttl = if found.is_empty() { LOOKUP_FAILED_TTL } else { LOOKUP_TTL };
        let mut cache = self.resolved.lock();
        if cache.len() >= LOOKUP_CACHE && !cache.contains_key(host) {
            cache.retain(|_, (_, until)| *until > now);
            if cache.len() >= LOOKUP_CACHE {
                cache.clear();
            }
        }
        cache.insert(host.to_string(), (found.clone(), now + ttl));
        found
    }
}

/// One advertised service.
struct Service {
    host: String,
    port: u16,
    kind: &'static str,
    transport: &'static str,
    creds: Option<Credentials>,
}

impl Service {
    fn to_element(&self) -> Element {
        let mut el = Element::new("service", ns::EXTDISCO)
            .attr_set("host", self.host.as_str())
            .attr_set("port", self.port.to_string())
            .attr_set("type", self.kind)
            .attr_set("transport", self.transport);
        if let Some(c) = &self.creds {
            el = el
                .attr_set("username", c.username.as_str())
                .attr_set("password", c.password.as_str())
                .attr_set("expires", quark_core::time::xep82(c.expires_ms))
                .attr_set("restricted", "1");
        }
        el
    }
}

/// What the account may use right now: the external relay when one is set, else the built-in
/// relay when it's running, else nothing. Listed by address first, then by name.
async fn services(m: &ExtDisco, cx: &IqCtx<'_>, user: &str) -> Result<Vec<Service>, StanzaError> {
    let cfg = cx.srv.config();
    let ttl = u64::from(cfg.turn.credential_hours) * 3600;
    let now = quark_core::time::now_ms();
    let calls_host = cx.host.settings().calls.host.clone();
    let (host, port, secret, external_ip) = match turn::external(cx.srv).await.map_err(|_| StanzaError::internal())? {
        Some(ext) => (ext.host.unwrap_or(calls_host), ext.port.unwrap_or(3478), ext.secret, None),
        None => match (cx.srv.turn.relay(), cx.srv.turn.addrs()) {
            (Some(relay), Some((udp, _))) if cx.srv.turn.running() => {
                (cfg.turn.public_host.clone().unwrap_or(calls_host), udp.port(), relay.secret().to_string(), cfg.turn.external_ip)
            }
            _ => return Ok(Vec::new()),
        },
    };
    let creds = turn::rest_credentials(&secret, user, ttl, now);
    let mut hosts: Vec<String> = m.addresses(&host, port, external_ip).await.iter().map(IpAddr::to_string).collect();
    hosts.push(host);
    let mut out = Vec::with_capacity(hosts.len() * 3);
    for host in hosts {
        out.push(Service { host: host.clone(), port, kind: "stun", transport: "udp", creds: None });
        out.push(Service { host: host.clone(), port, kind: "turn", transport: "udp", creds: Some(creds.clone()) });
        out.push(Service { host, port, kind: "turn", transport: "tcp", creds: Some(creds.clone()) });
    }
    Ok(out)
}

#[async_trait]
impl Module for ExtDisco {
    fn name(&self) -> &'static str {
        "external_services"
    }

    fn snapshot_names(&self, host: &Host) -> Vec<&'static str> {
        if host.settings().calls.on {
            vec!["external_services", "turn_external"]
        } else {
            Vec::new()
        }
    }

    fn server_features(&self, host: &Host) -> Vec<&'static str> {
        if host.settings().calls.on {
            vec![ns::EXTDISCO]
        } else {
            Vec::new()
        }
    }

    fn iq_namespaces(&self) -> &'static [(&'static str, IqTarget)] {
        &[(ns::EXTDISCO, IqTarget::Server)]
    }

    async fn handle_iq(&self, cx: &IqCtx<'_>) -> IqResult {
        if cx.kind != IqType::Get {
            return Err(StanzaError::bad_request());
        }
        if !cx.host.settings().calls.on {
            return Err(StanzaError::service_unavailable().with_text("Calls are turned off on this server."));
        }
        let Some(user) = cx.local_sender() else {
            return Err(StanzaError::forbidden().with_text("Only accounts on this server can use its call relay."));
        };
        let all = services(self, cx, &user.to_string()).await?;
        match cx.payload.name() {
            "services" => {
                let kind = cx.payload.attr("type");
                let list = all.iter().filter(|s| kind.is_none_or(|k| k == s.kind)).map(Service::to_element);
                ok(Element::new("services", ns::EXTDISCO).attr_opt("type", kind).children_from(list))
            }
            "credentials" => {
                // Each requested service (by host and type, optionally port and transport) gets
                // fresh credentials (XEP-0215 §3.3). The transport matters to clients that take
                // the first service of the answer for the one they asked about (Monal).
                let mut out = Vec::new();
                for want in cx.payload.children().filter(|c| c.is("service", ns::EXTDISCO)) {
                    let port = want.attr("port").and_then(|p| p.parse::<u16>().ok());
                    out.extend(
                        all.iter()
                            .filter(|s| s.creds.is_some())
                            .filter(|s| want.attr("host") == Some(s.host.as_str()) && want.attr("type").is_none_or(|t| t == s.kind))
                            .filter(|s| port.is_none_or(|p| p == s.port))
                            .filter(|s| want.attr("transport").is_none_or(|t| t == s.transport))
                            .map(Service::to_element),
                    );
                }
                if out.is_empty() {
                    return Err(StanzaError::item_not_found().with_text("There are no credentials for that service."));
                }
                ok(Element::new("credentials", ns::EXTDISCO).children_from(out))
            }
            _ => Err(StanzaError::bad_request()),
        }
    }
}
