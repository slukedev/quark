//! Client connections: listeners and stream negotiation (RFC 6120): STARTTLS, SASL or SASL2
//! (XEP-0388) with Bind2 (XEP-0386) and FAST (XEP-0484), resource binding, and resuming a
//! session (XEP-0198). Once bound, the session actor in [`session`] takes over.

pub mod fast;
pub mod session;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use parking_lot::Mutex;
use quark_core::xml::StreamEvent;
use quark_core::{ns, Element, Jid};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::sasl::{self, Failure, Sasl, Step};
use crate::server::{Host, Server};
use crate::sessions::SessionInfo;
use crate::transport::{StreamError, TcpTransport, Transport};

pub use fast::FastTokens;

/// One failure counter: failures in the current window, and when it began.
type Count = (u32, std::time::Instant);

/// Failed sign-ins per address, so password guessing gets slow.
pub struct AuthLimiter {
    /// Failures per address (an IPv6 /64 counts as one, or rotating addresses would dodge the
    /// limit). Fixed capacity: the addresses that failed longest ago are forgotten first.
    map: Mutex<lru::LruCache<IpAddr, Count>>,
    /// Failures per address and username, from `limits.trusted_networks`; the username is kept
    /// as a hash so a key stays small. A map of its own, shared by all trusted networks: failing
    /// with many names there can make other per-name counts be forgotten, but never a count per
    /// address.
    per_user: Mutex<lru::LruCache<(IpAddr, u64), Count>>,
    /// Keys the username hash, so nobody can pick names that collide.
    names: std::collections::hash_map::RandomState,
}

impl Default for AuthLimiter {
    fn default() -> Self {
        AuthLimiter {
            map: Mutex::new(lru::LruCache::new(Self::CAPACITY)),
            per_user: Mutex::new(lru::LruCache::new(Self::PER_USER_CAPACITY)),
            names: Default::default(),
        }
    }
}

impl AuthLimiter {
    const WINDOW: Duration = Duration::from_secs(60);
    const CAPACITY: std::num::NonZeroUsize = std::num::NonZeroUsize::new(65_536).expect("a non-zero capacity");
    /// Trusted networks are a handful of gateways (a VPN, an office NAT, a web client's proxy),
    /// so far fewer names fail from them within a minute than addresses fail from the whole
    /// internet. 16,384 entries are about 1 MB, and to make one name's count forgotten, a
    /// caller has to fail 16,384 times with other names first: over 3,000 streams at
    /// MAX_AUTH_TRIES each, for 5 more guesses.
    const PER_USER_CAPACITY: std::num::NonZeroUsize = std::num::NonZeroUsize::new(16_384).expect("a non-zero capacity");

    fn user_key(&self, ip: IpAddr, user: &str) -> (IpAddr, u64) {
        use std::hash::BuildHasher;
        (crate::s2s::ip_key(ip), self.names.hash_one(user))
    }

    fn over(c: Option<&Count>, limit: u32) -> bool {
        c.is_some_and(|(n, t)| *n >= limit && t.elapsed() < Self::WINDOW)
    }

    fn bump(c: &mut Count) {
        if c.1.elapsed() >= Self::WINDOW {
            *c = (0, std::time::Instant::now());
        }
        c.0 += 1;
    }

    /// Whether sign-ins from `ip` (as `user`, when counted per username) must wait.
    pub fn blocked(&self, ip: Option<IpAddr>, user: Option<&str>, limit: u32) -> bool {
        let Some(ip) = ip else { return false };
        match user {
            Some(u) => Self::over(self.per_user.lock().peek(&self.user_key(ip, u)), limit),
            None => Self::over(self.map.lock().peek(&crate::s2s::ip_key(ip)), limit),
        }
    }

    pub fn failed(&self, ip: Option<IpAddr>, user: Option<&str>) {
        let Some(ip) = ip else { return };
        let now = || (0, std::time::Instant::now());
        match user {
            Some(u) => {
                let key = self.user_key(ip, u);
                Self::bump(self.per_user.lock().get_or_insert_mut(key, now));
            }
            None => Self::bump(self.map.lock().get_or_insert_mut(crate::s2s::ip_key(ip), now)),
        }
    }
}

/// Client connections that haven't signed in yet, over every transport (TCP, WebSocket, BOSH).
/// Each one costs a task, buffers and a TLS session for up to `auth_timeout_secs` without anyone
/// having proved who they are, so there are only so many at once: in all, and per address (an
/// IPv6 /64 counts as one, since one host usually has a whole /64 to pick from).
#[derive(Default)]
pub struct PreAuth {
    state: Mutex<PreAuthState>,
}

#[derive(Default)]
struct PreAuthState {
    total: usize,
    per_ip: HashMap<IpAddr, usize>,
}

/// Which [`PreAuth`] limit refused a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreAuthLimit {
    /// `limits.max_unauthenticated`.
    Total(usize),
    /// `limits.max_unauthenticated_per_ip`.
    PerAddress(usize),
}

impl PreAuth {
    /// A place for one more connection from `ip` (None: unknown or exempt, counted in the total
    /// only), or the limit that is reached. Limits are read each time, so a reload applies.
    pub fn begin(self: &Arc<Self>, ip: Option<IpAddr>, total: usize, per_ip: usize) -> Result<PreAuthSlot, PreAuthLimit> {
        let key = ip.map(crate::s2s::ip_key);
        let mut st = self.state.lock();
        if st.total >= total {
            return Err(PreAuthLimit::Total(total));
        }
        if let Some(k) = key {
            let n = st.per_ip.entry(k).or_insert(0);
            if *n >= per_ip {
                return Err(PreAuthLimit::PerAddress(per_ip));
            }
            *n += 1;
        }
        st.total += 1;
        Ok(PreAuthSlot { owner: self.clone(), key })
    }

    /// Connections signing in right now.
    pub fn count(&self) -> usize {
        self.state.lock().total
    }
}

/// One connection's place in [`PreAuth`], given back when it's dropped: once the connection has
/// signed in (bound or resumed) or ends.
pub struct PreAuthSlot {
    owner: Arc<PreAuth>,
    key: Option<IpAddr>,
}

impl Drop for PreAuthSlot {
    fn drop(&mut self) {
        let mut st = self.owner.state.lock();
        st.total = st.total.saturating_sub(1);
        if let Some(k) = self.key {
            if let Some(n) = st.per_ip.get_mut(&k) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    st.per_ip.remove(&k);
                }
            }
        }
    }
}

impl Server {
    /// A place for a new client connection from `ip` that hasn't signed in yet (see [`PreAuth`]).
    /// Connections from `limits.trusted_networks` count toward the total only: everyone there
    /// shares the address, so a cap per address would be a cap on all of them at once.
    pub fn begin_preauth(&self, ip: Option<IpAddr>) -> Option<PreAuthSlot> {
        let cfg = self.config();
        let l = &cfg.limits;
        let counted = ip.filter(|_| !l.trusted(ip));
        match self.preauth.begin(counted, l.max_unauthenticated, l.max_unauthenticated_per_ip) {
            Ok(slot) => Some(slot),
            Err(limit) => {
                // The connection is closed without a word (nothing has been read yet), so this
                // is the only trace of why.
                let (key, n) = match limit {
                    PreAuthLimit::Total(n) => ("limits.max_unauthenticated", n),
                    PreAuthLimit::PerAddress(n) => ("limits.max_unauthenticated_per_ip", n),
                };
                tracing::debug!(peer = ?ip, limit = key, n, "refused a client: that many connections are signing in already");
                None
            }
        }
    }
}

