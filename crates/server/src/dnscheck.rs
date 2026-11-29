//! A self-check of each served domain's SRV records against the ports this server is reached
//! at (`[public]`, docs/config.md).
//!
//! Apps and servers look up `_xmpp-client._tcp` and `_xmpp-server._tcp` first, and without a
//! record fall back to the domain on 5222 or 5269 (RFC 6120 §3.2.1). A container that publishes
//! `5322:5222` without a record is unreachable for them, and nothing else would say so. Direct
//! TLS (`_xmpps-client._tcp`, `_xmpps-server._tcp`, XEP-0368) has no fallback port, so a missing
//! record there only means direct TLS isn't used.
//!
//! The check runs in the background at start, every hour and after a config or settings change.
//! The result is kept for the admin snapshot, and logged when it changes. A lookup that fails
//! (SERVFAIL, a timeout) means "couldn't check", never "missing".

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::config::PublicPorts;
use crate::modules::{Event, Module};
use crate::s2s::dns::{self, Srv, SrvAnswer};
use crate::server::Server;

/// How often the records are looked at, besides after a change.
const INTERVAL: Duration = Duration::from_secs(3600);
/// One SRV lookup, retries included.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// Ports of existing records reported, at most (a zone can list hundreds).
const MAX_RECORDS: usize = 16;
/// What a suggested record uses.
const PRIORITY: u16 = 0;
const WEIGHT: u16 = 5;
const TTL: u32 = 3600;

/// Answers SRV questions. The system resolver by default; tests put in fixed answers.
#[async_trait]
pub trait SrvLookup: Send + Sync {
    /// The SRV records at `name` (fully qualified, with the final dot).
    async fn srv(&self, name: &str) -> SrvAnswer;
}

/// The same resolver setup federation uses.
struct Hickory(hickory_resolver::TokioResolver);

#[async_trait]
impl SrvLookup for Hickory {
    async fn srv(&self, name: &str) -> SrvAnswer {
        dns::lookup_srv(&self.0, name, false).await
    }
}

/// Fixed answers by name (fully qualified, with the final dot); other names have no records.
/// For tests and private deployments that shouldn't ask DNS.
#[derive(Debug, Clone, Default)]
pub struct FixedAnswers(pub HashMap<String, SrvAnswer>);

#[async_trait]
impl SrvLookup for FixedAnswers {
    async fn srv(&self, name: &str) -> SrvAnswer {
        self.0.get(name).cloned().unwrap_or(Ok(None))
    }
}

/// The four XMPP services a domain can advertise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// `_xmpp-client._tcp`: clients with STARTTLS (RFC 6120 §3.2).
    Client,
    /// `_xmpps-client._tcp`: clients with direct TLS (XEP-0368).
    ClientTls,
    /// `_xmpp-server._tcp`: servers with STARTTLS (RFC 6120 §3.2).
    Server,
    /// `_xmpps-server._tcp`: servers with direct TLS (XEP-0368).
    ServerTls,
}

impl Service {
    pub const ALL: [Service; 4] = [Service::Client, Service::ClientTls, Service::Server, Service::ServerTls];

    pub fn label(self) -> &'static str {
        match self {
            Service::Client => "_xmpp-client._tcp",
            Service::ClientTls => "_xmpps-client._tcp",
            Service::Server => "_xmpp-server._tcp",
            Service::ServerTls => "_xmpps-server._tcp",
        }
    }

    /// The port tried without a record: only STARTTLS has one (RFC 6120 §3.2.1).
    fn fallback(self) -> Option<u16> {
        match self {
            Service::Client => Some(5222),
            Service::Server => Some(5269),
            Service::ClientTls | Service::ServerTls => None,
        }
    }

    fn federation(self) -> bool {
        matches!(self, Service::Server | Service::ServerTls)
    }

    fn who(self) -> &'static str {
        if self.federation() {
            "other servers"
        } else {
            "apps"
        }
    }

    fn port(self, p: &PublicPorts) -> Option<u16> {
        match self {
            Service::Client => p.c2s,
            Service::ClientTls => p.c2s_tls,
            Service::Server => p.s2s,
            Service::ServerTls => p.s2s_tls,
        }
    }
}

/// A record to create, as data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Record {
    pub name: String,
    pub priority: u16,
    pub weight: u16,
    pub port: u16,
    pub target: String,
}

