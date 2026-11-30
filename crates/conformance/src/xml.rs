//! A small XML element tree plus an incremental parser for XMPP streams.
//!
//! The parser is deliberately strict about the parts of XML that XMPP forbids
//! (RFC 6120 section 11.1), so the suite can flag a server that emits comments,
//! processing instructions, DTDs or undefined entities.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;

use crate::ns;

/// A namespace-resolved XML element.
#[derive(Clone, PartialEq, Eq)]
pub struct Element {
    name: String,
    ns: String,
    /// Attribute keys are the local name for unqualified attributes, `xml:lang`
    /// style names for the reserved `xml` prefix, and `{namespace}local` for any
    /// other qualified attribute.
    attrs: BTreeMap<String, String>,
    children: Vec<Node>,
}

/// A child of an [`Element`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Node {
    Element(Element),
    Text(String),
}

impl Element {
    pub fn new(name: impl Into<String>, ns: impl Into<String>) -> Self {
        Self { name: name.into(), ns: ns.into(), attrs: BTreeMap::new(), children: Vec::new() }
    }

    /// Builder: sets an attribute.
    #[must_use]
    pub fn attr(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.attrs.insert(key.into(), value.into());
        self
    }

    /// Builder: sets an attribute only when `value` is `Some`.
    #[must_use]
    pub fn attr_opt(self, key: impl Into<String>, value: Option<impl Into<String>>) -> Self {
        match value {
            Some(v) => self.attr(key, v),
            None => self,
        }
    }

    /// Builder: appends a child element.
    #[must_use]
    pub fn child(mut self, child: Element) -> Self {
        self.children.push(Node::Element(child));
        self
    }

    /// Builder: appends character data.
    #[must_use]
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.children.push(Node::Text(text.into()));
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn ns(&self) -> &str {
        &self.ns
    }

    pub fn is(&self, name: &str, ns: &str) -> bool {
        self.name == name && self.ns == ns
    }

    pub fn get_attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }

    pub fn attrs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.attrs.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn set_attr(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.attrs.insert(key.into(), value.into());
    }

    pub fn push_child(&mut self, child: Element) {
        self.children.push(Node::Element(child));
    }

    pub fn nodes(&self) -> &[Node] {
        &self.children
    }

    /// Child elements, skipping character data.
    pub fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|n| match n {
            Node::Element(e) => Some(e),
            Node::Text(_) => None,
        })
    }

    /// First child element with the given name and namespace.
    pub fn find(&self, name: &str, ns: &str) -> Option<&Element> {
        self.elements().find(|e| e.is(name, ns))
    }

    /// All child elements with the given name and namespace.
    pub fn find_all<'a>(&'a self, name: &'a str, ns: &'a str) -> impl Iterator<Item = &'a Element> {
        self.elements().filter(move |e| e.is(name, ns))
    }

    /// Concatenated direct character data.
    pub fn text_content(&self) -> String {
        self.children
            .iter()
            .filter_map(|n| match n {
                Node::Text(t) => Some(t.as_str()),
                Node::Element(_) => None,
            })
            .collect()
    }

    /// Text of the first matching child, if present.
    pub fn child_text(&self, name: &str, ns: &str) -> Option<String> {
        self.find(name, ns).map(Element::text_content)
    }

    /// Serializes the element as it would appear inside a parent whose default
    /// namespace is `parent_ns`. Stanzas inside a client stream use
    /// [`ns::CLIENT`]; pass `""` for a standalone document.
    pub fn to_xml_in(&self, parent_ns: &str) -> String {
        let mut out = String::new();
        self.write(&mut out, parent_ns);
        out
    }

    fn write(&self, out: &mut String, parent_ns: &str) {
        out.push('<');
        out.push_str(&self.name);
        if self.ns != parent_ns {
            let _ = write!(out, " xmlns='{}'", escape_attr(&self.ns));
        }
        let mut prefix_n = 0;
        for (k, v) in &self.attrs {
            if let Some(rest) = k.strip_prefix('{') {
                let (ans, local) = rest.split_once('}').unwrap_or(("", rest));
                let p = format!("a{prefix_n}");
                prefix_n += 1;
                let _ = write!(out, " xmlns:{p}='{}' {p}:{local}='{}'", escape_attr(ans), escape_attr(v));
            } else {
                let _ = write!(out, " {k}='{}'", escape_attr(v));
            }
        }
        if self.children.is_empty() {
            out.push_str("/>");
            return;
        }
        out.push('>');
        for child in &self.children {
            match child {
                Node::Element(e) => e.write(out, &self.ns),
                Node::Text(t) => out.push_str(&escape_text(t)),
            }
        }
        let _ = write!(out, "</{}>", self.name);
    }
}