/// Accepts client connections. `direct_tls`: TLS from the first byte (XEP-0368).
pub async fn accept_loop(srv: Arc<Server>, listener: TcpListener, direct_tls: bool) -> std::io::Result<()> {
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(%addr, direct_tls, "listening for clients");
    }
    let starttls = srv.certs.server_config(&[]);
    let direct = srv.certs.server_config(&[b"xmpp-client"]);
    let mut shutdown = srv.shutdown_signal();
    loop {
        let (tcp, addr) = tokio::select! {
            r = listener.accept() => match r {
                Ok(x) => x,
                Err(e) => {
                    // Out of file descriptors and the like: back off instead of spinning.
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            },
            _ = shutdown.changed() => return Ok(()),
        };
        let tls = if direct_tls { direct.clone() } else { starttls.clone() };
        if crate::proxy::from_proxy(&srv.config().listen.proxy_protocol, addr) {
            let Some(waiting) = crate::proxy::pending() else { continue };
            let srv = srv.clone();
            tokio::spawn(async move {
                let mut tcp = tcp;
                let Some(client) = crate::proxy::client_addr(&mut tcp, addr).await else { return };
                drop(waiting);
                accept_one(&srv, tcp, client, direct_tls, tls);
            });
        } else {
            accept_one(&srv, tcp, addr, direct_tls, tls);
        }
    }
}

/// Starts a client connection from `addr` (the client's address, after any PROXY header).
fn accept_one(srv: &Arc<Server>, tcp: TcpStream, addr: SocketAddr, direct_tls: bool, tls: Arc<rustls::ServerConfig>) {
    // Held from before the TLS handshake until the client has signed in.
    let Some(slot) = srv.begin_preauth(Some(addr.ip())) else { return };
    let srv = srv.clone();
    tokio::spawn(async move {
        let cfg = srv.config();
        let max = cfg.limits.c2s_stanza_bytes;
        let t: Box<dyn Transport> = if direct_tls {
            let accept = tokio_rustls::TlsAcceptor::from(tls).accept(tcp);
            match tokio::time::timeout(Duration::from_secs(15), accept).await {
                Ok(Ok(stream)) => Box::new(TcpTransport::tls(stream, ns::CLIENT, max, srv.certs.clone()).with_peer(addr.ip())),
                _ => return,
            }
        } else {
            Box::new(TcpTransport::plain(tcp, ns::CLIENT, max, srv.certs.clone(), tls).with_peer(addr.ip()))
        };
        serve_counted(srv, t, Some(slot)).await;
    });
}

/// Runs a client connection from the first byte to the end of its session. The transport holds
/// its own place among the connections signing in (see [`PreAuth`]).
pub async fn serve(srv: Arc<Server>, t: Box<dyn Transport>) {
    serve_counted(srv, t, None).await;
}

/// [`serve`], giving `slot` back once the client has signed in or the connection ends.
async fn serve_counted(srv: Arc<Server>, mut t: Box<dyn Transport>, slot: Option<PreAuthSlot>) {
    srv.stats.c2s_connections.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(srv.config().limits.auth_timeout_secs);
    let mut n = Negotiation::new(srv.clone());
    let mut rejoined = false;
    let b = loop {
        let outcome = match tokio::time::timeout_at(deadline, n.run(t.as_mut())).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => return t.close(e.as_ref()).await,
            Err(_) => return t.close(Some(&StreamError::new("connection-timeout"))).await,
        };
        match outcome {
            Outcome::Bound(b) => break b,
            Outcome::Resume { handle, h, wrap } => match hand_over(&srv, t, &handle, h, wrap).await {
                // The session ended before it could take the connection over: the client is
                // told, and may bind on this stream instead (XEP-0198 §5).
                Some(back) => {
                    t = back;
                    n.resume_lost();
                    // Once: more resumes on this stream don't keep it signing in for ever.
                    if !rejoined {
                        rejoined = true;
                        deadline = deadline.max(tokio::time::Instant::now() + REJOIN_GRACE);
                    }
                }
                None => return,
            },
        }
    };
    drop(slot);
    let info = SessionInfo {
        ip: t.peer(),
        secure: t.secure(),
        since: quark_core::time::now_ms(),
        transport: t.kind(),
        client: b.client,
        bind2: b.bind2,
        device: b.device,
    };
    let (reader, writer) = t.split();
    let handle = session::spawn(session::Start {
        srv: srv.clone(),
        host: b.host,
        jid: b.jid,
        info,
        writer,
        reader,
        prelude: b.prelude,
        carbons: b.carbons,
        inactive: b.inactive,
        sm: b.sm,
    });
    // An admin may have turned the account off or deleted it while this connection was signing
    // in; that sign-out only reached sessions already registered.
    let (user, domain) = (handle.jid.node().unwrap_or_default(), handle.jid.domain());
    match srv.accounts.info(domain, user).await {
        Ok(Some(i)) if i.enabled => {}
        Ok(_) => handle.close("not-authorized", Some("This account was turned off.".into())),
        Err(e) => tracing::warn!(error = %e, "couldn't recheck an account after sign-in"),
    }
}

/// Gives the connection to the session a `<resume/>` named. None once the session has it (or
/// refused it and closed it); the connection back, untouched, when the session ended or had no
/// stream management by the time the request reached it.
async fn hand_over(
    srv: &Arc<Server>,
    t: Box<dyn Transport>,
    handle: &crate::sessions::SessionHandle,
    h: u32,
    wrap: Option<Element>,
) -> Option<Box<dyn Transport>> {
    let about = About::of(t.as_ref());
    let (reader, writer) = t.split();
    let (in_tx, in_rx) = mpsc::channel(32);
    let (handover, done) = session::Handover::new(writer);
    // A request the session never takes (it has ended) gives the writer back as it's dropped.
    handle.post(session::SessionMsg::Resume(Box::new(session::ResumeRequest { handover, inbound: in_rx, h, wrap })));
    // A stuck session doesn't keep the connection (and its place among those signing in): past
    // the limit it's taken back as if the session were gone, if the session hasn't taken it.
    match done.wait(HANDOVER_TIMEOUT).await {
        session::Waited::Answered(session::ResumeReply::Resumed) => {
            let rate = srv.config().limits.c2s_bytes_per_sec;
            tokio::spawn(session::read_loop(reader, in_tx, rate));
            None
        }
        session::Waited::Answered(session::ResumeReply::Gone(writer)) => Some(Box::new(Rejoined { reader, writer, about })),
        session::Waited::TimedOut(writer) => {
            // The client is told the session is gone and binds anew, so the stuck one ends
            // (once it gets to it), handing its messages on, rather than linger under its id.
            tracing::debug!(jid = %handle.jid, "a session didn't take a resumed connection over in time");
            handle.close("undefined-condition", Some("The session didn't answer a resume in time.".into()));
            Some(Box::new(Rejoined { reader, writer, about }))
        }
        session::Waited::Answered(session::ResumeReply::Refused) | session::Waited::Unanswered => None,
    }
}

/// How long a session has to take a resumed connection over (see [`hand_over`]).
const HANDOVER_TIMEOUT: Duration = Duration::from_secs(5);
/// What's left of negotiation after a resume first lost its session gets at least this long,
/// however long the handover took, so the client hears `<failed/>` rather than
/// `connection-timeout`.
const REJOIN_GRACE: Duration = Duration::from_secs(15);

/// What a connection was, kept across a split for [`Rejoined`].
struct About {
    secure: bool,
    peer: Option<IpAddr>,
    kind: &'static str,
    bindings: sasl::ChannelBindings,
    sni: Option<String>,
}

/// A connection put back together after a resume lost its session (see [`hand_over`]). The
/// client has signed in, so only what's left of negotiation (binding, another resume) runs on
/// it: no stream restart and no STARTTLS.
struct Rejoined {
    reader: Box<dyn crate::transport::StanzaReader>,
    writer: Box<dyn crate::transport::StanzaWriter>,
    about: About,
}

impl About {
    fn of(t: &dyn Transport) -> About {
        About { secure: t.secure(), peer: t.peer(), kind: t.kind(), bindings: t.bindings().clone(), sni: t.sni().map(str::to_string) }
    }
}

