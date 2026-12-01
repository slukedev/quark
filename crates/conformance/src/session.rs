//! An authenticated, bound client session with helpers for request/response
//! and for asserting what does or does not arrive.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use tokio::time::Instant;

use crate::accounts::Account;
use crate::config::Config;
use crate::error::Error;
use crate::jid::Jid;
use crate::negotiate::{self, SaslRequest};
use crate::ns;
use crate::sasl::Mechanism;
use crate::stanza;
use crate::stream::XmppStream;
use crate::xml::Element;

/// How to log in.
#[derive(Clone, Debug, Default)]
pub struct LoginOptions {
    pub resource: Option<String>,
    pub mechanism: Option<Mechanism>,
    /// Use Direct TLS (XEP-0368) on this port instead of STARTTLS.
    pub direct_tls_port: Option<u16>,
}

impl LoginOptions {
    pub fn resource(r: impl Into<String>) -> Self {
        Self { resource: Some(r.into()), ..Self::default() }
    }
}

pub struct Session {
    pub stream: XmppStream,
    /// Full JID assigned at bind time.
    pub jid: Jid,
    pub account: Account,
    pub cfg: Arc<Config>,
    queue: VecDeque<Element>,
    /// Stanzas received since XEP-0198 was enabled, for acks.
    pub sm_inbound: Option<u32>,
    /// Answer `<r/>` automatically.
    pub sm_auto_ack: bool,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Session({})", self.jid)
    }
}

impl Session {
    pub async fn login(cfg: Arc<Config>, account: &Account, opts: &LoginOptions) -> anyhow::Result<Self> {
        let mut stream = match opts.direct_tls_port {
            Some(port) => {
                let mut s = XmppStream::connect_direct_tls(cfg.clone(), port).await?;
                s.open().await?;
                s
            }
            None => negotiate::connect_secured(cfg.clone()).await?,
        };
        let offered = stream.mechanisms();
        let mechanism = match opts.mechanism {
            Some(m) => m,
            None => negotiate::default_mechanism(&offered).ok_or_else(|| anyhow!("server offers no usable SASL mechanism: {offered:?}"))?,
        };
        negotiate::authenticate(&mut stream, &SaslRequest::new(mechanism, &account.localpart, &account.password))
            .await
            .with_context(|| format!("authenticating {} with {}", account.bare(), mechanism.name()))?;
        negotiate::restart(&mut stream).await?;
        let full = negotiate::bind(&mut stream, opts.resource.as_deref()).await?;
        negotiate::maybe_session(&mut stream).await?;
        let jid = Jid::parse(&full).ok_or_else(|| anyhow!("server bound an unparseable JID {full:?}"))?;
        stream.set_label(full.clone());
        Ok(Self { stream, jid, account: account.clone(), cfg, queue: VecDeque::new(), sm_inbound: None, sm_auto_ack: true })
    }

    pub fn full(&self) -> String {
        self.jid.to_string()
    }

    pub fn bare(&self) -> String {
        self.jid.bare().to_string()
    }

    pub async fn send(&mut self, el: &Element) -> anyhow::Result<()> {
        self.stream.send(el).await?;
        Ok(())
    }

    pub async fn send_raw(&mut self, raw: impl AsRef<[u8]>) -> anyhow::Result<()> {
        self.stream.send_raw(raw).await?;
        Ok(())
    }

    /// Reads one element from the wire, handling housekeeping traffic.
    async fn read_one(&mut self, deadline: Instant) -> Result<Element, Error> {
        loop {
            let el = self.stream.next_element_until(deadline).await?;
            if el.ns() == ns::SM && el.name() == "r" && self.sm_auto_ack {
                let h = self.sm_inbound.unwrap_or(0);
                self.stream.send_raw(format!("<a xmlns='{}' h='{h}'/>", ns::SM)).await?;
                continue;
            }
            if stanza::is_stanza(&el) {
                if let Some(h) = self.sm_inbound.as_mut() {
                    *h = h.wrapping_add(1);
                }
                if self.auto_reply(&el).await? {
                    continue;
                }
            }
            return Ok(el);
        }
    }

    /// Answers server pings and acknowledges roster pushes. Returns true if
    /// the stanza was fully handled and should not be queued.
    async fn auto_reply(&mut self, el: &Element) -> Result<bool, Error> {
        if el.name() != "iq" || !matches!(stanza::kind(el), Some("get" | "set")) {
            return Ok(false);
        }
        let id = el.get_attr("id").unwrap_or_default().to_owned();
        let from = el.get_attr("from").map(str::to_owned);
        let reply = Element::new("iq", ns::CLIENT).attr("type", "result").attr("id", id).attr_opt("to", from);
        if el.find("ping", ns::PING).is_some() {
            self.stream.send(&reply).await?;
            return Ok(true);
        }
        if el.find("query", ns::ROSTER).is_some() {
            self.stream.send(&reply).await?;
        }
        Ok(false)
    }

    /// Next element from the queue or the wire.
    pub async fn recv_until(&mut self, deadline: Instant) -> anyhow::Result<Element> {
        if let Some(el) = self.queue.pop_front() {
            return Ok(el);
        }
        Ok(self.read_one(deadline).await?)
    }

    pub async fn recv(&mut self) -> anyhow::Result<Element> {
        let deadline = Instant::now() + self.cfg.timeout;
        self.recv_until(deadline).await
    }