impl fmt::Debug for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_xml_in(ns::CLIENT))
    }
}

impl fmt::Display for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_xml_in(ns::CLIENT))
    }
}

pub fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&apos;"),
            '"' => out.push_str("&quot;"),
            // Literal whitespace in attributes would be normalized away by the reader.
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            c => out.push(c),
        }
    }
    out
}

/// Attributes of a received stream header, with namespaces resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamHeader {
    /// The qualified element name as written, for example `stream:stream`.
    pub qname: String,
    /// The namespace the element name resolved to.
    pub element_ns: String,
    pub local_name: String,
    /// Default namespace declared on the header (the content namespace).
    pub default_ns: Option<String>,
    pub attrs: BTreeMap<String, String>,
    /// Whether an XML declaration preceded the header.
    pub had_xml_decl: bool,
}

impl StreamHeader {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }
    pub fn id(&self) -> Option<&str> {
        self.get("id")
    }
    pub fn from(&self) -> Option<&str> {
        self.get("from")
    }
    pub fn to(&self) -> Option<&str> {
        self.get("to")
    }
    pub fn version(&self) -> Option<&str> {
        self.get("version")
    }
}

/// Something read from the top level of an XML stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    Header(StreamHeader),
    Element(Element),
    /// The peer closed its stream with `</stream:stream>`.
    Close,
}

/// Why a stream could not be parsed. The `Restricted` variant records an
/// RFC 6120 section 11.1 violation by the peer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("peer sent restricted XML: {0}")]
    Restricted(&'static str),
    #[error("peer sent invalid UTF-8")]
    InvalidUtf8,
    #[error("peer sent malformed XML: {0}")]
    Malformed(String),
    #[error("data after the stream was closed")]
    AfterClose,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    BeforeHeader,
    Open,
    Closed,
}

/// Incremental parser for one direction of an XML stream.
///
/// Feed raw bytes with [`StreamParser::feed`] and pull complete top-level
/// items with [`StreamParser::next_event`]. Call [`StreamParser::reset`] on a
/// stream restart (after STARTTLS or SASL).
#[derive(Debug)]
pub struct StreamParser {
    buf: Vec<u8>,
    state: State,
    saw_xml_decl: bool,
    /// Namespace bindings in scope at stream level, prefix "" is the default.
    scope: BTreeMap<String, String>,
}

impl Default for StreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamParser {
    pub fn new() -> Self {
        Self { buf: Vec::new(), state: State::BeforeHeader, saw_xml_decl: false, scope: BTreeMap::new() }
    }

    /// Forgets stream state but keeps any buffered bytes. Bytes after a
    /// restart point belong to the new stream.
    pub fn reset(&mut self) {
        self.state = State::BeforeHeader;
        self.saw_xml_decl = false;
        self.scope.clear();
    }