#[async_trait::async_trait]
impl Transport for Rejoined {
    async fn read(&mut self) -> Result<Option<StreamEvent>, quark_core::xml::XmlError> {
        self.reader.read().await
    }
    async fn send(&mut self, el: &Element) -> std::io::Result<()> {
        self.writer.write(el).await?;
        self.writer.flush().await
    }
    async fn open(&mut self, _from: &str, _id: &str, _to: Option<&str>) -> std::io::Result<()> {
        Err(std::io::Error::other("this stream is already open"))
    }
    async fn close(&mut self, err: Option<&StreamError>) {
        self.writer.close(err).await;
    }
    fn restart(&mut self) {}
    fn secure(&self) -> bool {
        self.about.secure
    }
    fn can_starttls(&self) -> bool {
        false
    }
    async fn starttls(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("TLS is already set up"))
    }
    fn bindings(&self) -> &sasl::ChannelBindings {
        &self.about.bindings
    }
    fn sni(&self) -> Option<&str> {
        self.about.sni.as_deref()
    }
    fn peer(&self) -> Option<IpAddr> {
        self.about.peer
    }
    fn kind(&self) -> &'static str {
        self.about.kind
    }
    fn split(self: Box<Self>) -> (Box<dyn crate::transport::StanzaReader>, Box<dyn crate::transport::StanzaWriter>) {
        (self.reader, self.writer)
    }
}

struct Bound {
    host: Arc<Host>,
    jid: Jid,
    client: Option<String>,
    prelude: Vec<Element>,
    carbons: bool,
    inactive: bool,
    sm: Option<bool>,
    bind2: bool,
    /// The SASL2 user-agent id, with Bind2.
    device: Option<String>,
}

enum Outcome {
    Bound(Bound),
    Resume { handle: Arc<crate::sessions::SessionHandle>, h: u32, wrap: Option<Element> },
}

/// Options a SASL2 client asked for inline.
#[derive(Default)]
struct Inline {
    agent_id: Option<String>,
    software: Option<String>,
    bind: Option<Element>,
    resume: Option<Element>,
    /// The FAST mechanism of a `<request-token/>`, checked before authenticating.
    request_token: Option<String>,
    /// Whether a `<fast/>` element says the client signs in with a token.
    fast: bool,
    fast_invalidate: bool,
}

struct Negotiation {
    srv: Arc<Server>,
    host: Option<Arc<Host>>,
    user: Option<String>,
    sasl: Option<Sasl>,
    /// Whether the current exchange is SASL2, and what it asked for inline.
    sasl2: Option<Inline>,
    mechanism: Option<String>,
    plus_offered: bool,
    /// Software name from SASL2's user-agent, kept for the session.
    client: Option<String>,
    /// Whether we've sent a stream header on this connection.
    header_sent: bool,
    /// Failed sign-in attempts on this stream.
    failures: u32,
    /// The username of the sign-in in progress, from `limits.trusted_networks`, where failures
    /// count per username.
    attempt_user: Option<String>,
    /// SASL2 with an inline `<resume/>` handed over to a session: the `<success/>` without its
    /// authorization identifier and the rest of the request, should that session be gone.
    resuming: Option<(Element, Inline)>,
    /// A resume that lost its session waits to be answered.
    resume_lost: bool,
    /// In-band registration state (an invite token sent with `<preauth/>`).
    register: crate::modules::register::PreauthState,
}

type NegResult<T> = Result<T, Option<StreamError>>;

/// Failed SASL attempts allowed on one stream.
const MAX_AUTH_TRIES: u32 = 5;

fn sasl_el(name: &str, b: Option<&[u8]>) -> Element {
    let e = Element::new(name, ns::SASL);
    match b {
        Some([]) => e.text("="),
        Some(d) => e.text(B64.encode(d)),
        None => e,
    }
}

fn failure_el(ns_: &str, f: Failure, text: Option<&str>) -> Element {
    let mut e = Element::new("failure", ns_).child(Element::new(f.as_str(), ns::SASL));
    if let Some(t) = text {
        e.append(Element::new("text", ns_).text(t));
    }
    e
}

/// FAST mechanisms offered on this connection: those binding to the TLS session only when it
/// has that binding (`tls-exporter` needs TLS 1.3).
fn fast_mechanisms(t: &dyn Transport) -> Vec<&'static str> {
    let cb = t.bindings();
    sasl::FAST_MECHANISMS
        .into_iter()
        .filter(|m| match *m {
            "HT-SHA-256-EXPR" => cb.exporter.is_some(),
            "HT-SHA-256-ENDP" => cb.server_end_point.is_some(),
            _ => true,
        })
        .collect()
}

/// The features of a stream that is bound already (after a SASL2 sign-in with Bind2, or a
/// resume): what the modules offer (CSI, roster versioning, pre-approval), without bind,
/// session or stream management, which are done (XEP-0388 §2.6.1, XEP-0386 §3).
pub(crate) fn bound_features(srv: &Server, host: &Host) -> Element {
    Element::new("features", ns::STREAM).children_from(module_features(srv, host))
}

/// The stream features the modules offer once a client has signed in.
fn module_features<'a>(srv: &'a Server, host: &'a Host) -> impl Iterator<Item = Element> + 'a {
    srv.modules.iter().flat_map(move |m| m.stream_features(host))
}

fn decode_b64(text: &str) -> Option<Vec<u8>> {
    let t = text.trim();
    if t.is_empty() || t == "=" {
        return Some(Vec::new());
    }
    B64.decode(t).ok()
}

impl Negotiation {
    fn new(srv: Arc<Server>) -> Self {
        Negotiation {
            srv,
            host: None,
            user: None,
            sasl: None,
            sasl2: None,
            mechanism: None,
            plus_offered: false,
            client: None,
            header_sent: false,
            failures: 0,
            attempt_user: None,
            resuming: None,
            resume_lost: false,
            register: Default::default(),
        }
    }

    /// The session a resume was handed to was gone by the time it got there: answer the resume
    /// as if it had never been found when negotiation goes on.
    fn resume_lost(&mut self) {
        self.resume_lost = true;
    }

    /// Answers a resume that lost its session (XEP-0198 §5: `<item-not-found/>`, after which
    /// the client may bind). Inline in SASL2, the rest of the request (Bind2) goes ahead.
    async fn answer_lost_resume(&mut self, t: &mut dyn Transport) -> NegResult<Option<Outcome>> {
        let failed = Element::new("failed", ns::SM).child(Element::new("item-not-found", ns::STANZAS));
        let Some((mut success, inline)) = self.resuming.take() else {
            t.send(&failed).await.map_err(|_| None)?;
            return Ok(None);
        };
        success.append(failed);
        let (host, user) = (self.host()?, self.user.clone().ok_or(None)?);
        self.sasl2_bind(t, &host, &user, success, inline).await
    }

    async fn run(&mut self, t: &mut dyn Transport) -> NegResult<Outcome> {
        use quark_core::xml::XmlError;
        if std::mem::take(&mut self.resume_lost) {
            if let Some(o) = self.answer_lost_resume(t).await? {
                return Ok(o);
            }
        }
        loop {
            let err = match t.read().await {
                Ok(Some(ev)) => match self.event(t, ev).await {
                    Ok(Some(o)) => return Ok(o),
                    Ok(None) => continue,
                    Err(e) => e,
                },
                Ok(None) | Err(XmlError::Io(_)) => None,
                Err(XmlError::TooBig | XmlError::TooDeep) => Some(StreamError::new("policy-violation")),
                Err(XmlError::Restricted) => Some(StreamError::new("restricted-xml")),
                Err(XmlError::InvalidNamespace) => Some(StreamError::new("invalid-namespace")),
                Err(XmlError::Malformed(_)) => Some(StreamError::new("not-well-formed")),
                Err(XmlError::Encoding) => Some(StreamError::new("unsupported-encoding")),
            };
            // A stream error goes inside a stream: send our header first if we haven't yet
            // (RFC 6120 §4.9.1.2).
            if err.is_some() && !self.header_sent {
                let from = self.srv.hosts().first().map(|h| h.domain.clone()).unwrap_or_default();
                let _ = t.open(&from, &quark_core::new_id(), None).await;
            }
            return Err(err);
        }
    }

    async fn event(&mut self, t: &mut dyn Transport, ev: StreamEvent) -> NegResult<Option<Outcome>> {
        let el = match ev {
            StreamEvent::Open { attrs, default_ns } => {
                self.open(t, &attrs, &default_ns).await?;
                return Ok(None);
            }
            StreamEvent::Close => return Err(None),
            StreamEvent::Stanza(el) => el,
        };
        if self.host.is_none() {
            return Err(Some(StreamError::new("invalid-xml")));
        }
        self.element(t, el).await
    }

