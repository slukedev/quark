//! One XMPP client: the sign-in a chat app does (TCP, STARTTLS, TLS, SASL, bind, initial
//! presence), stream management with resumption, and the read and write halves the scenarios
//! drive.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufWriter, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use crate::framer::{self, Frame, Framer};
use crate::scram;

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
type Stream = Box<dyn Io>;

/// Called with every stanza a [`Reader`] returns (the offline scenario counts with it).
pub type Tap = Arc<dyn Fn(&str, &[u8]) + Send + Sync>;

#[derive(Clone)]
pub struct Options {
    pub addr: String,
    pub domain: String,
    pub password: String,
    /// auto (strongest SCRAM offered) | PLAIN | SCRAM-SHA-1 | SCRAM-SHA-256 | SCRAM-SHA-512
    pub mech: String,
    pub resource: String,
    pub tls: bool,
    /// Enable stream management with resumption (XEP-0198).
    pub sm: bool,
    /// Send initial presence and wait for its echo, which proves presence is routed.
    pub presence: bool,
    pub timeout: Duration,
    pub tap: Option<Tap>,
    pub tls_config: Arc<ClientConfig>,
}

/// The test servers use self-signed certificates for made-up domains.
#[derive(Debug)]
struct AcceptAnyCert(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub fn tls_config() -> Result<Arc<ClientConfig>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider)))
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

// ---------- the two halves ----------

/// The sending side. Clones share one buffered writer.
#[derive(Clone)]
pub struct Writer(Arc<Mutex<BufWriter<WriteHalf<Stream>>>>);

impl Writer {
    pub async fn send(&self, s: &str) -> io::Result<()> {
        let mut w = self.0.lock().await;
        w.write_all(s.as_bytes()).await?;
        w.flush().await
    }

    /// Buffers `s`; [`Writer::flush`] sends everything buffered.
    pub async fn queue(&self, s: &str) -> io::Result<()> {
        self.0.lock().await.write_all(s.as_bytes()).await
    }

    pub async fn flush(&self) -> io::Result<()> {
        self.0.lock().await.flush().await
    }

    pub async fn close(&self) {
        let mut w = self.0.lock().await;
        let _ = w.write_all(b"</stream:stream>").await;
        let _ = w.flush().await;
        let _ = w.shutdown().await;
    }
}

/// The receiving side.
pub struct Reader {
    half: ReadHalf<Stream>,
    fr: Framer,
    writer: Writer,
    user: String,
    tap: Option<Tap>,
    /// Stream management: on, and stanzas received since `<enabled/>` (for `<a h=''/>`).
    pub sm_on: bool,
    pub sm_in: u32,
}

impl Reader {
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The next stanza, answering stream-management requests on the way.
    pub async fn recv(&mut self) -> Result<Vec<u8>> {
        loop {
            let b = match self.fr.next(&mut self.half).await? {
                Frame::Element(b) => b,
                Frame::Header(_) => continue,
            };
            if self.sm_on {
                match framer::name(&b) {
                    "r" => {
                        self.writer.send(&format!("<a xmlns='urn:xmpp:sm:3' h='{}'/>", self.sm_in)).await?;
                        continue;
                    }
                    "a" => continue,
                    "message" | "presence" | "iq" => self.sm_in = self.sm_in.wrapping_add(1),
                    _ => {}
                }
            }
            if let Some(t) = &self.tap {
                t(&self.user, &b);
            }
            return Ok(b);
        }
    }

    pub async fn recv_until(&mut self, mut pred: impl FnMut(&[u8]) -> bool) -> Result<Vec<u8>> {
        loop {
            let b = self.recv().await?;
            if pred(&b) {
                return Ok(b);
            }
        }
    }

    pub async fn recv_within(&mut self, d: Duration) -> Result<Vec<u8>> {
        timeout(d, self.recv()).await.map_err(|_| anyhow!("timed out"))?
    }
}

/// A signed-in client.
pub struct Client {
    pub user: String,
    pub jid: String,
    pub mech: String,
    pub sm_id: String,
    pub reader: Reader,
    pub writer: Writer,
}