    pub fn feed(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    /// Returns the next complete item, `Ok(None)` if more bytes are needed.
    pub fn next_event(&mut self) -> Result<Option<StreamEvent>, ParseError> {
        loop {
            let start = self.buf.iter().position(|b| !is_xml_ws(*b));
            let Some(start) = start else {
                self.buf.clear();
                return Ok(None);
            };
            if self.state == State::Closed {
                return Err(ParseError::AfterClose);
            }
            if self.buf[start] != b'<' {
                // Only whitespace is allowed between top-level elements.
                return Err(ParseError::Malformed(format!(
                    "unexpected character data at stream level: {:?}",
                    String::from_utf8_lossy(&self.buf[start..self.buf.len().min(start + 40)])
                )));
            }
            let rest = &self.buf[start..];
            if rest.len() < 2 {
                return Ok(None);
            }
            match rest[1] {
                b'?' => {
                    let Some(end) = find(rest, b"?>") else {
                        return Ok(None);
                    };
                    let is_decl = rest.len() >= 6 && &rest[..5] == b"<?xml" && is_xml_ws(rest[5]);
                    if !is_decl || self.state != State::BeforeHeader || self.saw_xml_decl {
                        return Err(ParseError::Restricted("processing instruction"));
                    }
                    self.saw_xml_decl = true;
                    self.buf.drain(..start + end + 2);
                }
                b'!' => {
                    if rest.len() < 4 {
                        return Ok(None);
                    }
                    if rest.starts_with(b"<!--") {
                        return Err(ParseError::Restricted("comment"));
                    }
                    if rest.len() < 9 {
                        return Ok(None);
                    }
                    if rest.starts_with(b"<!DOCTYPE") {
                        return Err(ParseError::Restricted("DTD"));
                    }
                    return Err(ParseError::Malformed("markup declaration at stream level".into()));
                }
                b'/' => {
                    let Some(end) = find_tag_end(rest, 0) else {
                        return Ok(None);
                    };
                    if self.state != State::Open {
                        return Err(ParseError::Malformed("closing tag before stream header".into()));
                    }
                    let tag = std::str::from_utf8(&rest[2..end]).map_err(|_| ParseError::InvalidUtf8)?.trim();
                    let (prefix, local) = split_qname(tag);
                    let resolved = self.scope.get(prefix).map(String::as_str).unwrap_or("");
                    if local != "stream" || resolved != ns::STREAM {
                        return Err(ParseError::Malformed(format!("unexpected closing tag </{tag}>")));
                    }
                    self.buf.drain(..start + end + 1);
                    self.state = State::Closed;
                    return Ok(Some(StreamEvent::Close));
                }
                _ => {
                    if self.state == State::BeforeHeader {
                        let Some(end) = find_tag_end(rest, 0) else {
                            return Ok(None);
                        };
                        let raw = std::str::from_utf8(&rest[..=end]).map_err(|_| ParseError::InvalidUtf8)?.to_owned();
                        let header = self.parse_header(&raw)?;
                        self.buf.drain(..start + end + 1);
                        self.state = State::Open;
                        return Ok(Some(StreamEvent::Header(header)));
                    }
                    let Some(end) = find_element_end(rest)? else {
                        return Ok(None);
                    };
                    let raw = std::str::from_utf8(&rest[..end]).map_err(|_| ParseError::InvalidUtf8)?.to_owned();
                    let element = parse_element(&raw, &self.scope)?;
                    self.buf.drain(..start + end);
                    return Ok(Some(StreamEvent::Element(element)));
                }
            }
        }
    }

    fn parse_header(&mut self, raw: &str) -> Result<StreamHeader, ParseError> {
        // Close the start tag so quick-xml sees a complete document.
        let doc = if raw.ends_with("/>") {
            return Err(ParseError::Malformed("self-closing stream header".into()));
        } else {
            raw.to_owned()
        };
        let mut reader = Reader::from_str(&doc);
        reader.config_mut().check_end_names = false;
        let ev = reader.read_event().map_err(|e| ParseError::Malformed(e.to_string()))?;
        let Event::Start(start) = ev else {
            return Err(ParseError::Malformed("stream header is not a start tag".into()));
        };
        let mut scope = BTreeMap::new();
        let raw_attrs = collect_attrs(&start)?;
        for (k, v) in &raw_attrs {
            if k == "xmlns" {
                scope.insert(String::new(), v.clone());
            } else if let Some(p) = k.strip_prefix("xmlns:") {
                scope.insert(p.to_owned(), v.clone());
            }
        }
        let qname = start.name().as_ref().to_owned();
        let (prefix, local) = split_qname(&qname);
        let element_ns = scope.get(prefix).cloned().unwrap_or_default();
        let mut attrs = BTreeMap::new();
        for (k, v) in raw_attrs {
            if k == "xmlns" || k.starts_with("xmlns:") {
                continue;
            }
            attrs.insert(k, v);
        }
        self.scope = scope;
        Ok(StreamHeader {
            local_name: local.to_owned(),
            element_ns,
            default_ns: self.scope.get("").cloned(),
            qname,
            attrs,
            had_xml_decl: self.saw_xml_decl,
        })
    }
}

fn is_xml_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Index of the `>` that ends the tag starting at `from`, honoring quotes.
fn find_tag_end(buf: &[u8], from: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, &b) in buf.iter().enumerate().skip(from + 1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(i),
                _ => {}
            },
        }
    }
    None
}