    fn host(&self) -> NegResult<Arc<Host>> {
        self.host.clone().ok_or(Some(StreamError::new("invalid-xml")))
    }

    async fn open(&mut self, t: &mut dyn Transport, attrs: &[(String, String)], default_ns: &str) -> NegResult<()> {
        let id = quark_core::new_id();
        // Domains are prepared like any JID's (case, trailing dot, IDNA): RFC 7622 §3.2.
        let to = StreamEvent::open_attr(attrs, "to")
            .map(|t| Jid::domain_jid(t).map_or_else(|_| t.to_ascii_lowercase(), |j| j.domain().to_string()));
        let fallback = self.srv.hosts().first().map(|h| h.domain.clone()).unwrap_or_default();
        // Never echo a domain we don't serve: before a host-unknown error, `from` must be one of
        // ours or empty (RFC 6120 §4.9.1.3).
        let from = to.clone().filter(|d| self.srv.host(d).is_some()).unwrap_or_else(|| fallback.clone());
        // Our header goes `to` the client's bare JID when it named one (RFC 6120 §4.7.2), and
        // before any error (§4.9.1.2).
        let client = StreamEvent::open_attr(attrs, "from").and_then(|f| Jid::parse(f).ok()).filter(|j| j.node().is_some());
        let client = client.map(|j| j.to_bare().to_string());
        // No version means a pre-1.0 stream, answered without one (RFC 6120 §4.7.5), then
        // refused below.
        let _ = match StreamEvent::open_attr(attrs, "version") {
            Some(_) => t.open(&from, &id, client.as_deref()).await,
            None => t.open_unversioned(&from, &id, client.as_deref()).await,
        };
        self.header_sent = true;
        // Prefixed headers may leave the default namespace undeclared (RFC 6120 §4.8.2).
        if !matches!(default_ns, ns::CLIENT | "" | ns::STREAM) && t.kind() == "tcp" {
            return Err(Some(StreamError::new("invalid-namespace")));
        }
        let Some(to) = to else { return Err(Some(StreamError::new("host-unknown"))) };
        let Some(host) = self.srv.host(&to) else {
            return Err(Some(StreamError::with_text("host-unknown", format!("This server doesn't serve {to}."))));
        };
        if StreamEvent::open_attr(attrs, "version").is_none_or(|v| !v.starts_with("1.")) {
            return Err(Some(StreamError::new("unsupported-version")));
        }
        if self.host.as_ref().is_some_and(|h| h.domain != host.domain) {
            return Err(Some(StreamError::new("host-unknown")));
        }
        // Web transports can't upgrade: refuse plain ones up front instead of offering sign-in.
        if !t.secure() && !t.can_starttls() && self.srv.config().tls.require_c2s {
            return Err(Some(StreamError::with_text(
                "policy-violation",
                "This server only accepts encrypted connections: use https:// or wss://. Behind a TLS proxy, the proxy must set X-Forwarded-Proto and its address must be in http.trusted_proxies.",
            )));
        }
        self.host = Some(host.clone());
        let features = self.features(t, &host);
        t.send(&features).await.map_err(|_| None)
    }

    fn features(&mut self, t: &dyn Transport, host: &Arc<Host>) -> Element {
        let cfg = self.srv.config();
        let mut f = Element::new("features", ns::STREAM);
        if t.can_starttls() {
            let mut s = Element::new("starttls", ns::TLS);
            if cfg.tls.require_c2s {
                s.append(Element::new("required", ns::TLS));
                f.append(s);
                return f;
            }
            f.append(s);
        }
        if self.user.is_none() {
            let mechs = sasl::mechanisms(t.bindings(), t.secure());
            self.plus_offered = mechs.iter().any(|m| m.ends_with("-PLUS"));
            f.append(
                Element::new("mechanisms", ns::SASL).children_from(mechs.iter().map(|m| Element::new("mechanism", ns::SASL).text(*m))),
            );
            // XEP-0440: the binding types -PLUS can use, so only when one is offered (on TLS 1.2
            // there's none, and Monal takes types without -PLUS for a man in the middle).
            let kinds = if self.plus_offered { t.bindings().kinds() } else { Vec::new() };
            if !kinds.is_empty() {
                f.append(
                    Element::new("sasl-channel-binding", ns::CHANNEL_BINDING)
                        .children_from(kinds.iter().map(|k| Element::new("channel-binding", ns::CHANNEL_BINDING).attr_set("type", *k))),
                );
            }
            let fast = Element::new("fast", ns::FAST)
                .children_from(fast_mechanisms(t).into_iter().map(|m| Element::new("mechanism", ns::FAST).text(m)));
            let bind_inline = Element::new("inline", ns::BIND2)
                .children_from([ns::CARBONS, ns::CSI, ns::SM].map(|v| Element::new("feature", ns::BIND2).attr_set("var", v)));
            f.append(
                Element::new("authentication", ns::SASL2)
                    .children_from(mechs.iter().map(|m| Element::new("mechanism", ns::SASL2).text(*m)))
                    .child(
                        Element::new("inline", ns::SASL2)
                            .child(Element::new("bind", ns::BIND2).child(bind_inline))
                            .child(Element::new("sm", ns::SM))
                            .child(fast),
                    ),
            );
            for e in crate::modules::register::preauth_features(&self.srv, host, t.secure()) {
                f.append(e);
            }
        } else {
            f.append(Element::new("bind", ns::BIND));
            f.append(Element::new("session", ns::SESSION).child(Element::new("optional", ns::SESSION)));
            f.append(Element::new("sm", ns::SM));
            for e in module_features(&self.srv, host) {
                f.append(e);
            }
        }
        f
    }