impl Client {
    /// Sends an IQ and waits for its reply, skipping anything else.
    pub async fn iq(&mut self, id: &str, xml: &str, within: Duration) -> Result<Vec<u8>> {
        self.writer.send(xml).await?;
        let id = id.to_owned();
        timeout(within, self.reader.recv_until(|b| framer::name(b) == "iq" && framer::attr(b, "id").as_deref() == Some(&id)))
            .await
            .map_err(|_| anyhow!("no answer to iq {id}"))?
    }

    pub async fn close(self) {
        self.writer.close().await;
    }

    pub async fn enable_sm(&mut self, features: &[u8]) -> Result<()> {
        if !framer::contains(features, "urn:xmpp:sm:3") {
            bail!("server does not offer stream management");
        }
        self.writer.send("<enable xmlns='urn:xmpp:sm:3' resume='true'/>").await?;
        let r = self.reader.recv_until(|b| matches!(framer::name(b), "enabled" | "failed")).await?;
        if framer::name(&r) != "enabled" {
            bail!("refused: {}", String::from_utf8_lossy(&r));
        }
        self.sm_id = framer::attr(&r, "id").unwrap_or_default();
        self.reader.sm_on = true;
        Ok(())
    }
}

/// How long each part of a sign-in took.
#[derive(Default, Clone, Copy)]
pub struct Phases {
    pub tcp: Duration,
    pub tls: Duration,
    pub auth: Duration,
    pub bind: Duration,
    pub presence: Duration,
    pub total: Duration,
    /// PBKDF2 this client had to do (a key-cache miss), left out of the times above.
    pub client_hash: Duration,
}

// ---------- signing in ----------

async fn write_str<S: AsyncWrite + Unpin>(s: &mut S, text: &str) -> io::Result<()> {
    s.write_all(text.as_bytes()).await?;
    s.flush().await
}

async fn next_element<S: AsyncRead + Unpin>(s: &mut S, fr: &mut Framer) -> Result<Vec<u8>> {
    loop {
        if let Frame::Element(b) = fr.next(s).await? {
            return Ok(b);
        }
    }
}

/// Opens a stream and returns the server's features.
async fn open_stream<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, fr: &mut Framer, domain: &str) -> Result<Vec<u8>> {
    fr.reset();
    write_str(
        s,
        &format!("<?xml version='1.0'?><stream:stream to='{domain}' xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams' version='1.0'>"),
    )
    .await?;
    match fr.next(s).await? {
        Frame::Header(_) => {}
        Frame::Element(b) => bail!("expected a stream header, got {}", String::from_utf8_lossy(&b)),
    }
    let f = next_element(s, fr).await?;
    if framer::name(&f) != "features" {
        bail!("expected features, got {}", String::from_utf8_lossy(&f));
    }
    Ok(f)
}

fn pick_mech(want: &str, offered: &[String]) -> Result<String> {
    let has = |m: &str| offered.iter().any(|o| o == m);
    if want != "auto" {
        return if has(want) { Ok(want.to_owned()) } else { Err(anyhow!("server does not offer {want} (offers {offered:?})")) };
    }
    ["SCRAM-SHA-512", "SCRAM-SHA-256", "SCRAM-SHA-1", "PLAIN"]
        .into_iter()
        .find(|m| has(m))
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("no usable mechanism in {offered:?}"))
}

