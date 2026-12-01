mod common;

use std::time::{Duration, Instant};

use common::Client;
use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use quark::modules::mam;
use quark::router::from_client;
use quark_core::Element;

fn stanza(xml: &str) -> Element {
    Element::parse(xml).expect("valid XML")
}

struct Case {
    name: &'static str,
    /// Which of the clients sends it.
    from: usize,
    stanza: Element,
    /// Stanzas the clients below should get for each one sent (deliveries, carbons, replies).
    expect: usize,
}

fn route(c: &mut Criterion) {
    let rt = common::runtime();
    let dir = tempfile::tempdir().expect("a temporary directory");
    let srv = common::server(dir.path());
    let host = common::host(&srv);
    rt.block_on(common::create_accounts(&srv, &["alice", "bob", "carol", "dave"]));

    let mut clients = [
        Client::connect(&srv, "alice@a.test/phone", false),
        Client::connect(&srv, "bob@a.test/laptop", false),
        Client::connect(&srv, "carol@a.test/laptop", true),
        Client::connect(&srv, "carol@a.test/phone", true),
        Client::connect(&srv, "dave@a.test/phone", true),
        Client::connect(&srv, "dave@a.test/laptop", true),
    ];

    let cases = [
        // Archived for both accounts, delivered to the one session.
        Case {
            name: "message/full-jid",
            from: 0,
            stanza: stanza("<message xmlns='jabber:client' to='bob@a.test/laptop' type='chat' id='m1'><body>Lunch at noon?</body></message>"),
            expect: 1,
        },
        // Every device of the recipient gets it, and the sender's other device a sent carbon.
        Case {
            name: "message/bare-jid-2-devices-carbons",
            from: 2,
            stanza: stanza(
                "<message xmlns='jabber:client' to='dave@a.test' type='chat' id='m2'><body>Lunch at noon?</body>\
<active xmlns='http://jabber.org/protocol/chatstates'/><request xmlns='urn:xmpp:receipts'/>\
<markable xmlns='urn:xmpp:chat-markers:0'/><origin-id xmlns='urn:xmpp:sid:0' id='m2'/></message>",
            ),
            expect: 3,
        },
        // Not archived: routing and delivery alone.
        Case {
            name: "message/chat-state",
            from: 0,
            stanza: stanza(
                "<message xmlns='jabber:client' to='bob@a.test/laptop' type='chat' id='m3'><composing xmlns='http://jabber.org/protocol/chatstates'/></message>",
            ),
            expect: 1,
        },
        Case {
            name: "message/unknown-user-bounce",
            from: 0,
            stanza: stanza("<message xmlns='jabber:client' to='nobody@a.test' type='chat' id='m4'><body>Anyone there?</body></message>"),
            expect: 1,
        },
        Case {
            name: "iq/ping-server",
            from: 0,
            stanza: stanza("<iq xmlns='jabber:client' to='a.test' type='get' id='p1'><ping xmlns='urn:xmpp:ping'/></iq>"),
            expect: 1,
        },
    ];

    let mut g = c.benchmark_group("route");
    g.warm_up_time(Duration::from_secs(1)).measurement_time(Duration::from_secs(3)).throughput(Throughput::Elements(1));
    for case in &cases {
        let sender = clients[case.from].handle.clone();
        let got = rt.block_on(async {
            from_client(&srv, &host, &sender, case.stanza.clone()).await;
            mam::settle(&srv).await;
            clients.iter_mut().map(Client::drain_count).sum::<usize>()
        });
        assert_eq!(got, case.expect, "{}: stanzas delivered", case.name);
        // Waits for the archive writer at the end, so its cost is in the time per message.
        g.bench_function(case.name, |b| {
            b.iter_custom(|iters| {
                rt.block_on(async {
                    let start = Instant::now();
                    for _ in 0..iters {
                        from_client(&srv, &host, &sender, case.stanza.clone()).await;
                        for c in clients.iter_mut() {
                            c.drain();
                        }
                    }
                    mam::settle(&srv).await;
                    start.elapsed()
                })
            })
        });
    }
    g.finish();
}

criterion_group!(benches, route);
criterion_main!(benches);