    /// One top-level element during negotiation. Some(outcome) when the session can start.
    async fn element(&mut self, t: &mut dyn Transport, el: Element) -> NegResult<Option<Outcome>> {
        let host = self.host()?;
        let cfg = self.srv.config();
        match (el.ns(), el.name()) {
            (ns::TLS, "starttls") => {
                if !t.can_starttls() {
                    return Err(Some(StreamError::new("policy-violation")));
                }
                t.send(&Element::new("proceed", ns::TLS)).await.map_err(|_| None)?;
                if t.starttls().await.is_err() {
                    return Err(None);
                }
                Ok(None)
            }
            // A stanza before negotiation is done ends the stream with not-authorized
            // (RFC 6120 §4.3.5), TLS or not.
            (ns::CLIENT, "message" | "presence" | "iq") if !t.secure() && cfg.tls.require_c2s => {
                Err(Some(StreamError::with_text("not-authorized", "Use TLS first (STARTTLS).")))
            }
            _ if !t.secure() && cfg.tls.require_c2s && el.ns() != ns::TLS => Err(Some(StreamError::with_text(
                "policy-violation",
                if t.can_starttls() { "Use TLS first (STARTTLS)." } else { "This server only accepts encrypted connections." },
            ))),
            (ns::SASL, "auth") if self.user.is_none() => {
                self.sasl2 = None;
                let mech = el.attr("mechanism").unwrap_or_default().to_string();
                // No text at all means no initial response; "=" means an empty one.
                let text = el.text_content();
                let initial = if text.trim().is_empty() {
                    None
                } else {
                    let Some(d) = decode_b64(&text) else {
                        t.send(&failure_el(ns::SASL, Failure::IncorrectEncoding, None)).await.map_err(|_| None)?;
                        return Ok(None);
                    };
                    Some(d)
                };
                self.start_sasl(t, &host, &mech, initial.as_deref()).await
            }
            (ns::SASL2, "authenticate") if self.user.is_none() => {
                let mech = el.attr("mechanism").unwrap_or_default().to_string();
                let initial = match el.get_child("initial-response", ns::SASL2) {
                    Some(r) => match decode_b64(&r.text_content()) {
                        Some(d) => Some(d),
                        None => {
                            t.send(&failure_el(ns::SASL2, Failure::IncorrectEncoding, None)).await.map_err(|_| None)?;
                            return Ok(None);
                        }
                    },
                    None => None,
                };
                let ua = el.get_child("user-agent", ns::SASL2);
                let agent_id = ua.and_then(|u| u.attr("id")).filter(|id| id.len() <= 256).map(str::to_string);
                let fast = el.get_child("fast", ns::FAST);
                let request = el.get_child("request-token", ns::FAST);
                // A token request is checked before authenticating (XEP-0484 §3.2, §4.1): it
                // needs the device's id, and one of the mechanisms we offered.
                if let Some(r) = request {
                    let refusal = match r.attr("mechanism") {
                        _ if agent_id.is_none() => Some((Failure::MalformedRequest, "A FAST token needs a <user-agent/> with an id.")),
                        Some(m) if fast_mechanisms(t).contains(&m) => None,
                        _ => Some((Failure::InvalidMechanism, "That FAST mechanism isn't offered here.")),
                    };
                    if let Some((f, text)) = refusal {
                        self.sasl = None;
                        self.sasl2 = None;
                        t.send(&failure_el(ns::SASL2, f, Some(text))).await.map_err(|_| None)?;
                        return Ok(None);
                    }
                }
                self.sasl2 = Some(Inline {
                    agent_id,
                    software: ua.and_then(|u| u.child_text("software", ns::SASL2)),
                    bind: el.get_child("bind", ns::BIND2).cloned(),
                    resume: el.get_child("resume", ns::SM).cloned(),
                    request_token: request.and_then(|r| r.attr("mechanism")).map(str::to_string),
                    fast: fast.is_some(),
                    fast_invalidate: fast.is_some_and(|f| matches!(f.attr("invalidate"), Some("true" | "1"))),
                });
                self.client = self.sasl2.as_ref().and_then(|i| i.software.clone());
                self.start_sasl(t, &host, &mech, initial.as_deref()).await
            }
            (ns::SASL, "response") | (ns::SASL2, "response") if self.sasl.is_some() => {
                let ns_ = el.ns().to_string();
                let Some(data) = decode_b64(&el.text_content()) else {
                    self.sasl = None;
                    t.send(&failure_el(&ns_, Failure::IncorrectEncoding, None)).await.map_err(|_| None)?;
                    return Ok(None);
                };
                let mut s = self.sasl.take().ok_or(None)?;
                // An initial response after an empty challenge: only now is the username known.
                if let Some(mech) = s.awaiting_initial() {
                    let mech = mech.to_string();
                    if self.refuse_if_limited(t, &host, &mech, Some(&data)).await? {
                        return Ok(None);
                    }
                }
                let tokens = self.srv.fast_tokens.clone();
                let ctx = sasl::Context {
                    host: &host.domain,
                    accounts: &self.srv.accounts,
                    cb: t.bindings(),
                    secure: t.secure(),
                    plus_offered: self.plus_offered,
                    tokens: Some(&tokens),
                };
                let step = s.step(&ctx, &data).await;
                self.sasl = Some(s);
                self.after_step(t, &host, step).await
            }
            (ns::SASL, "abort") | (ns::SASL2, "abort") => {
                self.sasl = None;
                let n = el.ns().to_string();
                t.send(&failure_el(&n, Failure::Aborted, None)).await.map_err(|_| None)?;
                Ok(None)
            }
            (ns::CLIENT, "iq") if self.user.is_none() => {
                // Only in-band registration is allowed before signing in (XEP-0077).
                let reply = match el.first_child() {
                    Some(q) if q.is("query", ns::REGISTER) || q.is("preauth", ns::PARS) => {
                        crate::modules::register::preauth_with(&self.srv, &host, &el, t.secure(), t.peer(), &mut self.register).await
                    }
                    // Anything else before signing in ends the stream (RFC 6120 §4.3.5).
                    _ => return Err(Some(StreamError::new("not-authorized"))),
                };
                if let Some(r) = reply {
                    t.send(&r).await.map_err(|_| None)?;
                }
                Ok(None)
            }
            (ns::CLIENT, "iq") => self.bind_iq(t, &host, el).await,
            (ns::SM, "resume") if self.user.is_some() => {
                let user = self.user.clone().ok_or(None)?;
                match self.resume_target(&host, &user, &el) {
                    Ok((handle, h)) => Ok(Some(Outcome::Resume { handle, h, wrap: None })),
                    Err(f) => {
                        t.send(&f).await.map_err(|_| None)?;
                        Ok(None)
                    }
                }
            }
            (ns::SM, "enable") => {
                let f = Element::new("failed", ns::SM).child(Element::new("unexpected-request", ns::STANZAS));
                t.send(&f).await.map_err(|_| None)?;
                Ok(None)
            }
            // Acks pipelined behind an <enable/> that didn't happen; nothing to count yet.
            (ns::SM, "r" | "a") => Ok(None),
            (ns::CLIENT, _) => Err(Some(StreamError::new("not-authorized"))),
            _ => Err(Some(StreamError::new("unsupported-stanza-type"))),
        }
    }

    async fn start_sasl(
        &mut self,
        t: &mut dyn Transport,
        host: &Arc<Host>,
        mech: &str,
        initial: Option<&[u8]>,
    ) -> NegResult<Option<Outcome>> {
        if self.refuse_if_limited(t, host, mech, initial).await? {
            return Ok(None);
        }
        let offered = sasl::mechanisms(t.bindings(), t.secure());
        let ns_ = if self.sasl2.is_some() { ns::SASL2 } else { ns::SASL };
        if !offered.contains(&mech) && !(self.sasl2.is_some() && mech.starts_with("HT-SHA-256-")) {
            t.send(&failure_el(ns_, Failure::InvalidMechanism, None)).await.map_err(|_| None)?;
            return Ok(None);
        }
        // XEP-0484 §3.4: a token sign-in says so with <fast/>.
        if mech.starts_with("HT-") && !self.sasl2.as_ref().is_some_and(|i| i.fast) {
            self.sasl2 = None;
            t.send(&failure_el(ns_, Failure::MalformedRequest, Some("Signing in with a FAST token needs <fast/>.")))
                .await
                .map_err(|_| None)?;
            return Ok(None);
        }
        self.mechanism = Some(mech.to_string());
        let tokens = self.srv.fast_tokens.clone();
        let ctx = sasl::Context {
            host: &host.domain,
            accounts: &self.srv.accounts,
            cb: t.bindings(),
            secure: t.secure(),
            plus_offered: self.plus_offered,
            tokens: Some(&tokens),
        };
        let (s, step) = Sasl::start(&ctx, mech, initial).await;
        self.sasl = s;
        self.after_step(t, host, step).await
    }

    /// Notes whom a sign-in starting with `initial` is for and refuses it (true, the failure
    /// sent) while its address has too many failed sign-ins. From `limits.trusted_networks`
    /// failures count per address and username, so the check waits for the name when the
    /// initial response hasn't come yet (it follows an empty challenge).
    async fn refuse_if_limited(&mut self, t: &mut dyn Transport, host: &Host, mech: &str, initial: Option<&[u8]>) -> NegResult<bool> {
        let cfg = self.srv.config();
        let per_user = cfg.limits.trusted(t.peer());
        self.attempt_user = initial.filter(|_| per_user).and_then(|i| sasl::username(mech, i, &host.domain));
        if per_user && self.attempt_user.is_none() {
            return Ok(false);
        }
        if !self.srv.auth_limiter.blocked(t.peer(), self.attempt_user.as_deref(), cfg.limits.auth_failures_per_minute) {
            return Ok(false);
        }
        self.sasl = None;
        let ns_ = if self.sasl2.is_some() { ns::SASL2 } else { ns::SASL };
        t.send(&failure_el(ns_, Failure::TemporaryAuthFailure, Some("Too many failed sign-ins. Wait a minute and try again.")))
            .await
            .map_err(|_| None)?;
        Ok(true)
    }

