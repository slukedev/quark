//! A raw XMPP stream: TCP or TLS transport, stream headers, features and
//! STARTTLS. Everything above this (SASL, binding, stanzas) lives in
//! [`crate::negotiate`] and [`crate::session`].

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::config::Config;
use crate::error::{Error, StreamError};
use crate::ns;
use crate::tls::{self, TlsOptions};
use crate::xml::{Element, StreamEvent, StreamHeader, StreamParser, escape_attr};

enum Transport {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for Transport {
    fn poll_read(self: Pin<&mut Self>, cx: &mut TaskContext<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Transport::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Transport {
    fn poll_write(self: Pin<&mut Self>, cx: &mut TaskContext<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Transport::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_flush(cx),
            Transport::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Transport::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

/// What the server did after reporting a stream error.
#[derive(Debug)]
pub struct StreamErrorReport {
    pub error: StreamError,
    /// The server sent `</stream:stream>` after the error.
    pub sent_close_tag: bool,
    /// The server closed the TCP connection afterwards.
    pub closed_connection: bool,
    /// Elements that arrived before the error, in order.
    pub preceding: Vec<Element>,
}

/// One client-side XMPP stream.
pub struct XmppStream {
    io: Option<Transport>,
    parser: StreamParser,
    pub cfg: Arc<Config>,
    /// The server's most recent response stream header.
    pub header: Option<StreamHeader>,
    /// The most recent `<stream:features/>`.
    pub features: Option<Element>,
    /// The domain this stream was opened to.
    pub to: String,
    label: String,
    peer_eof: bool,
    /// On the heap so the futures that read stay small.
    read_buf: Box<[u8]>,
}

impl std::fmt::Debug for XmppStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XmppStream").field("label", &self.label).field("to", &self.to).finish_non_exhaustive()
    }
}

impl XmppStream {
    /// Opens a TCP connection to the configured c2s port. No XML is sent.
    pub async fn connect(cfg: Arc<Config>) -> Result<Self, Error> {
        let addr = (cfg.host.clone(), cfg.port);
        let tcp = timeout(cfg.timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| Error::Timeout(format!("TCP connect to {}:{}", cfg.host, cfg.port)))??;
        tcp.set_nodelay(true)?;
        Ok(Self::from_transport(cfg, Transport::Plain(tcp)))
    }

    /// Opens a TCP connection to an arbitrary host and port, for components.
    pub async fn connect_to(cfg: Arc<Config>, host: &str, port: u16) -> Result<Self, Error> {
        let tcp = timeout(cfg.timeout, TcpStream::connect((host, port)))
            .await
            .map_err(|_| Error::Timeout(format!("TCP connect to {host}:{port}")))??;
        tcp.set_nodelay(true)?;
        Ok(Self::from_transport(cfg, Transport::Plain(tcp)))
    }

    /// Opens a Direct TLS connection (XEP-0368) with ALPN `xmpp-client`.
    pub async fn connect_direct_tls(cfg: Arc<Config>, port: u16) -> Result<Self, Error> {
        let tcp = timeout(cfg.timeout, TcpStream::connect((cfg.host.clone(), port)))
            .await
            .map_err(|_| Error::Timeout(format!("TCP connect to {}:{port}", cfg.host)))??;
        tcp.set_nodelay(true)?;
        let opts = TlsOptions { alpn: vec![b"xmpp-client".to_vec()], ..TlsOptions::default() };
        let tls = Self::handshake(&cfg, tcp, &opts).await?;
        Ok(Self::from_transport(cfg, Transport::Tls(Box::new(tls))))
    }

    fn from_transport(cfg: Arc<Config>, io: Transport) -> Self {
        let n = crate::random_token(4);
        Self {
            io: Some(io),
            parser: StreamParser::new(),
            to: cfg.domain.clone(),
            cfg,
            header: None,
            features: None,
            label: n,
            peer_eof: false,
            read_buf: vec![0u8; 16 * 1024].into_boxed_slice(),
        }
    }

    async fn handshake(cfg: &Config, tcp: TcpStream, opts: &TlsOptions) -> Result<TlsStream<TcpStream>, Error> {
        let config = tls::client_config(cfg, opts).map_err(|e| Error::Tls(format!("{e:#}")))?;
        let name = tls::server_name(&cfg.domain).map_err(|e| Error::Tls(format!("{e:#}")))?;
        timeout(cfg.timeout, TlsConnector::from(config).connect(name, tcp))
            .await
            .map_err(|_| Error::Timeout("TLS handshake".into()))?
            .map_err(|e| Error::Tls(e.to_string()))
    }

    pub fn set_label(&mut self, label: impl Into<String>) {
        self.label = label.into();
    }

    pub fn is_tls(&self) -> bool {
        matches!(self.io, Some(Transport::Tls(_)))
    }

    /// The negotiated TLS protocol version, if TLS is active.
    pub fn tls_version(&self) -> Option<rustls::ProtocolVersion> {
        match &self.io {
            Some(Transport::Tls(s)) => s.get_ref().1.protocol_version(),
            _ => None,
        }
    }

    pub fn alpn(&self) -> Option<Vec<u8>> {
        match &self.io {
            Some(Transport::Tls(s)) => s.get_ref().1.alpn_protocol().map(<[u8]>::to_vec),
            _ => None,
        }
    }

    /// `tls-exporter` channel binding data (RFC 9266), TLS 1.3 only.
    pub fn tls_exporter(&self) -> Option<Vec<u8>> {
        match &self.io {
            Some(Transport::Tls(s)) => {
                let conn = s.get_ref().1;
                if conn.protocol_version() != Some(rustls::ProtocolVersion::TLSv1_3) {
                    return None;
                }
                conn.export_keying_material([0u8; 32], tls::EXPORTER_LABEL, None).ok().map(|k| k.to_vec())
            }
            _ => None,
        }
    }

    fn io(&mut self) -> Result<&mut Transport, Error> {
        self.io.as_mut().ok_or(Error::ConnectionClosed)
    }

    pub async fn send_raw(&mut self, data: impl AsRef<[u8]>) -> Result<(), Error> {
        let data = data.as_ref();
        if self.cfg.log_traffic {
            eprintln!("[{}] C: {}", self.label, String::from_utf8_lossy(data));
        }
        let io = self.io()?;
        io.write_all(data).await?;
        io.flush().await?;
        Ok(())
    }

    pub async fn send(&mut self, el: &Element) -> Result<(), Error> {
        self.send_raw(el.to_xml_in(ns::CLIENT)).await
    }

    /// Sends bytes in small pieces with pauses between them, to check that the
    /// server reassembles XML split across TCP segments.
    pub async fn send_fragmented(&mut self, data: &[u8], chunk: usize, pause: Duration) -> Result<(), Error> {
        for part in data.chunks(chunk.max(1)) {
            self.send_raw(part).await?;
            tokio::time::sleep(pause).await;
        }
        Ok(())
    }

    /// The standard initial stream header for `to`.
    pub fn initial_header(to: &str) -> String {
        format!(
            "<?xml version='1.0'?><stream:stream to='{}' version='1.0' xml:lang='en' \
             xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams'>",
            escape_attr(to)
        )
    }

    /// Next top-level item, waiting until `deadline`.
    pub async fn next_event_until(&mut self, deadline: Instant) -> Result<StreamEvent, Error> {
        loop {
            if let Some(ev) = self.parser.next_event()? {
                if self.cfg.log_traffic {
                    eprintln!("[{}] S: {ev:?}", self.label);
                }
                return Ok(ev);
            }
            if self.peer_eof {
                return Err(Error::ConnectionClosed);
            }
            let Some(io) = self.io.as_mut() else { return Err(Error::ConnectionClosed) };
            let n = match timeout_at(deadline, io.read(&mut self.read_buf)).await {
                Err(_) => return Err(Error::Timeout("data from server".into())),
                Ok(Ok(n)) => n,
                Ok(Err(e)) if is_disconnect(&e) => 0,
                Ok(Err(e)) => return Err(e.into()),
            };
            if n == 0 {
                self.peer_eof = true;
                continue;
            }
            self.parser.feed(&self.read_buf[..n]);
        }
    }

    pub async fn next_event(&mut self) -> Result<StreamEvent, Error> {
        let deadline = Instant::now() + self.cfg.timeout;
        self.next_event_until(deadline).await
    }

    /// Next top-level element. Stream errors and stream closure become errors.
    pub async fn next_element_until(&mut self, deadline: Instant) -> Result<Element, Error> {
        match self.next_event_until(deadline).await? {
            StreamEvent::Element(e) if e.is("error", ns::STREAM) => Err(Error::Stream(Box::new(StreamError::parse(&e)?))),
            StreamEvent::Element(e) => Ok(e),
            StreamEvent::Close => Err(Error::StreamClosed),
            StreamEvent::Header(h) => Err(Error::Protocol(format!("unexpected stream header mid-stream: {h:?}"))),
        }
    }

    pub async fn next_element(&mut self) -> Result<Element, Error> {
        let deadline = Instant::now() + self.cfg.timeout;
        self.next_element_until(deadline).await
    }

    /// Sends the standard header to the configured domain and reads the
    /// server's header and features.
    pub async fn open(&mut self) -> Result<(), Error> {
        let to = self.cfg.domain.clone();
        self.open_to(&to).await
    }

    pub async fn open_to(&mut self, to: &str) -> Result<(), Error> {
        self.to = to.to_owned();
        self.send_raw(Self::initial_header(to)).await?;
        self.read_header().await?;
        self.read_features().await
    }

    /// Reads the server's response stream header and checks the invariants
    /// every response header must satisfy.
    pub async fn read_header(&mut self) -> Result<&StreamHeader, Error> {
        let header = match self.next_event().await? {
            StreamEvent::Header(h) => h,
            StreamEvent::Close => return Err(Error::StreamClosed),
            StreamEvent::Element(e) => {
                return Err(Error::Protocol(format!("expected a stream header, got {e}")));
            }
        };
        if header.local_name != "stream" || header.element_ns != ns::STREAM {
            return Err(Error::Protocol(format!("response header is not <stream xmlns='{}'>: {header:?}", ns::STREAM)));
        }
        self.header = Some(header);
        Ok(self.header.as_ref().expect("just set"))
    }

    pub async fn read_features(&mut self) -> Result<(), Error> {
        let el = self.next_element().await?;
        if !el.is("features", ns::STREAM) {
            return Err(Error::Protocol(format!("expected <stream:features/>, got {el}")));
        }
        self.features = Some(el);
        Ok(())
    }

    pub fn feature(&self, name: &str, ns: &str) -> Option<&Element> {
        self.features.as_ref().and_then(|f| f.find(name, ns))
    }

    /// SASL mechanisms in the current features, in server order.
    pub fn mechanisms(&self) -> Vec<String> {
        self.feature("mechanisms", ns::SASL)
            .map(|m| m.find_all("mechanism", ns::SASL).map(|e| e.text_content().trim().to_owned()).collect())
            .unwrap_or_default()
    }

    /// Prepares for a stream restart: the parser forgets the old stream.
    pub fn reset_parser(&mut self) -> Result<(), Error> {
        if self.parser.buffered() > 0 {
            return Err(Error::Protocol("server sent data after the restart point, before the new stream header".into()));
        }
        self.parser.reset();
        Ok(())
    }

    /// Negotiates STARTTLS (RFC 6120 section 5) and reopens the stream.
    pub async fn starttls(&mut self) -> Result<(), Error> {
        self.starttls_with(&TlsOptions::default()).await
    }

    pub async fn starttls_with(&mut self, opts: &TlsOptions) -> Result<(), Error> {
        if self.feature("starttls", ns::TLS).is_none() {
            return Err(Error::Protocol(format!("server did not offer STARTTLS: {:?}", self.features)));
        }
        self.send_raw(format!("<starttls xmlns='{}'/>", ns::TLS)).await?;
        let reply = self.next_element().await?;
        if !reply.is("proceed", ns::TLS) {
            return Err(Error::Protocol(format!("expected <proceed/>, got {reply}")));
        }
        self.upgrade_tls(opts).await?;
        self.open().await
    }

    /// Performs the TLS handshake on the current TCP connection.
    pub async fn upgrade_tls(&mut self, opts: &TlsOptions) -> Result<(), Error> {
        self.reset_parser()?;
        let Some(Transport::Plain(tcp)) = self.io.take() else {
            return Err(Error::Protocol("TLS is already active".into()));
        };
        let tls = Self::handshake(&self.cfg, tcp, opts).await?;
        self.io = Some(Transport::Tls(Box::new(tls)));
        self.header = None;
        self.features = None;
        Ok(())
    }

    /// Reads until a stream error arrives, then checks that the server closes
    /// the stream and the connection as RFC 6120 section 4.9.1.1 requires.
    pub async fn expect_stream_error(&mut self) -> Result<StreamErrorReport, Error> {
        let deadline = Instant::now() + self.cfg.timeout;
        let mut preceding = Vec::new();
        let error = loop {
            match self.next_event_until(deadline).await {
                Ok(StreamEvent::Element(e)) if e.is("error", ns::STREAM) => break StreamError::parse(&e)?,
                Ok(StreamEvent::Element(e)) => preceding.push(e),
                Ok(StreamEvent::Header(h)) => self.header = Some(h),
                Ok(StreamEvent::Close) => {
                    return Err(Error::Protocol("server closed the stream without a stream error".into()));
                }
                Err(Error::ConnectionClosed) => {
                    return Err(Error::Protocol("server dropped the connection without sending a stream error".into()));
                }
                Err(Error::Timeout(_)) => {
                    let got: Vec<String> = preceding.iter().map(ToString::to_string).collect();
                    return Err(Error::Protocol(format!(
                        "expected a stream error within {:?}; server sent {got:?} and kept the stream open",
                        self.cfg.timeout
                    )));
                }
                Err(e) => return Err(e),
            }
        };
        let mut sent_close_tag = false;
        let mut deadline = deadline;
        let closed_connection = loop {
            match self.next_event_until(deadline).await {
                Ok(StreamEvent::Close) => {
                    sent_close_tag = true;
                    // RFC 6120 4.4: the closing party waits for our closing tag
                    // before terminating TCP, so send it and give it a full timeout.
                    let _ = self.send_raw("</stream:stream>").await;
                    deadline = Instant::now() + self.cfg.timeout;
                }
                Ok(other) => {
                    return Err(Error::Protocol(format!("server kept sending after a stream error: {other:?}")));
                }
                Err(Error::ConnectionClosed) => break true,
                Err(Error::Timeout(_)) => break false,
                Err(Error::Parse(crate::xml::ParseError::AfterClose)) => {
                    return Err(Error::Protocol("server sent data after closing its stream".into()));
                }
                Err(e) => return Err(e),
            }
        };
        Ok(StreamErrorReport { error, sent_close_tag, closed_connection, preceding })
    }

    /// Closes the stream politely and reports whether the server answered with
    /// its own closing tag before closing the connection.
    pub async fn close(&mut self) -> Result<bool, Error> {
        self.send_raw("</stream:stream>").await?;
        let deadline = Instant::now() + self.cfg.timeout;
        let mut replied = false;
        loop {
            match self.next_event_until(deadline).await {
                Ok(StreamEvent::Close) => replied = true,
                Ok(_) => {}
                Err(Error::ConnectionClosed) => break,
                Err(Error::Timeout(_)) => break,
                Err(e) => return Err(e),
            }
        }
        if let Some(io) = self.io.as_mut() {
            let _ = timeout(Duration::from_millis(200), io.shutdown()).await;
        }
        Ok(replied)
    }

    /// Drops the TCP connection without closing the stream, simulating a
    /// crashed client or a lost network.
    pub fn abort(mut self) {
        if let Some(io) = self.io.take() {
            let tcp = match io {
                Transport::Plain(t) => t,
                Transport::Tls(t) => t.into_inner().0,
            };
            // Linger 0 makes the kernel send RST instead of a clean FIN.
            let _ = tcp.set_zero_linger();
            drop(tcp);
        }
    }

    /// Waits until the server closes the TCP connection.
    pub async fn wait_closed(&mut self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        loop {
            match self.next_event_until(deadline).await {
                Err(Error::ConnectionClosed) => return true,
                Err(Error::Timeout(_)) => return false,
                Err(_) => return true,
                Ok(_) => {}
            }
        }
    }
}

fn is_disconnect(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionAborted
    )
}