impl Record {
    /// The record as a zone file line.
    pub fn zone(&self) -> String {
        format!("{}. {TTL} IN SRV {} {} {} {}.", self.name, self.priority, self.weight, self.port, self.target)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Some apps or servers can't connect.
    Warning,
    /// Works, but could be better.
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// No record at all.
    Missing,
    /// Records, but none for the public port.
    WrongPort,
    /// A lone "." target: the service is said not to be offered.
    NotOffered,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    /// `_xmpp-client._tcp` and so on.
    pub service: &'static str,
    pub kind: Kind,
    pub severity: Severity,
    pub message: String,
    /// The ports the existing records name.
    pub found: Vec<u16>,
    pub record: Record,
    /// `record` as a zone file line.
    pub zone: String,
}

/// What one service's lookup says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    /// The lookup failed: nothing is known.
    Unchecked(String),
    Problem(Problem),
}

/// Compares one SRV answer for `domain` (as DNS sees it) with the port `service` is reached at.
pub fn compare(domain: &str, service: Service, port: u16, answer: &SrvAnswer) -> Outcome {
    let records: &[Srv] = match answer {
        Err(e) => return Outcome::Unchecked(e.clone()),
        Ok(None) => &[],
        Ok(Some(rs)) => rs,
    };
    let label = service.label();
    let who = service.who();
    // The suggested record targets the domain, or keeps the host an existing record names.
    let problem = |kind, severity, found: Vec<u16>, target: &str, message: String| {
        let record = Record { name: format!("{label}.{domain}"), priority: PRIORITY, weight: WEIGHT, port, target: target.to_string() };
        Outcome::Problem(Problem { service: label, kind, severity, message, found, zone: record.zone(), record })
    };
    // RFC 2782: a lone "." target means the service is decidedly not available. For direct TLS
    // that's no worse than having no record.
    if records.len() == 1 && records[0].target.host == "." {
        let severity = if service.fallback().is_some() { Severity::Warning } else { Severity::Info };
        return problem(
            Kind::NotOffered,
            severity,
            Vec::new(),
            domain,
            format!(
                "The {label} record for {domain} says the service isn't offered (target \".\"), but this server takes {who} on port {port}. Replace it with the record shown."
            ),
        );
    }
    let usable = || records.iter().filter(|r| r.target.host != ".");
    if usable().any(|r| r.target.port == port) {
        return Outcome::Ok;
    }
    let mut found: Vec<u16> = usable().map(|r| r.target.port).collect();
    found.sort_unstable();
    found.dedup();
    found.truncate(MAX_RECORDS);
    if found.is_empty() {
        return match service.fallback() {
            Some(std) if std == port => Outcome::Ok,
            Some(std) => problem(
                Kind::Missing,
                Severity::Warning,
                found,
                domain,
                format!(
                    "{domain} has no {label} record, so {who} try port {std} and won't find this server on port {port}. Add the record shown."
                ),
            ),
            None => problem(
                Kind::Missing,
                Severity::Info,
                found,
                domain,
                format!("{domain} has no {label} record, so {who} don't use direct TLS on port {port}. Add the record shown to offer it."),
            ),
        };
    }
    let listed = found.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
    let ports = if found.len() == 1 { "port" } else { "ports" };
    let host = usable().min_by_key(|r| r.priority).map_or(domain, |r| r.target.host.as_str());
    problem(
        Kind::WrongPort,
        Severity::Warning,
        found,
        host,
        format!("The {label} record for {domain} names {ports} {listed}, but this server takes {who} on port {port}. Change it to the record shown."),
    )
}

/// Domains with no public DNS to check: IP literals, single labels and special-use names
/// (RFC 6761, RFC 6762, RFC 8375).
pub fn skipped(domain: &str) -> bool {
    let d = domain.trim_end_matches('.');
    if d.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_ok() || !d.contains('.') {
        return true;
    }
    const SPECIAL: &[&str] = &["localhost", "invalid", "test", "example", "local", "internal", "home.arpa"];
    SPECIAL.iter().any(|s| d == *s || d.strip_suffix(s).is_some_and(|p| p.ends_with('.')))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warning,
    /// Not checked yet, or a lookup failed.
    Unchecked,
    /// A domain without public DNS (an IP address, `localhost`, `*.test`).
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unchecked {
    pub service: &'static str,
    pub reason: String,
}

/// One domain's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostDns {
    pub status: Status,
    pub checked_at: Option<i64>,
    pub problems: Vec<Problem>,
    pub unchecked: Vec<Unchecked>,
}