    async fn after_step(&mut self, t: &mut dyn Transport, host: &Arc<Host>, step: Step) -> NegResult<Option<Outcome>> {
        let v2 = self.sasl2.is_some();
        let ns_ = if v2 { ns::SASL2 } else { ns::SASL };
        match step {
            Step::Challenge(c) => {
                let e = if v2 { Element::new("challenge", ns::SASL2).text(B64.encode(&c)) } else { sasl_el("challenge", Some(&c)) };
                t.send(&e).await.map_err(|_| None)?;
                Ok(None)
            }
            Step::Refused(f) => {
                self.sasl = None;
                t.send(&failure_el(ns_, f, None)).await.map_err(|_| None)?;
                Ok(None)
            }
            Step::Failure(f, text) => {
                self.sasl = None;
                // Only a wrong secret (password or FAST token) is a guess; malformed or aborted
                // attempts aren't. Every guess counts, even the same typo retried with another
                // mechanism (Pidgin with Cyrus SASL does): otherwise later guesses on a stream
                // would be free. From a trusted network a name that didn't parse can't be
                // guessed for, so isn't counted.
                let per_user = self.srv.config().limits.trusted(t.peer());
                if matches!(f, Failure::NotAuthorized | Failure::CredentialsExpired) && (!per_user || self.attempt_user.is_some()) {
                    self.srv.auth_limiter.failed(t.peer(), self.attempt_user.as_deref());
                }
                self.srv.stats.auth_failures.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                t.send(&failure_el(ns_, f, text)).await.map_err(|_| None)?;
                // RFC 6120 §6.4.5: a few retries, then the stream ends.
                self.failures += 1;
                if self.failures >= MAX_AUTH_TRIES && f != Failure::Aborted {
                    return Err(Some(StreamError::with_text("policy-violation", "Too many failed sign-in attempts.")));
                }
                Ok(None)
            }
            Step::Success { user, data, token } => {
                self.sasl = None;
                self.user = Some(user.clone());
                if !v2 {
                    // No additional data: an empty <success/> (RFC 6120 §6.4.6).
                    t.send(&sasl_el("success", data.as_deref().filter(|d| !d.is_empty()))).await.map_err(|_| None)?;
                    t.restart();
                    return Ok(None);
                }
                self.sasl2_success(t, host, &user, data, token).await
            }
        }
    }

    /// SASL2 succeeded: apply what the client asked for inline and say so in `<success/>`.
    async fn sasl2_success(
        &mut self,
        t: &mut dyn Transport,
        host: &Arc<Host>,
        user: &str,
        data: Option<Vec<u8>>,
        used_token: Option<Vec<u8>>,
    ) -> NegResult<Option<Outcome>> {
        let mut inline = self.sasl2.take().unwrap_or_default();
        let mut success = Element::new("success", ns::SASL2);
        if let Some(d) = data {
            success.append(Element::new("additional-data", ns::SASL2).text(B64.encode(d)));
        }
        if let Some(agent) = &inline.agent_id {
            // XEP-0484 §3.6: only the token used; a newer one the device holds stays good.
            if let Some(used) = used_token.filter(|_| inline.fast_invalidate) {
                let _ = self.srv.fast_tokens.revoke(&host.domain, user, agent, &used).await;
            }
            if let Some(mech) = inline.request_token.as_deref() {
                if let Ok((token, expiry)) = self.srv.fast_tokens.issue(&host.domain, user, agent, mech).await {
                    success.append(
                        Element::new("token", ns::FAST).attr_set("token", token).attr_set("expiry", quark_core::time::xep82(expiry)),
                    );
                }
            }
        }

        if let Some(r) = inline.resume.take() {
            match self.resume_target(host, user, &r) {
                Ok((handle, h)) => {
                    // Kept in case the session is gone by the time it gets the connection.
                    self.resuming = Some((success.clone(), inline));
                    success.prepend(Element::new("authorization-identifier", ns::SASL2).text(handle.jid.to_string()));
                    return Ok(Some(Outcome::Resume { handle, h, wrap: Some(success) }));
                }
                Err(failed) => success.append(failed),
            }
        }
        self.sasl2_bind(t, host, user, success, inline).await
    }

    /// The end of a SASL2 sign-in that didn't resume: Bind2 when asked for, else `<success/>`
    /// and the features for binding.
    async fn sasl2_bind(
        &mut self,
        t: &mut dyn Transport,
        host: &Arc<Host>,
        user: &str,
        mut success: Element,
        inline: Inline,
    ) -> NegResult<Option<Outcome>> {
        let bare = Jid::bare_unchecked(user, &host.domain);
        let Some(bind) = inline.bind else {
            success.prepend(Element::new("authorization-identifier", ns::SASL2).text(bare.to_string()));
            t.send(&success).await.map_err(|_| None)?;
            // No restart with SASL2; the client binds next and needs the post-auth features.
            let f = self.features(t, host);
            t.send(&f).await.map_err(|_| None)?;
            return Ok(None);
        };
        // Bind2 resources are the client's tag plus something unique (XEP-0386 §2.3).
        let tag: String =
            bind.child_text("tag", ns::BIND2).unwrap_or_default().chars().filter(|c| !c.is_control() && *c != '/').take(32).collect();
        let resource = match self.new_resource(&bare, None) {
            Ok(r) if !tag.trim().is_empty() => format!("{}.{r}", tag.trim()),
            Ok(r) => r,
            Err(e) => {
                let f = failure_el(ns::SASL2, Failure::TemporaryAuthFailure, Some(&e));
                t.send(&f).await.map_err(|_| None)?;
                return Err(None);
            }
        };
        let full = bare.with_resource(&resource).map_err(|_| None)?;
        success.prepend(Element::new("authorization-identifier", ns::SASL2).text(full.to_string()));
        let carbons = bind.has_child("enable", ns::CARBONS);
        let inactive = bind.has_child("inactive", ns::CSI);
        let sm = bind.get_child("enable", ns::SM).map(|e| matches!(e.attr("resume"), Some("true" | "1")));
        // The session puts SM's <enabled/> inside <bound/> itself. Carbons need no answer
        // (XEP-0386 §3.2.1), but Monal only trusts carbons once it sees this one, and the XEP
        // allows it; CSI has nothing to say.
        let mut bound = Element::new("bound", ns::BIND2);
        if carbons {
            bound.append(Element::new("enabled", ns::CARBONS));
        }
        // A device catches up from the archive instead of offline storage (XEP-0386 §3.2), but
        // one the account has never seen has no point in the archive to catch up from (a fresh
        // Monal install only notes where the archive ends): it gets what's waiting.
        // The device is only looked up here; it's noted once its messages are handled.
        let catches_up = match &inline.agent_id {
            Some(agent) => crate::modules::offline::known_device(&self.srv, &host.domain, user, agent).await,
            None => true,
        };
        Ok(Some(Outcome::Bound(Bound {
            host: host.clone(),
            jid: full,
            client: self.client.clone(),
            // XEP-0388 §2.6.1: the new stream's features follow <success>.
            prelude: vec![success.child(bound), bound_features(&self.srv, host)],
            carbons,
            inactive,
            sm,
            bind2: catches_up,
            device: inline.agent_id,
        })))
    }
    /// Finds the session a `<resume/>` names, or the `<failed/>` to send.
    fn resume_target(&self, host: &Arc<Host>, user: &str, r: &Element) -> Result<(Arc<crate::sessions::SessionHandle>, u32), Element> {
        let failed = |cond: &str| Element::new("failed", ns::SM).child(Element::new(cond, ns::STANZAS));
        let (Some(previd), Some(h)) = (r.attr("previd"), r.attr("h").and_then(|h| h.parse::<u32>().ok())) else {
            return Err(failed("bad-request"));
        };
        match self.srv.sessions.by_smid(previd) {
            Some(s) if s.jid.domain() == host.domain && s.jid.node() == Some(user) => {
                if s.sm.accepts(h) {
                    return Ok((s, h));
                }
                // Refused here, before the connection is handed over, so the client can still
                // bind (XEP-0198 §5); the old session ends now and its messages go elsewhere.
                s.close("undefined-condition", Some("A resume claimed more than was sent.".into()));
                Err(failed("unexpected-request")
                    .attr_set("h", s.sm.in_h().to_string())
                    .child(Element::new("handled-count-too-high", ns::SM).attr_set("h", h.to_string())))
            }
            _ => Err(failed("item-not-found")),
        }
    }

