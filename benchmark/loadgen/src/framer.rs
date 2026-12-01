//! Cuts a client stream into top-level elements, and the few lookups the scenarios need.
//!
//! No DOM: building one for every stanza would make the load generator, not the server, the
//! bottleneck. The framer only counts tag depth (skipping quoted attribute values) and hands
//! back each complete element as bytes.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt};

/// What [`Framer::next`] returns.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    /// `<stream:stream ...>`, the opening tag on its own.
    Header(Vec<u8>),
    /// A complete top-level element.
    Element(Vec<u8>),
}

#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    /// `</stream:stream>`, or the connection closed.
    Closed,
}

impl From<io::Error> for FrameError {
    fn from(e: io::Error) -> Self {
        FrameError::Io(e)
    }
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "{e}"),
            FrameError::Closed => f.write_str("stream closed by server"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Framing state. The reader is passed to each call, so the same state can follow a stream
/// through STARTTLS and then into the read half of a split stream.
pub struct Framer {
    buf: Vec<u8>,
    start: usize,
    end: usize,
    scan: usize,
    elem: Option<usize>,
    depth: u32,
}

impl Default for Framer {
    fn default() -> Self {
        Self::new()
    }
}

impl Framer {
    pub fn new() -> Framer {
        Framer { buf: vec![0; 16 << 10], start: 0, end: 0, scan: 0, elem: None, depth: 0 }
    }

    /// Forgets everything: the start of a new stream (after STARTTLS or SASL).
    pub fn reset(&mut self) {
        (self.start, self.end, self.scan, self.elem, self.depth) = (0, 0, 0, None, 0);
    }

    async fn fill<R: AsyncRead + Unpin>(&mut self, r: &mut R) -> Result<(), FrameError> {
        let keep = self.elem.map_or(self.start, |e| e.min(self.start));
        if keep > 0 {
            self.buf.copy_within(keep..self.end, 0);
            self.end -= keep;
            self.start -= keep;
            self.scan -= keep;
            if let Some(e) = &mut self.elem {
                *e -= keep;
            }
        }
        if self.end == self.buf.len() {
            self.buf.resize(self.buf.len() * 2, 0);
        }
        let n = r.read(&mut self.buf[self.end..]).await?;
        if n == 0 {
            return Err(FrameError::Closed);
        }
        self.end += n;
        Ok(())
    }

    pub async fn next<R: AsyncRead + Unpin>(&mut self, r: &mut R) -> Result<Frame, FrameError> {
        loop {
            let Some(lt) = self.buf[self.scan..self.end].iter().position(|&c| c == b'<') else {
                self.scan = self.end;
                if self.elem.is_none() {
                    self.start = self.end; // whitespace keepalives between stanzas
                }
                self.fill(r).await?;
                continue;
            };
            let tag_start = self.scan + lt;
            let Some(gt) = tag_end(&self.buf[tag_start..self.end]) else {
                if self.elem.is_none() {
                    self.start = tag_start;
                }
                self.scan = tag_start;
                self.fill(r).await?;
                continue;
            };
            let end = tag_start + gt + 1;
            self.scan = end;
            let tag = &self.buf[tag_start..end];
            if tag.len() > 1 && (tag[1] == b'?' || tag[1] == b'!') {
                if self.elem.is_none() {
                    self.start = end;
                }
            } else if tag.len() > 1 && tag[1] == b'/' {
                self.depth = self.depth.saturating_sub(1);
                if self.depth == 0 {
                    return Err(FrameError::Closed);
                }
                if self.depth == 1 {
                    if let Some(e) = self.elem.take() {
                        self.start = end;
                        return Ok(Frame::Element(self.buf[e..end].to_vec()));
                    }
                }
            } else {
                let self_closing = tag[tag.len() - 2] == b'/';
                match self.depth {
                    0 => {
                        self.depth = 1;
                        self.start = end;
                        return Ok(Frame::Header(tag.to_vec()));
                    }
                    1 if self_closing => {
                        self.start = end;
                        return Ok(Frame::Element(tag.to_vec()));
                    }
                    1 => {
                        self.elem = Some(tag_start);
                        self.depth = 2;
                    }
                    _ if !self_closing => self.depth += 1,
                    _ => {}
                }
            }
        }
    }
}

/// The index of the `>` closing the tag at `b[0]`, skipping quoted attribute values.
pub fn tag_end(b: &[u8]) -> Option<usize> {
    let mut quote = 0u8;
    for (i, &c) in b.iter().enumerate().skip(1) {
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if c == b'"' || c == b'\'' {
            quote = c;
        } else if c == b'>' {
            return Some(i);
        }
    }
    None
}

/// The local name of the outermost element (`stream:features` is `features`).
pub fn name(b: &[u8]) -> &str {
    let end = b.iter().skip(1).position(|&c| c.is_ascii_whitespace() || c == b'>' || c == b'/').map_or(b.len(), |i| i + 1);
    let n = std::str::from_utf8(b.get(1..end).unwrap_or_default()).unwrap_or_default();
    n.rsplit(':').next().unwrap_or(n)
}

/// An attribute of the outermost tag, unescaped.
pub fn attr(b: &[u8], name: &str) -> Option<String> {
    let tag = &b[..tag_end(b)?];
    let pat = format!("{name}=");
    let mut from = 0;
    while let Some(i) = find(&tag[from..], pat.as_bytes()) {
        let p = from + i;
        let v = p + pat.len();
        if p > 0 && tag[p - 1].is_ascii_whitespace() && v < tag.len() {
            let q = tag[v];
            let rest = &tag[v + 1..];
            let k = rest.iter().position(|&c| c == q)?;
            return Some(unescape(std::str::from_utf8(&rest[..k]).ok()?));
        }
        from = p + 1;
    }
    None
}

/// The text of the first `<name>` child at any depth, unescaped. `Some("")` for an empty one.
pub fn child_text(b: &[u8], name: &str) -> Option<String> {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut from = 0;
    while let Some(i) = find(&b[from..], open.as_bytes()) {
        let at = from + i;
        let after = at + open.len();
        if matches!(b.get(after), Some(c) if *c == b'>' || *c == b'/' || c.is_ascii_whitespace()) {
            let e = at + tag_end(&b[at..])?;
            if b[e - 1] == b'/' {
                return Some(String::new());
            }
            let k = find(&b[e + 1..], close.as_bytes())?;
            return Some(unescape(std::str::from_utf8(&b[e + 1..e + 1 + k]).ok()?));
        }
        from = after;
    }
    None
}

/// The text of every `<name>` child, in order (the SASL mechanisms in stream features).
pub fn child_texts(b: &[u8], name: &str) -> Vec<String> {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = find(&b[from..], open.as_bytes()) {
        let at = from + i;
        let after = at + open.len();
        from = after;
        if !matches!(b.get(after), Some(c) if *c == b'>' || c.is_ascii_whitespace()) {
            continue; // <mechanisms> when looking for <mechanism>
        }
        let Some(e) = tag_end(&b[at..]).map(|e| at + e) else { break };
        let Some(k) = find(&b[e + 1..], close.as_bytes()) else { break };
        out.push(unescape(std::str::from_utf8(&b[e + 1..e + 1 + k]).unwrap_or_default()).trim().to_owned());
        from = e + 1 + k;
    }
    out
}

pub fn contains(b: &[u8], s: &str) -> bool {
    find(b, s.as_bytes()).is_some()
}

pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::ReadBuf;

    /// Hands out the input a few bytes at a time, as TCP may.
    struct Chunks {
        data: Vec<u8>,
        at: usize,
        size: usize,
    }

    impl AsyncRead for Chunks {
        fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            let n = self.size.min(self.data.len() - self.at).min(buf.remaining());
            let at = self.at;
            buf.put_slice(&self.data[at..at + n]);
            self.at += n;
            Poll::Ready(Ok(()))
        }
    }

    async fn frames(input: &str, size: usize) -> (Vec<Frame>, FrameError) {
        let mut r = Chunks { data: input.as_bytes().to_vec(), at: 0, size };
        let mut f = Framer::new();
        let mut out = Vec::new();
        loop {
            match f.next(&mut r).await {
                Ok(fr) => out.push(fr),
                Err(e) => return (out, e),
            }
        }
    }

    const STREAM: &str = "<?xml version='1.0'?><stream:stream xmlns='jabber:client' version='1.0'>\
        <stream:features><mechanisms xmlns='urn:ietf:params:xml:ns:xmpp-sasl'><mechanism>PLAIN</mechanism>\
        <mechanism>SCRAM-SHA-1</mechanism></mechanisms><sm xmlns='urn:xmpp:sm:3'/></stream:features> \n \
        <r xmlns='urn:xmpp:sm:3'/><message from='a@b/c' body='a > b'><body>x &lt; y</body><x><y/></x></message>\
        </stream:stream>";

    #[tokio::test]
    async fn framer_should_return_the_same_elements_whatever_the_read_size() {
        let (whole, _) = frames(STREAM, 1 << 20).await;
        for size in [1, 2, 3, 7, 64] {
            let (got, _) = frames(STREAM, size).await;
            assert_eq!(got, whole, "read size {size}");
        }
    }

    #[tokio::test]
    async fn framer_should_split_header_elements_and_end() {
        let (got, end) = frames(STREAM, 5).await;
        let names: Vec<&str> = got
            .iter()
            .map(|f| match f {
                Frame::Header(b) | Frame::Element(b) => name(b),
            })
            .collect();
        assert_eq!(names, ["stream", "features", "r", "message"]);
        assert!(matches!(got[0], Frame::Header(_)));
        assert!(matches!(end, FrameError::Closed));
    }

    #[tokio::test]
    async fn framer_should_keep_a_quoted_gt_inside_the_tag() {
        let (got, _) = frames(STREAM, 3).await;
        let Frame::Element(m) = &got[3] else { panic!("expected the message") };
        assert_eq!(attr(m, "body").as_deref(), Some("a > b"));
    }

    #[tokio::test]
    async fn framer_should_report_a_closed_connection_mid_stanza() {
        let (got, end) = frames("<stream:stream><message><body>half", 4).await;
        assert_eq!(got.len(), 1);
        assert!(matches!(end, FrameError::Closed));
    }

    #[test]
    fn lookups_should_read_attributes_text_and_lists() {
        let m = b"<message from=\"a@b/c\" type='chat' xfrom='no'><body>x &lt; y</body><bodyx>no</bodyx></message>";
        assert_eq!(attr(m, "from").as_deref(), Some("a@b/c"));
        assert_eq!(attr(m, "type").as_deref(), Some("chat"));
        assert_eq!(attr(m, "id"), None);
        assert_eq!(child_text(m, "body").as_deref(), Some("x < y"));
        assert_eq!(child_text(b"<iq><set><count/></set></iq>", "count").as_deref(), Some(""));
        let f = b"<features><mechanisms><mechanism>PLAIN</mechanism><mechanism> SCRAM-SHA-1 </mechanism></mechanisms></features>";
        assert_eq!(child_texts(f, "mechanism"), ["PLAIN", "SCRAM-SHA-1"]);
    }
}