impl HostDns {
    fn not_yet() -> HostDns {
        HostDns { status: Status::Unchecked, checked_at: None, problems: Vec::new(), unchecked: Vec::new() }
    }

    /// Whether `other` says the same, whenever it was checked.
    fn same_as(&self, other: &HostDns) -> bool {
        // The reasons for a failed lookup vary from one try to the next; which ones failed matters.
        let failed = |r: &HostDns| r.unchecked.iter().map(|u| u.service).collect::<Vec<_>>();
        self.status == other.status && self.problems == other.problems && failed(self) == failed(other)
    }
}

/// Checks one domain: each service with a public port, the server ones only with federation on.
pub async fn check_host(lookup: &dyn SrvLookup, domain: &str, ports: &PublicPorts, federation: bool) -> HostDns {
    let now = quark_core::time::now_ms();
    let Some(ascii) = dns::to_ascii(domain).filter(|d| !skipped(d)) else {
        return HostDns { status: Status::Skipped, checked_at: Some(now), problems: Vec::new(), unchecked: Vec::new() };
    };
    let wanted: Vec<(Service, u16)> =
        Service::ALL.into_iter().filter(|s| federation || !s.federation()).filter_map(|s| s.port(ports).map(|p| (s, p))).collect();
    let answers = futures_util::future::join_all(wanted.iter().map(|(s, _)| {
        let name = format!("{}.{ascii}.", s.label());
        async move {
            match tokio::time::timeout(LOOKUP_TIMEOUT, lookup.srv(&name)).await {
                Ok(a) => a,
                Err(_) => Err("the DNS lookup timed out".to_string()),
            }
        }
    }))
    .await;
    let mut out = HostDns { status: Status::Ok, checked_at: Some(now), problems: Vec::new(), unchecked: Vec::new() };
    for ((service, port), answer) in wanted.into_iter().zip(answers) {
        match compare(&ascii, service, port, &answer) {
            Outcome::Ok => {}
            Outcome::Unchecked(reason) => out.unchecked.push(Unchecked { service: service.label(), reason }),
            Outcome::Problem(p) => out.problems.push(p),
        }
    }
    out.status = if out.problems.iter().any(|p| p.severity == Severity::Warning) {
        Status::Warning
    } else if !out.unchecked.is_empty() {
        Status::Unchecked
    } else {
        Status::Ok
    };
    out
}

/// Per-server state.
#[derive(Default)]
struct State {
    /// Each domain's latest result, with the public ports it was checked against.
    results: Mutex<HashMap<String, (HostDns, PublicPorts)>>,
    lookup: Mutex<Option<Arc<dyn SrvLookup>>>,
    wake: Notify,
    /// One check at a time.
    running: tokio::sync::Mutex<()>,
}

/// Answers SRV lookups with `lookup` from now on instead of DNS (tests, or a fixed resolver).
pub fn set_lookup(srv: &Server, lookup: Arc<dyn SrvLookup>) {
    *srv.ext::<State>().lookup.lock() = Some(lookup);
}

/// Checks again soon, e.g. after `reload`.
pub fn wake(srv: &Server) {
    srv.ext::<State>().wake.notify_one();
}

/// The latest result for `domain`, for the admin snapshot.
pub fn status(srv: &Server, domain: &str) -> Value {
    let kept = srv.ext::<State>().results.lock().get(domain).cloned();
    let (r, ports) = kept.unwrap_or_else(|| (HostDns::not_yet(), srv.config().public_ports()));
    render(&r, &ports)
}

fn render(r: &HostDns, p: &PublicPorts) -> Value {
    let mut v = json!(r);
    v["ports"] = json!({ "c2s": p.c2s, "c2sTls": p.c2s_tls, "s2s": p.s2s, "s2sTls": p.s2s_tls });
    v
}