    /// A resource for a new session: the client's choice when free (an old session with it is
    /// replaced), else a fresh one. Refuses when the account has too many sessions.
    fn new_resource(&self, bare: &Jid, wanted: Option<&str>) -> Result<String, String> {
        let max = self.srv.config().limits.max_sessions_per_account;
        let existing = self.srv.sessions.of(bare);
        let replacing = wanted.is_some_and(|w| existing.iter().any(|s| s.jid.resource() == Some(w)));
        if existing.len() >= max && !replacing {
            return Err(format!("This account already has {max} devices online."));
        }
        Ok(match wanted {
            Some(w) if bare.with_resource(w).is_ok() => w.to_string(),
            _ => quark_core::new_id()[..12].to_string(),
        })
    }

    /// Resource binding (RFC 6120 §7) and the legacy session IQ.
    async fn bind_iq(&mut self, t: &mut dyn Transport, host: &Arc<Host>, el: Element) -> NegResult<Option<Outcome>> {
        use quark_core::stanza::{error_reply, iq_result};
        use quark_core::{Condition, StanzaError};
        let Some(user) = self.user.clone() else { return Err(Some(StreamError::new("not-authorized"))) };
        let bare = Jid::bare_unchecked(&user, &host.domain);
        let Some(bind) = el.get_child("bind", ns::BIND).filter(|_| el.attr("type") == Some("set")) else {
            let reply = if el.has_child("session", ns::SESSION) {
                Some(iq_result(&el))
            } else {
                error_reply(&el, &StanzaError::new(Condition::NotAllowed).with_text("Bind a resource first."))
            };
            if let Some(r) = reply {
                t.send(&r).await.map_err(|_| None)?;
            }
            return Ok(None);
        };
        let wanted = bind.child_text("resource", ns::BIND).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(w) = &wanted {
            if bare.with_resource(w).is_err() {
                if let Some(r) = error_reply(&el, &StanzaError::bad_request().with_text("That resource isn't valid.")) {
                    t.send(&r).await.map_err(|_| None)?;
                }
                return Ok(None);
            }
        }
        let resource = match self.new_resource(&bare, wanted.as_deref()) {
            Ok(r) => r,
            Err(text) => {
                if let Some(r) = error_reply(&el, &StanzaError::new(Condition::ResourceConstraint).with_text(text)) {
                    t.send(&r).await.map_err(|_| None)?;
                }
                return Ok(None);
            }
        };
        let full = bare.with_resource(&resource).map_err(|_| None)?;
        let mut result = iq_result(&el);
        result.remove_attr("from");
        result.remove_attr("to");
        result.append(Element::new("bind", ns::BIND).text_child("jid", ns::BIND, full.to_string()));
        Ok(Some(Outcome::Bound(Bound {
            host: host.clone(),
            jid: full,
            client: self.client.clone(),
            prelude: vec![result],
            carbons: false,
            inactive: false,
            sm: None,
            bind2: false,
            device: None,
        })))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_sign_ins_count_per_ipv6_network_in_bounded_memory() {
        let l = AuthLimiter::default();
        for i in 0..10u16 {
            l.failed(Some(IpAddr::V6(std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, 1, i, i, i, i))), None);
        }
        assert!(l.blocked(Some("2001:db8:0:1::99".parse().unwrap()), None, 10), "rotating inside a /64 doesn't help");
        assert!(!l.blocked(Some("2001:db8:0:2::1".parse().unwrap()), None, 10));
        for i in 0..100_000u32 {
            l.failed(Some(IpAddr::V4(std::net::Ipv4Addr::from(i))), None);
        }
        assert_eq!(l.map.lock().len(), AuthLimiter::CAPACITY.get());
        // Per username (from a trusted network), in bounded memory too.
        let gw = Some("198.51.100.7".parse().unwrap());
        for _ in 0..10 {
            l.failed(gw, Some("sam"));
        }
        assert!(l.blocked(gw, Some("sam"), 10));
        assert!(!l.blocked(gw, Some("kim"), 10), "others behind the same address sign in");
        assert!(!l.blocked(gw, None, 10));
        for i in 0..20_000u32 {
            l.failed(gw, Some(&format!("u{i}")));
        }
        assert_eq!(l.per_user.lock().len(), AuthLimiter::PER_USER_CAPACITY.get());
    }

    #[test]
    fn one_trusted_address_failing_with_many_names_keeps_other_addresses_blocked() {
        let l = AuthLimiter::default();
        let blocked = Some("203.0.113.9".parse().unwrap());
        for _ in 0..10 {
            l.failed(blocked, None);
        }
        let gw = Some("198.51.100.7".parse().unwrap());
        for i in 0..(AuthLimiter::CAPACITY.get() as u32 + 1_000) {
            l.failed(gw, Some(&format!("u{i}")));
        }
        assert!(l.blocked(blocked, None, 10), "per-name counts never push out an address's");
        assert_eq!(l.map.lock().len(), 1);
    }

    use super::*;

    #[test]
    fn sign_ins_are_capped_in_all_and_per_address() {
        let p = Arc::new(PreAuth::default());
        let a: IpAddr = "203.0.113.5".parse().unwrap();
        let held: Vec<_> = (0..3).map(|_| p.begin(Some(a), 5, 3).unwrap()).collect();
        assert_eq!(p.begin(Some(a), 5, 3).err(), Some(PreAuthLimit::PerAddress(3)));
        // An IPv6 /64 is one address.
        let v6 = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        let six: Vec<_> = (1..=2).map(|i| p.begin(v6(&format!("2001:db8:1:2::{i}")), 5, 2).unwrap()).collect();
        assert!(p.begin(v6("2001:db8:1:2:ffff::9"), 5, 2).is_err());
        assert_eq!(p.begin(v6("2001:db8:1:3::1"), 5, 2).err(), Some(PreAuthLimit::Total(5)), "the total is reached");
        assert_eq!(p.count(), 5);
        drop(held);
        assert!(p.begin(Some(a), 5, 3).is_ok());
        drop(six);
        assert_eq!(p.count(), 0);
        assert!(p.state.lock().per_ip.is_empty(), "addresses with nothing open are forgotten");
    }

    /// A connection driven by the test: events in, elements out.
    struct Wire {
        rx: mpsc::UnboundedReceiver<StreamEvent>,
        tx: mpsc::UnboundedSender<Element>,
        cb: sasl::ChannelBindings,
    }

    struct WireIn(mpsc::UnboundedReceiver<StreamEvent>);
    struct WireOut(mpsc::UnboundedSender<Element>);

    #[async_trait::async_trait]
    impl crate::transport::StanzaReader for WireIn {
        async fn read(&mut self) -> Result<Option<StreamEvent>, quark_core::xml::XmlError> {
            Ok(self.0.recv().await)
        }
        fn bytes_read(&self) -> u64 {
            0
        }
    }

    #[async_trait::async_trait]
    impl crate::transport::StanzaWriter for WireOut {
        async fn write(&mut self, el: &Element) -> std::io::Result<()> {
            self.0.send(el.clone()).map_err(|_| std::io::Error::other("gone"))
        }
        async fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        async fn keepalive(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        async fn close(&mut self, _err: Option<&StreamError>) {
            let _ = self.0.send(Element::new("closed", "test"));
        }
    }