    /// Waits for an element matching `pred`, keeping others queued in order.
    pub async fn recv_matching(&mut self, what: &str, mut pred: impl FnMut(&Element) -> bool) -> anyhow::Result<Element> {
        if let Some(pos) = self.queue.iter().position(&mut pred) {
            return Ok(self.queue.remove(pos).expect("position is valid"));
        }
        let deadline = Instant::now() + self.cfg.timeout;
        loop {
            let el = match self.read_one(deadline).await {
                Ok(el) => el,
                Err(Error::Timeout(_)) => {
                    bail!("{}: timed out waiting for {what}; queued: {:?}", self.jid, self.queue)
                }
                Err(e) => return Err(anyhow::Error::new(e).context(format!("{}: waiting for {what}", self.jid))),
            };
            if pred(&el) {
                return Ok(el);
            }
            self.queue.push_back(el);
        }
    }

    /// Fails if a matching element arrives within `window`.
    pub async fn expect_none_within(&mut self, what: &str, window: Duration, mut pred: impl FnMut(&Element) -> bool) -> anyhow::Result<()> {
        if let Some(el) = self.queue.iter().find(|e| pred(e)) {
            bail!("{}: unexpectedly received {what}: {el}", self.jid);
        }
        let deadline = Instant::now() + window;
        loop {
            match self.read_one(deadline).await {
                Ok(el) if pred(&el) => bail!("{}: unexpectedly received {what}: {el}", self.jid),
                Ok(el) => self.queue.push_back(el),
                Err(Error::Timeout(_)) => return Ok(()),
                Err(e) => return Err(anyhow::Error::new(e).context(format!("{}: watching for {what}", self.jid))),
            }
        }
    }

    pub async fn expect_none(&mut self, what: &str, pred: impl FnMut(&Element) -> bool) -> anyhow::Result<()> {
        let window = self.cfg.silence;
        self.expect_none_within(what, window, pred).await
    }

    /// Sends an IQ (assigning an id if missing) and returns the response.
    pub async fn iq(&mut self, mut req: Element) -> anyhow::Result<Element> {
        let id = match req.get_attr("id") {
            Some(id) => id.to_owned(),
            None => {
                let id = crate::random_token(10);
                req.set_attr("id", id.clone());
                id
            }
        };
        self.send(&req).await?;
        let resp = self
            .recv_matching(&format!("response to iq {id}"), |el| {
                el.name() == "iq" && el.get_attr("id") == Some(id.as_str()) && matches!(stanza::kind(el), Some("result" | "error"))
            })
            .await?;
        Ok(resp)
    }

    /// Like [`Session::iq`] but fails on an error response.
    pub async fn iq_ok(&mut self, req: Element) -> anyhow::Result<Element> {
        let resp = self.iq(req.clone()).await?;
        stanza::expect_result(&resp).with_context(|| format!("request was {req}"))?;
        Ok(resp)
    }

    /// Round trip to the server. Everything sent before this has been
    /// processed by the server once it returns.
    pub async fn barrier(&mut self) -> anyhow::Result<()> {
        let domain = self.cfg.domain.clone();
        self.iq_ok(stanza::iq_get(Some(&domain), stanza::query(ns::DISCO_INFO))).await?;
        Ok(())
    }

    /// Requests the roster, which makes this an interested resource.
    pub async fn roster(&mut self) -> anyhow::Result<Element> {
        self.iq_ok(stanza::iq_get(None, stanza::query(ns::ROSTER))).await
    }

    /// Sends available presence with the given priority and waits for the
    /// server to reflect it back.
    pub async fn go_online(&mut self, priority: i8) -> anyhow::Result<()> {
        let p = stanza::presence().child(Element::new("priority", ns::CLIENT).text(priority.to_string()));
        self.send(&p).await?;
        let me = self.full();
        self.recv_matching("own initial presence", |el| {
            el.name() == "presence" && el.get_attr("from") == Some(me.as_str()) && stanza::kind(el).is_none()
        })
        .await
        .context("RFC 6121 4.2.2: the server MUST broadcast initial presence to all of the user's available resources, including the one that sent it")?;
        Ok(())
    }

    /// Discards everything queued so far.
    pub fn clear_queue(&mut self) {
        self.queue.clear();
    }

    /// Drops queued elements matching `pred`.
    pub fn discard_queued(&mut self, mut pred: impl FnMut(&Element) -> bool) {
        self.queue.retain(|e| !pred(e));
    }

    /// Whether a matching element has already arrived and is waiting.
    pub fn has_queued(&self, mut pred: impl FnMut(&Element) -> bool) -> bool {
        self.queue.iter().any(&mut pred)
    }

    pub fn queued(&self) -> impl Iterator<Item = &Element> {
        self.queue.iter()
    }

    /// Closes the stream gracefully.
    pub async fn close(mut self) -> anyhow::Result<()> {
        self.stream.close().await?;
        Ok(())
    }

    /// Drops the connection without closing the stream.
    pub fn abort(self) {
        self.stream.abort();
    }
}

/// Matches a message whose body equals `body`.
pub fn message_with_body(body: &str) -> impl FnMut(&Element) -> bool + '_ {
    move |el| el.name() == "message" && stanza::body(el).as_deref() == Some(body)
}

/// Matches a presence of the given type (None for available) from `from`.
pub fn presence_from<'a>(from: &'a str, kind: Option<&'a str>) -> impl FnMut(&Element) -> bool + 'a {
    move |el| el.name() == "presence" && el.get_attr("from") == Some(from) && stanza::kind(el) == kind
}

/// Matches a roster push for `jid`.
pub fn roster_push_for(jid: &str) -> impl FnMut(&Element) -> bool + '_ {
    move |el| {
        el.name() == "iq"
            && stanza::kind(el) == Some("set")
            && el.find("query", ns::ROSTER).is_some_and(|q| q.find_all("item", ns::ROSTER).any(|i| i.get_attr("jid") == Some(jid)))
    }
}