/// Checks every domain now and keeps the results.
pub async fn check_now(srv: &Arc<Server>) {
    let state = srv.ext::<State>();
    let _one = state.running.lock().await;
    let existing = state.lookup.lock().clone();
    let lookup = match existing {
        Some(l) => l,
        None => match crate::s2s::resolver() {
            Ok(r) => {
                let l: Arc<dyn SrvLookup> = Arc::new(Hickory(r));
                *state.lookup.lock() = Some(l.clone());
                l
            }
            Err(e) => {
                tracing::warn!(error = %e, "couldn't set up DNS to check the domain's SRV records");
                return;
            }
        },
    };
    let ports = srv.config().public_ports();
    let hosts = srv.hosts();
    for h in &hosts {
        let r = check_host(lookup.as_ref(), &h.domain, &ports, h.settings().federation).await;
        let before = state.results.lock().insert(h.domain.clone(), (r.clone(), ports)).map(|(b, _)| b);
        if before.as_ref().is_none_or(|b| !b.same_as(&r)) {
            log(&h.domain, before.as_ref(), &r);
        }
    }
    state.results.lock().retain(|d, _| hosts.iter().any(|h| &h.domain == d));
}

/// Says what changed: each problem with the record to create.
fn log(domain: &str, before: Option<&HostDns>, r: &HostDns) {
    for p in &r.problems {
        match p.severity {
            Severity::Warning => tracing::warn!(host = domain, record = %p.zone, "{}", p.message),
            Severity::Info => tracing::info!(host = domain, record = %p.zone, "{}", p.message),
        }
    }
    for u in &r.unchecked {
        tracing::info!(host = domain, service = u.service, reason = %u.reason, "couldn't check an SRV record; trying again later");
    }
    if r.status == Status::Ok && before.is_some_and(|b| b.status == Status::Warning) {
        tracing::info!(host = domain, "the SRV records match the public ports now");
    }
}

async fn run(srv: Weak<Server>) {
    let (mut shutdown, state) = match srv.upgrade() {
        Some(s) => (s.shutdown_signal(), s.ext::<State>()),
        None => return,
    };
    loop {
        match srv.upgrade() {
            Some(s) => check_now(&s).await,
            None => return,
        }
        tokio::select! {
            _ = tokio::time::sleep(INTERVAL) => {}
            _ = state.wake.notified() => {}
            _ = shutdown.changed() => return,
        }
    }
}

/// Runs the check in the background.
pub struct DnsCheck;

