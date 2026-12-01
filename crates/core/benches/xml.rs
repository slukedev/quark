use std::future::Future;
use std::hint::black_box;
use std::io;
use std::pin::{pin, Pin};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use quark_core::xml::{StreamEvent, StreamReader};
use quark_core::{ns, Element};
use tokio::io::{AsyncRead, ReadBuf};

/// The c2s stanza limit (`limits.c2s_stanza_bytes` default).
const MAX_STANZA: u64 = 256 * 1024;

const STREAM_HEADER: &str = "<?xml version='1.0'?><stream:stream xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams' \
to='example.org' version='1.0' xml:lang='en'>";

fn chat() -> String {
    "<message xmlns='jabber:client' from='alice@example.org/phone' to='bob@example.org' type='chat' id='5b1f0c2e'>\
<body>Lunch at noon?</body></message>"
        .to_string()
}

/// What Conversations or Dino send with a typical one-to-one message, after the server added its
/// stanza-id and a delay from offline storage.
fn chat_extensions() -> String {
    "<message xmlns='jabber:client' from='alice@example.org/Conversations.Xk3a' to='bob@example.org' type='chat' \
id='b0a5e5f4-7d0e-4c5a-9f3e-2f1d3a9e8c71' xml:lang='en'>\
<body>Are we still on for tomorrow? I can bring the slides &amp; the projector.</body>\
<thread>e6b1d0f2-3c4a-4b7e-9a1d-0c2e5f7a9b3d</thread>\
<active xmlns='http://jabber.org/protocol/chatstates'/>\
<request xmlns='urn:xmpp:receipts'/>\
<markable xmlns='urn:xmpp:chat-markers:0'/>\
<origin-id xmlns='urn:xmpp:sid:0' id='b0a5e5f4-7d0e-4c5a-9f3e-2f1d3a9e8c71'/>\
<stanza-id xmlns='urn:xmpp:sid:0' by='bob@example.org' id='0f4e3c2b1a09'/>\
<delay xmlns='urn:xmpp:delay' from='example.org' stamp='2026-11-30T09:15:42.123Z'/>\
<store xmlns='urn:xmpp:hints'/>\
</message>"
        .to_string()
}

fn roster(items: usize) -> String {
    let mut s = String::from(
        "<iq xmlns='jabber:client' type='result' id='roster_1' to='alice@example.org/phone'><query xmlns='jabber:iq:roster' ver='ver1742'>",
    );
    for i in 0..items {
        let sub = ["both", "to", "from", "none"][i % 4];
        s.push_str(&format!(
            "<item jid='contact{i}@example{}.net' name='Contact Number {i}' subscription='{sub}'><group>Group {}</group></item>",
            i % 7,
            i % 5
        ));
    }
    s.push_str("</query></iq>");
    s
}

/// A message with a body of about `bytes` bytes: mostly ASCII prose with some escapes and
/// non-ASCII text, as a pasted log or long post would have.
fn big_body(bytes: usize) -> String {
    let line = "The quick brown fox jumps over the lazy dog & keeps <running> \"fast\"; Grüße, 日本語テキスト.\n";
    let mut esc = String::new();
    while esc.len() < bytes {
        quark_core::xml::escape_text(&mut esc, line);
    }
    format!("<message xmlns='jabber:client' from='alice@example.org/laptop' to='bob@example.org' type='chat' id='big1'><body>{esc}</body></message>")
}

fn inputs() -> Vec<(&'static str, String)> {
    vec![("chat", chat()), ("chat-extensions", chat_extensions()), ("roster-500", roster(500)), ("body-64KiB", big_body(64 * 1024))]
}

/// An endless stream: the header once, then the same stanza over and over, at most `chunk`
/// bytes per read, so each `next()` parses exactly one stanza with the reader's state kept warm.
struct Repeat {
    header: Vec<u8>,
    stanza: Vec<u8>,
    pos: usize,
    in_header: bool,
    chunk: usize,
}

impl AsyncRead for Repeat {
    fn poll_read(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let src = if this.in_header { &this.header } else { &this.stanza };
        let n = this.chunk.min(src.len() - this.pos).min(buf.remaining());
        buf.put_slice(&src[this.pos..this.pos + n]);
        this.pos += n;
        if this.pos == src.len() {
            this.pos = 0;
            this.in_header = false;
        }
        Poll::Ready(Ok(()))
    }
}

/// Runs a future that never waits (the reader above is always ready).
fn now<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(v) => v,
        Poll::Pending => panic!("the future should complete without waiting"),
    }
}

fn stream_reader(stanza: &str, chunk: usize) -> StreamReader<Repeat> {
    let src = Repeat { header: STREAM_HEADER.as_bytes().to_vec(), stanza: stanza.as_bytes().to_vec(), pos: 0, in_header: true, chunk };
    let mut r = StreamReader::new(src, MAX_STANZA);
    match now(r.next()).expect("a stream header") {
        Some(StreamEvent::Open { .. }) => r,
        other => panic!("expected the stream to open, got {other:?}"),
    }
}

fn next_stanza(r: &mut StreamReader<Repeat>) -> Element {
    match now(r.next()) {
        Ok(Some(StreamEvent::Stanza(el))) => el,
        other => panic!("expected a stanza, got {other:?}"),
    }
}

fn parse(c: &mut Criterion) {
    let mut g = c.benchmark_group("xml/parse");
    g.warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(2));
    for (name, xml) in inputs() {
        g.throughput(Throughput::Bytes(xml.len() as u64));
        g.bench_with_input(BenchmarkId::new(name, "document"), &xml, |b, xml| {
            b.iter(|| Element::parse(black_box(xml)).expect("valid XML"));
        });
        // Reads as large as the reader asks for (a fast sender), then 64-byte reads (small TCP
        // segments or a slow link), which stress resuming the parse mid-token.
        for (label, chunk) in [("stream", usize::MAX), ("stream-64B-reads", 64)] {
            let mut r = stream_reader(&xml, chunk);
            assert_eq!(next_stanza(&mut r), Element::parse(&xml).expect("valid XML"));
            g.bench_function(BenchmarkId::new(name, label), |b| b.iter(|| next_stanza(&mut r)));
        }
    }
    g.finish();
}

fn serialize(c: &mut Criterion) {
    let mut g = c.benchmark_group("xml/serialize");
    g.warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(2));
    for (name, xml) in inputs() {
        let el = Element::parse(&xml).expect("valid XML");
        g.throughput(Throughput::Bytes(el.to_xml().len() as u64));
        g.bench_with_input(BenchmarkId::new(name, "to_xml"), &el, |b, el| b.iter(|| black_box(el).to_xml()));
        g.bench_with_input(BenchmarkId::new(name, "to_stream_xml"), &el, |b, el| b.iter(|| black_box(el).to_stream_xml(ns::CLIENT)));
    }
    g.finish();
}

criterion_group!(benches, parse, serialize);
criterion_main!(benches);