async fn authenticate<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
    fr: &mut Framer,
    mech: &str,
    user: &str,
    password: &str,
) -> Result<Duration> {
    if mech == "PLAIN" {
        let creds = B64.encode(format!("\0{user}\0{password}"));
        write_str(s, &format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>{creds}</auth>")).await?;
        let r = next_element(s, fr).await?;
        if framer::name(&r) != "success" {
            bail!("{}", String::from_utf8_lossy(&r));
        }
        return Ok(Duration::ZERO);
    }
    let cnonce = scram::nonce();
    let first_bare = scram::client_first_bare(user, &cnonce);
    let initial = B64.encode(format!("n,,{first_bare}"));
    write_str(s, &format!("<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='{mech}'>{initial}</auth>")).await?;
    let ch = next_element(s, fr).await?;
    if framer::name(&ch) != "challenge" {
        bail!("expected a challenge, got {}", String::from_utf8_lossy(&ch));
    }
    let server_first = String::from_utf8(B64.decode(inner_text(&ch).trim())?)?;
    let (final_msg, hashed) = scram::client_final(mech, user, password, &cnonce, &first_bare, &server_first)?;
    write_str(s, &format!("<response xmlns='urn:ietf:params:xml:ns:xmpp-sasl'>{}</response>", B64.encode(final_msg))).await?;
    let r = next_element(s, fr).await?;
    if framer::name(&r) != "success" {
        bail!("{}", String::from_utf8_lossy(&r));
    }
    Ok(hashed)
}

/// The text of a simple element such as `<challenge>abc</challenge>`.
fn inner_text(b: &[u8]) -> String {
    let Some(e) = framer::tag_end(b) else { return String::new() };
    let close = b.iter().rposition(|&c| c == b'<').unwrap_or(b.len());
    if close <= e {
        return String::new();
    }
    String::from_utf8_lossy(&b[e + 1..close]).into_owned()
}

/// TCP, TLS and SASL, up to the authenticated stream's features.
async fn dial(o: &Options, user: &str, ph: &mut Phases) -> Result<(Stream, Framer, Vec<u8>, String)> {
    let t0 = Instant::now();
    let mut fr = Framer::new();
    let mut tcp = TcpStream::connect(&o.addr).await.context("connect")?;
    tcp.set_nodelay(true)?;
    let feats = open_stream(&mut tcp, &mut fr, &o.domain).await.context("stream")?;
    let t1 = Instant::now();
    let (mut s, feats): (Stream, Vec<u8>) = if o.tls {
        if !framer::contains(&feats, "<starttls") {
            bail!("server offers no STARTTLS");
        }
        write_str(&mut tcp, "<starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>").await?;
        let p = next_element(&mut tcp, &mut fr).await.context("starttls")?;
        if framer::name(&p) != "proceed" {
            bail!("starttls refused: {}", String::from_utf8_lossy(&p));
        }
        let name = ServerName::try_from(o.domain.clone())?;
        let mut tls = TlsConnector::from(o.tls_config.clone()).connect(name, tcp).await.context("tls")?;
        let f = open_stream(&mut tls, &mut fr, &o.domain).await.context("stream after tls")?;
        (Box::new(tls), f)
    } else {
        (Box::new(tcp), feats)
    };
    let t2 = Instant::now();
    let mech = pick_mech(&o.mech, &framer::child_texts(&feats, "mechanism"))?;
    let hashed = authenticate(&mut s, &mut fr, &mech, user, &o.password).await.context("auth")?;
    let feats = open_stream(&mut s, &mut fr, &o.domain).await.context("stream after auth")?;
    let t3 = Instant::now();
    ph.tcp = t1 - t0;
    ph.tls = t2 - t1;
    ph.auth = (t3 - t2).saturating_sub(hashed);
    ph.client_hash = hashed;
    Ok((s, fr, feats, mech))
}

fn split(s: Stream, fr: Framer, user: &str, tap: Option<Tap>) -> (Reader, Writer) {
    let (r, w) = tokio::io::split(s);
    let writer = Writer(Arc::new(Mutex::new(BufWriter::with_capacity(8 << 10, w))));
    let reader = Reader { half: r, fr, writer: writer.clone(), user: user.to_owned(), tap, sm_on: false, sm_in: 0 };
    (reader, writer)
}

/// The whole sign-in, within `o.timeout`.
pub async fn connect(o: &Options, user: &str) -> Result<(Client, Phases)> {
    timeout(o.timeout, connect_inner(o, user)).await.map_err(|_| anyhow!("sign-in timed out"))?
}

async fn connect_inner(o: &Options, user: &str) -> Result<(Client, Phases)> {
    let mut ph = Phases::default();
    let t0 = Instant::now();
    let (s, fr, feats, mech) = dial(o, user, &mut ph).await?;
    let (reader, writer) = split(s, fr, user, o.tap.clone());
    let mut c = Client { user: user.to_owned(), jid: String::new(), mech, sm_id: String::new(), reader, writer };
    let t3 = Instant::now();
    c.writer
        .send(&format!(
            "<iq type='set' id='b1'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><resource>{}</resource></bind></iq>",
            o.resource
        ))
        .await?;
    let r = c.reader.recv_until(|b| framer::name(b) == "iq" && framer::attr(b, "id").as_deref() == Some("b1")).await.context("bind")?;
    if framer::attr(&r, "type").as_deref() != Some("result") {
        bail!("bind refused: {}", String::from_utf8_lossy(&r));
    }
    c.jid = framer::child_text(&r, "jid").unwrap_or_default();
    // Legacy session establishment, only where the server still requires it.
    if framer::contains(&feats, "<session") && !framer::contains(&feats, "<optional") {
        c.writer.send("<iq type='set' id='s1'><session xmlns='urn:ietf:params:xml:ns:xmpp-session'/></iq>").await?;
        c.reader.recv_until(|b| framer::name(b) == "iq" && framer::attr(b, "id").as_deref() == Some("s1")).await?;
    }
    if o.sm {
        c.enable_sm(&feats).await.context("stream management")?;
    }
    let t4 = Instant::now();
    if o.presence {
        c.writer.send("<presence/>").await?;
        let me = c.jid.clone();
        c.reader
            .recv_until(|b| framer::name(b) == "presence" && framer::attr(b, "from").is_some_and(|f| f.starts_with(&me)))
            .await
            .context("presence")?;
    }
    let t5 = Instant::now();
    ph.bind = t4 - t3;
    ph.presence = t5 - t4;
    ph.total = (t5 - t0).saturating_sub(ph.client_hash);
    Ok((c, ph))
}

/// Reconnects a dropped session with XEP-0198 resumption instead of signing in again.
pub async fn resume(o: &Options, user: &str, sm_id: &str, h: u32, jid: &str) -> Result<(Client, Phases)> {
    timeout(o.timeout, async {
        let mut ph = Phases::default();
        let t0 = Instant::now();
        let (mut s, mut fr, _, mech) = dial(o, user, &mut ph).await?;
        let t3 = Instant::now();
        write_str(&mut s, &format!("<resume xmlns='urn:xmpp:sm:3' h='{h}' previd='{}'/>", framer::escape(sm_id))).await?;
        let r = next_element(&mut s, &mut fr).await?;
        if framer::name(&r) != "resumed" {
            bail!("resume refused: {}", String::from_utf8_lossy(&r));
        }
        let (mut reader, writer) = split(s, fr, user, o.tap.clone());
        reader.sm_on = true;
        reader.sm_in = h;
        ph.bind = t3.elapsed();
        ph.total = t0.elapsed().saturating_sub(ph.client_hash);
        Ok((Client { user: user.to_owned(), jid: jid.to_owned(), mech, sm_id: sm_id.to_owned(), reader, writer }, ph))
    })
    .await
    .map_err(|_| anyhow!("resumption timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_should_pick_the_strongest_scram_offered() {
        let offered = ["PLAIN".to_owned(), "SCRAM-SHA-1".to_owned(), "SCRAM-SHA-256".to_owned()];
        assert_eq!(pick_mech("auto", &offered).ok().as_deref(), Some("SCRAM-SHA-256"));
    }

    #[test]
    fn a_named_mechanism_the_server_lacks_should_be_an_error() {
        assert!(pick_mech("SCRAM-SHA-512", &["PLAIN".to_owned()]).is_err());
    }

    #[test]
    fn inner_text_should_read_a_challenge() {
        assert_eq!(inner_text(b"<challenge xmlns='urn:ietf:params:xml:ns:xmpp-sasl'>cj1h</challenge>"), "cj1h");
    }
}
