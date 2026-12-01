use std::hint::black_box;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion};
use quark_core::stanza::{chat_message, delay, error_reply, iq_result, iq_result_with, jid_attr};
use quark_core::{ns, Element, StanzaError};

fn parse(xml: &str) -> Element {
    Element::parse(xml).expect("valid XML")
}

fn replies(c: &mut Criterion) {
    let mut g = c.benchmark_group("stanza");
    g.warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(2));

    let iq = parse(
        "<iq xmlns='jabber:client' type='get' id='disco1' from='alice@example.org/phone' to='bob@example.org'>\
<query xmlns='http://jabber.org/protocol/disco#info' node='http://conversations.im#abc='/></iq>",
    );
    let msg = parse(
        "<message xmlns='jabber:client' type='chat' id='m1' from='alice@example.org/phone' to='nobody@example.org'>\
<body>Hello?</body><thread>t1</thread><active xmlns='http://jabber.org/protocol/chatstates'/>\
<request xmlns='urn:xmpp:receipts'/></message>",
    );
    let err = StanzaError::service_unavailable().with_text("No such account.").by("example.org");
    g.bench_function("error_reply/iq", |b| b.iter(|| error_reply(black_box(&iq), black_box(&err))));
    g.bench_function("error_reply/message", |b| b.iter(|| error_reply(black_box(&msg), black_box(&err))));

    let bounced = error_reply(&msg, &err).expect("messages get error replies");
    g.bench_function("StanzaError::from_stanza", |b| b.iter(|| StanzaError::from_stanza(black_box(&bounced))));

    g.bench_function("iq_result/empty", |b| b.iter(|| iq_result(black_box(&iq))));
    let payload = Element::new("query", ns::DISCO_INFO)
        .child(Element::new("identity", ns::DISCO_INFO).attr_set("category", "account").attr_set("type", "registered"));
    g.bench_function("iq_result/with-payload", |b| b.iter(|| iq_result_with(black_box(&iq), payload.clone())));

    g.bench_function("jid_attr/full", |b| b.iter(|| jid_attr(black_box(&msg), "from")));
    g.bench_function("chat_message", |b| {
        b.iter(|| chat_message(black_box("alice@example.org/phone"), black_box("bob@example.org"), "chat", black_box("Lunch at noon?")))
    });
    g.bench_function("delay", |b| b.iter(|| delay(black_box("example.org"), black_box(1_796_029_342_123))));
    g.finish();
}

criterion_group!(benches, replies);
criterion_main!(benches);