/// Length of the complete element starting at the beginning of `buf`.
fn find_element_end(buf: &[u8]) -> Result<Option<usize>, ParseError> {
    let mut depth: usize = 0;
    let mut i = 0;
    while i < buf.len() {
        if buf[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &buf[i..];
        if rest.len() < 2 {
            return Ok(None);
        }
        match rest[1] {
            b'!' => {
                if rest.len() < 4 {
                    return Ok(None);
                }
                if rest.starts_with(b"<!--") {
                    return Err(ParseError::Restricted("comment"));
                }
                if rest.len() < 9 {
                    return Ok(None);
                }
                if rest.starts_with(b"<![CDATA[") {
                    let Some(end) = find(rest, b"]]>") else {
                        return Ok(None);
                    };
                    i += end + 3;
                    continue;
                }
                if rest.starts_with(b"<!DOCTYPE") || rest.starts_with(b"<!ENTITY") {
                    return Err(ParseError::Restricted("DTD"));
                }
                return Err(ParseError::Malformed("unexpected markup declaration".into()));
            }
            b'?' => return Err(ParseError::Restricted("processing instruction")),
            b'/' => {
                let Some(end) = find_tag_end(rest, 0) else {
                    return Ok(None);
                };
                depth = depth.checked_sub(1).ok_or_else(|| ParseError::Malformed("unbalanced closing tag".into()))?;
                i += end + 1;
                if depth == 0 {
                    return Ok(Some(i));
                }
            }
            _ => {
                let Some(end) = find_tag_end(rest, 0) else {
                    return Ok(None);
                };
                let self_closing = end > 0 && rest[end - 1] == b'/';
                i += end + 1;
                if !self_closing {
                    depth += 1;
                } else if depth == 0 {
                    return Ok(Some(i));
                }
            }
        }
    }
    Ok(None)
}

fn split_qname(q: &str) -> (&str, &str) {
    match q.split_once(':') {
        Some((p, l)) => (p, l),
        None => ("", q),
    }
}

fn collect_attrs(start: &BytesStart<'_>) -> Result<Vec<(String, String)>, ParseError> {
    let mut out = Vec::new();
    for a in start.attributes() {
        let a = a.map_err(|e| ParseError::Malformed(e.to_string()))?;
        let key = a.key.as_ref().to_owned();
        let value = a.normalized_value(XmlVersion::Implicit1_0).map_err(|e| map_value_err(&e.to_string()))?.into_owned();
        if out.iter().any(|(k, _): &(String, String)| *k == key) {
            return Err(ParseError::Malformed(format!("duplicate attribute {key}")));
        }
        out.push((key, value));
    }
    Ok(out)
}

fn map_value_err(msg: &str) -> ParseError {
    if msg.contains("entity") || msg.contains("Entity") {
        ParseError::Restricted("entity reference")
    } else {
        ParseError::Malformed(msg.to_owned())
    }
}

fn resolve_entity(name: &str) -> Result<char, ParseError> {
    Ok(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        _ => {
            if let Some(num) = name.strip_prefix('#') {
                let code = if let Some(hex) = num.strip_prefix('x') { u32::from_str_radix(hex, 16) } else { num.parse() }
                    .map_err(|_| ParseError::Malformed(format!("bad character reference &{name};")))?;
                return char::from_u32(code)
                    .filter(|c| is_xml_char(*c))
                    .ok_or_else(|| ParseError::Malformed(format!("invalid character &{name};")));
            }
            return Err(ParseError::Restricted("entity reference"));
        }
    })
}