#[async_trait]
impl Module for DnsCheck {
    fn name(&self) -> &'static str {
        "dnscheck"
    }

    fn start(&self, srv: &Arc<Server>) {
        tokio::spawn(run(Arc::downgrade(srv)));
    }

    async fn on_event(&self, srv: &Arc<Server>, ev: &Event) {
        // Federation turned on or off changes which records matter.
        if let Event::SettingsChanged { .. } = ev {
            wake(srv);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::s2s::dns::Target;

    const D: &str = "chat.example.com";

    fn rec(host: &str, port: u16) -> Srv {
        Srv { priority: 0, weight: 5, target: Target { host: host.into(), port, direct_tls: false } }
    }

    fn some(rs: Vec<Srv>) -> SrvAnswer {
        Ok(Some(rs))
    }

    fn problem(o: Outcome) -> Problem {
        match o {
            Outcome::Problem(p) => p,
            other => panic!("expected a problem, got {other:?}"),
        }
    }

    #[test]
    fn standard_ports_need_no_record() {
        assert_eq!(compare(D, Service::Client, 5222, &Ok(None)), Outcome::Ok);
        assert_eq!(compare(D, Service::Server, 5269, &Ok(None)), Outcome::Ok);
        assert_eq!(compare(D, Service::Client, 5222, &some(vec![rec(D, 5222)])), Outcome::Ok);
        // Any target counts when the port is right: SRV usually names another host.
        assert_eq!(compare(D, Service::Client, 5222, &some(vec![rec("xmpp.example.com", 5222)])), Outcome::Ok);
    }

    #[test]
    fn a_non_standard_port_without_a_record_is_a_warning_with_the_record_to_add() {
        let p = problem(compare(D, Service::Client, 5322, &Ok(None)));
        assert_eq!((p.kind, p.severity, p.service), (Kind::Missing, Severity::Warning, "_xmpp-client._tcp"));
        assert_eq!(
            p.record,
            Record { name: "_xmpp-client._tcp.chat.example.com".into(), priority: 0, weight: 5, port: 5322, target: D.into() }
        );
        assert_eq!(p.zone, "_xmpp-client._tcp.chat.example.com. 3600 IN SRV 0 5 5322 chat.example.com.");
        assert!(p.message.contains("5222") && p.message.contains("5322"), "{}", p.message);
        let p = problem(compare(D, Service::Server, 5369, &some(Vec::new())));
        assert_eq!((p.kind, p.record.port), (Kind::Missing, 5369));
    }

    #[test]
    fn a_record_for_another_port_is_a_warning_even_on_the_standard_port() {
        let p = problem(compare(D, Service::Client, 5322, &some(vec![rec(D, 5222)])));
        assert_eq!((p.kind, p.severity, p.found.clone()), (Kind::WrongPort, Severity::Warning, vec![5222]));
        let p = problem(compare(D, Service::Server, 5269, &some(vec![rec(D, 5369), rec("b.example.com", 5370), rec(D, 5369)])));
        assert_eq!((p.kind, p.found), (Kind::WrongPort, vec![5369, 5370]));
        // The fix keeps the host the record names.
        let p = problem(compare(D, Service::Client, 5322, &some(vec![rec("xmpp.example.com", 5222)])));
        assert_eq!(p.zone, "_xmpp-client._tcp.chat.example.com. 3600 IN SRV 0 5 5322 xmpp.example.com.");
        // One record with the right port among others is fine.
        assert_eq!(compare(D, Service::Client, 5322, &some(vec![rec(D, 5222), rec(D, 5322)])), Outcome::Ok);
    }

    #[test]
    fn direct_tls_without_a_record_is_only_information() {
        for port in [5223, 5323] {
            let p = problem(compare(D, Service::ClientTls, port, &Ok(None)));
            assert_eq!((p.kind, p.severity, p.record.port), (Kind::Missing, Severity::Info, port));
        }
        let p = problem(compare(D, Service::ServerTls, 5371, &some(vec![rec(D, 5270)])));
        assert_eq!((p.kind, p.severity), (Kind::WrongPort, Severity::Warning));
        assert_eq!(compare(D, Service::ServerTls, 5270, &some(vec![rec(D, 5270)])), Outcome::Ok);
    }

    #[test]
    fn a_dot_target_while_listening_is_a_warning() {
        let p = problem(compare(D, Service::Server, 5269, &some(vec![rec(".", 0)])));
        assert_eq!((p.kind, p.severity, p.record.port), (Kind::NotOffered, Severity::Warning, 5269));
        // Turning direct TLS off that way is no worse than having no record.
        let p = problem(compare(D, Service::ClientTls, 5223, &some(vec![rec(".", 0)])));
        assert_eq!((p.kind, p.severity), (Kind::NotOffered, Severity::Info));
        // A "." among real records is ignored (it isn't valid there).
        assert_eq!(compare(D, Service::Client, 5222, &some(vec![rec(".", 0), rec(D, 5222)])), Outcome::Ok);
    }

    #[test]
    fn failed_lookups_are_unchecked_not_missing() {
        assert_eq!(compare(D, Service::Client, 5322, &Err("SERVFAIL".into())), Outcome::Unchecked("SERVFAIL".into()));
    }

    #[test]
    fn reported_ports_are_capped() {
        let mut many: Vec<Srv> = (0..100).map(|i| rec(D, 6000 + i)).collect();
        let p = problem(compare(D, Service::Client, 5322, &some(many.clone())));
        assert_eq!(p.found.len(), MAX_RECORDS);
        many.push(rec(D, 5322));
        assert_eq!(compare(D, Service::Client, 5322, &some(many)), Outcome::Ok);
    }

    #[test]
    fn domains_without_public_dns_are_skipped() {
        for d in ["127.0.0.1", "[::1]", "localhost", "a.localhost", "quark.test", "remote.example", "box.local", "x.home.arpa", "intranet"]
        {
            assert!(skipped(d), "{d}");
        }
        for d in ["chat.example.com", "testing.org", "example.net"] {
            assert!(!skipped(d), "{d}");
        }
    }

    /// The 5322/5323/5369 mapping from docs/config.md.
    const DOCKER: PublicPorts = PublicPorts { c2s: Some(5322), c2s_tls: Some(5323), s2s: Some(5369), s2s_tls: None };

    #[tokio::test]
    async fn a_host_without_records_on_other_ports_gets_warnings() {
        let r = check_host(&FixedAnswers(HashMap::new()), D, &DOCKER, true).await;
        assert_eq!(r.status, Status::Warning);
        let got: Vec<(&str, Severity)> = r.problems.iter().map(|p| (p.service, p.severity)).collect();
        assert_eq!(
            got,
            [("_xmpp-client._tcp", Severity::Warning), ("_xmpps-client._tcp", Severity::Info), ("_xmpp-server._tcp", Severity::Warning)]
        );
        assert!(r.checked_at.is_some());
    }

    #[tokio::test]
    async fn federation_off_skips_the_server_records() {
        let fake = FixedAnswers(HashMap::from([("_xmpp-client._tcp.chat.example.com.".to_string(), some(vec![rec(D, 5322)]))]));
        let ports = PublicPorts { c2s_tls: None, ..DOCKER };
        let r = check_host(&fake, D, &ports, false).await;
        assert_eq!((r.status, r.problems.len(), r.unchecked.len()), (Status::Ok, 0, 0));
        assert_eq!(check_host(&fake, D, &ports, true).await.status, Status::Warning);
    }

    #[tokio::test]
    async fn dns_failures_leave_the_host_unchecked() {
        let fail = FixedAnswers(HashMap::from([("_xmpp-client._tcp.chat.example.com.".to_string(), Err("SERVFAIL".to_string()))]));
        let ports = PublicPorts { c2s: Some(5322), ..Default::default() };
        let r = check_host(&fail, D, &ports, true).await;
        assert_eq!((r.status, r.problems.len()), (Status::Unchecked, 0));
        assert_eq!(r.unchecked, [Unchecked { service: "_xmpp-client._tcp", reason: "SERVFAIL".into() }]);
        // A real problem elsewhere still makes it a warning.
        let r = check_host(&fail, D, &PublicPorts { s2s: Some(5369), ..ports }, true).await;
        assert_eq!((r.status, r.unchecked.len(), r.problems.len()), (Status::Warning, 1, 1));
    }

    #[tokio::test]
    async fn skipped_hosts_ask_nothing() {
        struct Panics;
        #[async_trait]
        impl SrvLookup for Panics {
            async fn srv(&self, name: &str) -> SrvAnswer {
                panic!("looked up {name}")
            }
        }
        assert_eq!(check_host(&Panics, "quark.test", &DOCKER, true).await.status, Status::Skipped);
        assert_eq!(check_host(&Panics, "192.0.2.1", &DOCKER, true).await.status, Status::Skipped);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_lookups_time_out() {
        struct Hangs;
        #[async_trait]
        impl SrvLookup for Hangs {
            async fn srv(&self, _: &str) -> SrvAnswer {
                std::future::pending().await
            }
        }
        let r = check_host(&Hangs, D, &PublicPorts { c2s: Some(5322), ..Default::default() }, true).await;
        assert_eq!((r.status, r.unchecked.len()), (Status::Unchecked, 1));
    }

    #[test]
    fn the_snapshot_shows_status_problems_and_ports() {
        let v = render(&HostDns::not_yet(), &DOCKER);
        assert_eq!(
            v,
            json!({ "status": "unchecked", "checkedAt": null, "problems": [], "unchecked": [],
            "ports": { "c2s": 5322, "c2sTls": 5323, "s2s": 5369, "s2sTls": null } })
        );
        let p = problem(compare(D, Service::Client, 5322, &Ok(None)));
        let r = HostDns { status: Status::Warning, checked_at: Some(1), problems: vec![p], unchecked: Vec::new() };
        let v = render(&r, &DOCKER);
        assert_eq!(v["problems"][0]["kind"], "missing");
        assert_eq!(v["problems"][0]["severity"], "warning");
        assert_eq!(
            v["problems"][0]["record"],
            json!({ "name": "_xmpp-client._tcp.chat.example.com", "priority": 0, "weight": 5, "port": 5322, "target": D })
        );
    }

    #[test]
    fn only_changes_are_logged() {
        let a = HostDns { status: Status::Ok, checked_at: Some(1), problems: Vec::new(), unchecked: Vec::new() };
        let b = HostDns { checked_at: Some(2), ..a.clone() };
        assert!(a.same_as(&b), "a later check with the same result");
        let p = problem(compare(D, Service::Client, 5322, &Ok(None)));
        assert!(!a.same_as(&HostDns { status: Status::Warning, problems: vec![p], ..b.clone() }));
        let failed = |service, reason: &str| HostDns {
            status: Status::Unchecked,
            unchecked: vec![Unchecked { service, reason: reason.into() }],
            ..b.clone()
        };
        assert!(failed("_xmpp-client._tcp", "SERVFAIL").same_as(&failed("_xmpp-client._tcp", "timed out")));
        assert!(!failed("_xmpp-client._tcp", "SERVFAIL").same_as(&failed("_xmpp-server._tcp", "SERVFAIL")));
    }
}