    #[async_trait::async_trait]
    impl Transport for Wire {
        async fn read(&mut self) -> Result<Option<StreamEvent>, quark_core::xml::XmlError> {
            Ok(self.rx.recv().await)
        }
        async fn send(&mut self, el: &Element) -> std::io::Result<()> {
            self.tx.send(el.clone()).map_err(|_| std::io::Error::other("gone"))
        }
        async fn open(&mut self, _from: &str, _id: &str, _to: Option<&str>) -> std::io::Result<()> {
            Ok(())
        }
        async fn close(&mut self, _err: Option<&StreamError>) {
            let _ = self.tx.send(Element::new("closed", "test"));
        }
        fn restart(&mut self) {}
        fn secure(&self) -> bool {
            true
        }
        fn can_starttls(&self) -> bool {
            false
        }
        async fn starttls(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("no TLS here"))
        }
        fn bindings(&self) -> &sasl::ChannelBindings {
            &self.cb
        }
        fn sni(&self) -> Option<&str> {
            None
        }
        fn peer(&self) -> Option<IpAddr> {
            None
        }
        fn kind(&self) -> &'static str {
            "tcp"
        }
        fn split(self: Box<Self>) -> (Box<dyn crate::transport::StanzaReader>, Box<dyn crate::transport::StanzaWriter>) {
            (Box::new(WireIn(self.rx)), Box::new(WireOut(self.tx)))
        }
    }

    /// A server with sam's account, a session of sam's that has ended while still listed under
    /// the stream management id "gone" (the moment between a resume finding it and taking the
    /// connection over), and a connection being served.
    async fn resume_race() -> (tempfile::TempDir, mpsc::UnboundedSender<StreamEvent>, mpsc::UnboundedReceiver<Element>) {
        let (dir, tx, rx, _) = resume_into("", false).await;
        (dir, tx, rx)
    }

    /// [`resume_race`] with `extra` config; with `stuck`, the session is still there but never
    /// reads its messages (held by the returned receiver).
    async fn resume_into(
        extra: &str,
        stuck: bool,
    ) -> (
        tempfile::TempDir,
        mpsc::UnboundedSender<StreamEvent>,
        mpsc::UnboundedReceiver<Element>,
        Option<mpsc::UnboundedReceiver<session::SessionMsg>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let srv = crate::run::test_server(dir.path(), extra);
        srv.accounts.create("a.test", "sam", "pencil-pencil", crate::accounts::Role::Member).await.unwrap();
        let info = SessionInfo { ip: None, secure: true, since: 0, transport: "tcp", client: None, bind2: false, device: None };
        let (tx, rx) = mpsc::unbounded_channel();
        let mailbox = stuck.then_some(rx);
        let jid = Jid::parse("sam@a.test/phone").unwrap();
        let ended = Arc::new(crate::sessions::SessionHandle::new(jid, info, tx, crate::sessions::Queue::new(10, 10_000)));
        srv.sessions.register_smid("gone", ended);
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        tokio::spawn(serve(srv, Box::new(Wire { rx: in_rx, tx: out_tx, cb: Default::default() })));
        let open = StreamEvent::Open {
            attrs: vec![("to".into(), "a.test".into()), ("version".into(), "1.0".into())],
            default_ns: ns::CLIENT.into(),
        };
        in_tx.send(open).unwrap();
        (dir, in_tx, out_rx, mailbox)
    }

    async fn next(rx: &mut mpsc::UnboundedReceiver<Element>) -> Element {
        tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an answer in time").expect("the connection stays open")
    }

    #[tokio::test]
    async fn a_resume_whose_session_ended_meanwhile_fails_and_the_client_binds() {
        let (_dir, tx, mut rx) = resume_race().await;
        assert!(next(&mut rx).await.is("features", ns::STREAM));
        let plain = Element::new("auth", ns::SASL).attr_set("mechanism", "PLAIN").text(B64.encode(b"\0sam\0pencil-pencil"));
        tx.send(StreamEvent::Stanza(plain)).unwrap();
        assert!(next(&mut rx).await.is("success", ns::SASL));
        let open = StreamEvent::Open {
            attrs: vec![("to".into(), "a.test".into()), ("version".into(), "1.0".into())],
            default_ns: ns::CLIENT.into(),
        };
        tx.send(open).unwrap();
        assert!(next(&mut rx).await.is("features", ns::STREAM));
        tx.send(StreamEvent::Stanza(Element::new("resume", ns::SM).attr_set("previd", "gone").attr_set("h", "0"))).unwrap();
        let f = next(&mut rx).await;
        assert!(f.is("failed", ns::SM) && f.has_child("item-not-found", ns::STANZAS), "{f}");
        // XEP-0198 §5: binding on the same stream works.
        let bind = Element::new("iq", ns::CLIENT)
            .attr_set("type", "set")
            .attr_set("id", "b")
            .child(Element::new("bind", ns::BIND).text_child("resource", ns::BIND, "laptop"));
        tx.send(StreamEvent::Stanza(bind)).unwrap();
        let r = next(&mut rx).await;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
        assert!(r.to_xml().contains("sam@a.test/laptop"), "{r}");
    }

    #[tokio::test]
    async fn an_inline_resume_whose_session_ended_meanwhile_falls_back_to_bind2() {
        let (_dir, tx, mut rx) = resume_race().await;
        assert!(next(&mut rx).await.is("features", ns::STREAM));
        let auth = Element::new("authenticate", ns::SASL2)
            .attr_set("mechanism", "PLAIN")
            .text_child("initial-response", ns::SASL2, B64.encode(b"\0sam\0pencil-pencil"))
            .child(Element::new("resume", ns::SM).attr_set("previd", "gone").attr_set("h", "0"))
            .child(Element::new("bind", ns::BIND2).text_child("tag", ns::BIND2, "phone"));
        tx.send(StreamEvent::Stanza(auth)).unwrap();
        let ok = next(&mut rx).await;
        assert!(ok.is("success", ns::SASL2), "{ok}");
        let failed = ok.get_child("failed", ns::SM).expect("the resume failed");
        assert!(failed.has_child("item-not-found", ns::STANZAS), "{ok}");
        assert!(ok.has_child("bound", ns::BIND2), "{ok}");
        let id = ok.child_text("authorization-identifier", ns::SASL2).unwrap_or_default();
        assert!(id.starts_with("sam@a.test/phone."), "a new resource, not the old session's: {ok}");
        let f = next(&mut rx).await;
        assert!(f.is("features", ns::STREAM) && f.has_child("csi", ns::CSI), "{f}");
    }

    #[tokio::test]
    async fn a_resume_into_a_stuck_session_fails_in_time_and_the_client_binds() {
        // Signing in leaves less than the handover's wait of the auth timeout: the rejoined
        // negotiation gets time of its own, so the client hears <failed/> and can bind.
        let (_dir, tx, mut rx, stuck) = resume_into("[limits]\nauth_timeout_secs = 3\n", true).await;
        assert!(next(&mut rx).await.is("features", ns::STREAM));
        let plain = Element::new("auth", ns::SASL).attr_set("mechanism", "PLAIN").text(B64.encode(b"\0sam\0pencil-pencil"));
        tx.send(StreamEvent::Stanza(plain)).unwrap();
        assert!(next(&mut rx).await.is("success", ns::SASL));
        let open = StreamEvent::Open {
            attrs: vec![("to".into(), "a.test".into()), ("version".into(), "1.0".into())],
            default_ns: ns::CLIENT.into(),
        };
        tx.send(open).unwrap();
        assert!(next(&mut rx).await.is("features", ns::STREAM));
        tx.send(StreamEvent::Stanza(Element::new("resume", ns::SM).attr_set("previd", "gone").attr_set("h", "0"))).unwrap();
        let f = tokio::time::timeout(HANDOVER_TIMEOUT + Duration::from_secs(5), rx.recv())
            .await
            .expect("an answer once the handover gives up")
            .expect("the connection stays open");
        assert!(f.is("failed", ns::SM) && f.has_child("item-not-found", ns::STANZAS), "{f}");
        let mut mailbox = stuck.expect("held");
        assert!(matches!(mailbox.try_recv(), Ok(session::SessionMsg::Resume(_))));
        assert!(matches!(mailbox.try_recv(), Ok(session::SessionMsg::Close { .. })), "the stuck session is told to end");
        // A client takes a moment to bind: past the original deadline by now.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let bind = Element::new("iq", ns::CLIENT)
            .attr_set("type", "set")
            .attr_set("id", "b")
            .child(Element::new("bind", ns::BIND).text_child("resource", ns::BIND, "laptop"));
        tx.send(StreamEvent::Stanza(bind)).unwrap();
        let r = next(&mut rx).await;
        assert_eq!(r.attr("type"), Some("result"), "{r}");
    }
}