/// The XML 1.0 `Char` production.
pub fn is_xml_char(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{A}' | '\u{D}' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

/// Parses one complete element in the namespace context of the stream.
fn parse_element(raw: &str, stream_scope: &BTreeMap<String, String>) -> Result<Element, ParseError> {
    if let Some(bad) = raw.chars().find(|c| !is_xml_char(*c)) {
        return Err(ParseError::Malformed(format!("illegal XML character U+{:04X}", bad as u32)));
    }
    let mut reader = Reader::from_str(raw);
    reader.config_mut().check_end_names = true;
    let mut scopes: Vec<BTreeMap<String, String>> = vec![stream_scope.clone()];
    let mut stack: Vec<Element> = Vec::new();
    loop {
        let ev = reader.read_event().map_err(|e| ParseError::Malformed(e.to_string()))?;
        match ev {
            Event::Start(s) => {
                let (el, scope) = open_element(&s, scopes.last().expect("scope"))?;
                scopes.push(scope);
                stack.push(el);
            }
            Event::Empty(s) => {
                let (el, _) = open_element(&s, scopes.last().expect("scope"))?;
                if let Some(parent) = stack.last_mut() {
                    parent.push_child(el);
                } else {
                    return Ok(el);
                }
            }
            Event::End(_) => {
                scopes.pop();
                let el = stack.pop().ok_or_else(|| ParseError::Malformed("unbalanced end".into()))?;
                match stack.last_mut() {
                    Some(parent) => parent.push_child(el),
                    None => return Ok(el),
                }
            }
            Event::Text(t) => {
                let s = t.xml10_content();
                push_text(&mut stack, &s)?;
            }
            Event::CData(t) => {
                let s = t.xml10_content();
                push_text(&mut stack, &s)?;
            }
            Event::GeneralRef(r) => {
                let name = r.as_ref();
                let c = resolve_entity(name)?;
                push_text(&mut stack, c.encode_utf8(&mut [0u8; 4]))?;
            }
            Event::Comment(_) => return Err(ParseError::Restricted("comment")),
            Event::PI(_) | Event::Decl(_) => {
                return Err(ParseError::Restricted("processing instruction"));
            }
            Event::DocType(_) => return Err(ParseError::Restricted("DTD")),
            Event::Eof => return Err(ParseError::Malformed("truncated element".into())),
        }
    }
}

fn push_text(stack: &mut [Element], s: &str) -> Result<(), ParseError> {
    let Some(top) = stack.last_mut() else {
        if s.trim().is_empty() {
            return Ok(());
        }
        return Err(ParseError::Malformed("text outside element".into()));
    };
    if let Some(Node::Text(prev)) = top.children.last_mut() {
        prev.push_str(s);
    } else if !s.is_empty() {
        top.children.push(Node::Text(s.to_owned()));
    }
    Ok(())
}

fn open_element(s: &BytesStart<'_>, parent_scope: &BTreeMap<String, String>) -> Result<(Element, BTreeMap<String, String>), ParseError> {
    let raw_attrs = collect_attrs(s)?;
    let mut scope = parent_scope.clone();
    for (k, v) in &raw_attrs {
        if k == "xmlns" {
            scope.insert(String::new(), v.clone());
        } else if let Some(p) = k.strip_prefix("xmlns:") {
            if v.is_empty() {
                return Err(ParseError::Malformed(format!("empty namespace for prefix {p}")));
            }
            scope.insert(p.to_owned(), v.clone());
        }
    }
    let name = s.name();
    let (prefix, local) = split_qname(name.as_ref());
    let ns = if prefix.is_empty() {
        scope.get("").cloned().unwrap_or_default()
    } else {
        scope.get(prefix).cloned().ok_or_else(|| ParseError::Malformed(format!("unbound prefix {prefix}")))?
    };
    let mut el = Element::new(local, ns);
    for (k, v) in raw_attrs {
        if k == "xmlns" || k.starts_with("xmlns:") {
            continue;
        }
        let (p, l) = split_qname(&k);
        let key = if p.is_empty() || p == "xml" {
            k.clone()
        } else {
            let ans = scope.get(p).ok_or_else(|| ParseError::Malformed(format!("unbound attribute prefix {p}")))?;
            format!("{{{ans}}}{l}")
        };
        el.attrs.insert(key, v);
    }
    Ok((el, scope))
}

/// Parses a standalone XML fragment, mainly for tests and fixtures.
pub fn parse_fragment(raw: &str) -> Result<Element, ParseError> {
    parse_element(raw, &BTreeMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_stream(p: &mut StreamParser) -> StreamHeader {
        p.feed(
            b"<?xml version='1.0'?><stream:stream xmlns='jabber:client' \
              xmlns:stream='http://etherx.jabber.org/streams' id='abc' from='example.com' version='1.0'>",
        );
        match p.next_event().unwrap() {
            Some(StreamEvent::Header(h)) => h,
            other => panic!("expected header, got {other:?}"),
        }
    }

    #[test]
    fn header_resolves_stream_namespace_and_content_namespace() {
        let mut p = StreamParser::new();
        let h = open_stream(&mut p);
        assert_eq!(
            (h.local_name.as_str(), h.element_ns.as_str(), h.default_ns.as_deref(), h.id(), h.had_xml_decl),
            ("stream", ns::STREAM, Some(ns::CLIENT), Some("abc"), true)
        );
    }

    #[test]
    fn element_split_across_every_byte_boundary_parses_identically() {
        let stanza = "<message to='a@b' type='chat'><body>x &amp; y &#x263A; <![CDATA[<raw>]]></body>\
                      <x xmlns='urn:x' xmlns:p='urn:p' p:attr='v'><y/></x></message>";
        let mut whole = StreamParser::new();
        open_stream(&mut whole);
        whole.feed(stanza.as_bytes());
        let expected = whole.next_event().unwrap().unwrap();

        for split in 1..stanza.len() {
            let mut p = StreamParser::new();
            open_stream(&mut p);
            p.feed(&stanza.as_bytes()[..split]);
            assert_eq!(p.next_event().unwrap(), None, "split at {split}");
            p.feed(&stanza.as_bytes()[split..]);
            assert_eq!(p.next_event().unwrap().as_ref(), Some(&expected), "split at {split}");
        }
        let StreamEvent::Element(m) = expected else { panic!() };
        let body = m.find("body", ns::CLIENT).unwrap();
        assert_eq!(body.text_content(), "x & y \u{263A} <raw>");
        let x = m.find("x", "urn:x").unwrap();
        assert_eq!(x.get_attr("{urn:p}attr"), Some("v"));
        assert!(x.find("y", "urn:x").is_some());
    }

    #[test]
    fn quoted_angle_brackets_do_not_end_tags() {
        let mut p = StreamParser::new();
        open_stream(&mut p);
        p.feed(b"<message id='a>b' to=\"c/d>e\"><body>1 > 0</body></message>");
        let Some(StreamEvent::Element(m)) = p.next_event().unwrap() else { panic!() };
        assert_eq!((m.get_attr("id"), m.get_attr("to")), (Some("a>b"), Some("c/d>e")));
    }

    #[test]
    fn multiple_elements_and_close_in_one_read() {
        let mut p = StreamParser::new();
        open_stream(&mut p);
        p.feed(b" <a/>\n<b></b> </stream:stream>");
        let names: Vec<_> = std::iter::from_fn(|| p.next_event().unwrap())
            .map(|e| match e {
                StreamEvent::Element(e) => e.name().to_owned(),
                StreamEvent::Close => "close".into(),
                StreamEvent::Header(_) => "header".into(),
            })
            .collect();
        assert_eq!(names, ["a", "b", "close"]);
    }

    #[test]
    fn restricted_xml_from_peer_is_reported() {
        for (input, what) in [
            (&b"<!-- hi -->"[..], "comment"),
            (b"<message><!-- hi --></message>", "comment"),
            (b"<?pi data?>", "processing instruction"),
            (b"<message><?pi x?></message>", "processing instruction"),
            (b"<!DOCTYPE foo>", "DTD"),
            (b"<message><body>&custom;</body></message>", "entity reference"),
        ] {
            let mut p = StreamParser::new();
            open_stream(&mut p);
            p.feed(input);
            assert_eq!(p.next_event(), Err(ParseError::Restricted(what)), "{:?}", String::from_utf8_lossy(input));
        }
    }

    #[test]
    fn malformed_input_is_rejected() {
        for input in [&b"<a><b></a></b>"[..], b"<a x='1' x='2'/>", b"<p:a/>", b"text at stream level", b"<a>\x01</a>"] {
            let mut p = StreamParser::new();
            open_stream(&mut p);
            p.feed(input);
            assert!(matches!(p.next_event(), Err(ParseError::Malformed(_))), "{:?}", String::from_utf8_lossy(input));
        }
        let mut p = StreamParser::new();
        open_stream(&mut p);
        p.feed(b"<a>\xff\xfe</a>");
        assert_eq!(p.next_event(), Err(ParseError::InvalidUtf8));
    }

    #[test]
    fn restart_accepts_a_second_header() {
        let mut p = StreamParser::new();
        open_stream(&mut p);
        p.reset();
        let h = open_stream(&mut p);
        assert_eq!(h.id(), Some("abc"));
    }

    #[test]
    fn serialization_round_trips_through_the_parser() {
        let el = Element::new("iq", ns::CLIENT).attr("id", "q'\"<&>\t\n").attr("xml:lang", "en").child(
            Element::new("query", "urn:test").attr("{urn:other}flag", "1").text("a < b & c\r\n").child(Element::new("inner", "urn:test")),
        );
        let xml = el.to_xml_in(ns::CLIENT);
        let mut scope = BTreeMap::new();
        scope.insert(String::new(), ns::CLIENT.to_owned());
        assert_eq!(parse_element(&xml, &scope).unwrap(), el);
    }
}
