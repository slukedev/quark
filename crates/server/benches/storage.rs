mod common;

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{jid, Client, DOMAIN};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use quark::accounts::{keys_for, Imported, Role, ScramHash};
use quark::modules::mam;
use quark::router::from_client;
use quark::server::Server;
use quark_core::{Element, Jid};
use tokio::runtime::Runtime;

const ARCHIVE_SIZE: usize = 10_000;
const CONTACTS: usize = 10;
const ROSTER_SIZE: usize = 200;
const ACCOUNTS: usize = 1_000;

struct Bench {
    rt: Runtime,
    srv: Arc<Server>,
    _dir: tempfile::TempDir,
}

fn setup() -> Bench {
    let rt = common::runtime();
    let dir = tempfile::tempdir().expect("a temporary directory");
    let srv = common::server(dir.path());
    rt.block_on(common::create_accounts(&srv, &["alice", "bob"]));
    Bench { rt, srv, _dir: dir }
}

fn chat(from: &str, to: &str, body: &str) -> Element {
    Element::parse(&format!(
        "<message xmlns='jabber:client' from='{from}' to='{to}' type='chat' id='x'><body>{body}</body>\
<active xmlns='http://jabber.org/protocol/chatstates'/><markable xmlns='urn:xmpp:chat-markers:0'/></message>"
    ))
    .expect("valid XML")
}

fn body(i: usize) -> String {
    // One message in ten mentions the projector, for the full-text search.
    let topic = if i.is_multiple_of(10) { "the projector" } else { ["lunch", "the release", "the weekend", "travel plans"][i % 4] };
    format!("Message {i}: shall we talk about {topic} later today?")
}

fn mam_iq(query: &str) -> Element {
    Element::parse(&format!(
        "<iq xmlns='jabber:client' type='set' id='q1' from='alice@a.test/phone'><query xmlns='urn:xmpp:mam:2' queryid='f27'>{query}</query></iq>"
    ))
    .expect("valid XML")
}

fn form(field: &str, value: &str) -> String {
    format!(
        "<x xmlns='jabber:x:data' type='submit'><field var='FORM_TYPE' type='hidden'><value>urn:xmpp:mam:2</value></field>\
<field var='{field}'><value>{value}</value></field></x>"
    )
}

fn archive(c: &mut Criterion) {
    let Bench { rt, srv, _dir } = setup();
    let alice = jid("alice@a.test");
    let contacts: Vec<Jid> = (0..CONTACTS).map(|i| jid(&format!("contact{i}@example.net/phone"))).collect();
    let ids: Vec<String> = rt.block_on(async {
        let mut ids = Vec::with_capacity(ARCHIVE_SIZE);
        for i in 0..ARCHIVE_SIZE {
            let with = &contacts[i % CONTACTS];
            let msg = chat(&with.to_string(), "alice@a.test", &body(i));
            ids.push(mam::store(&srv, &alice, with, &msg).await.expect("archiving a message"));
        }
        mam::settle(&srv).await;
        ids
    });

    let mut g = c.benchmark_group("mam");
    g.warm_up_time(Duration::from_secs(1)).measurement_time(Duration::from_secs(3));

    // Batched by the archive writer; waiting for it at the end puts the commit in the time.
    let bob = jid("bob@a.test");
    let msg = chat("contact0@example.net/phone", "bob@a.test", &body(1));
    g.throughput(Throughput::Elements(1));
    g.bench_function("store/chat", |b| {
        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    mam::store(&srv, &bob, &contacts[0], &msg).await.expect("archiving a message");
                }
                mam::settle(&srv).await;
                start.elapsed()
            })
        })
    });

    let page = "<set xmlns='http://jabber.org/protocol/rsm'><max>50</max><before/></set>";
    let queries = [
        ("last-50", page.to_string()),
        ("with-contact-last-50", format!("{}{page}", form("with", "contact3@example.net"))),
        ("fulltext-last-50", format!("{}{page}", form("{urn:xmpp:fulltext:0}fulltext", "projector"))),
        ("after-id-50", format!("<set xmlns='http://jabber.org/protocol/rsm'><max>50</max><after>{}</after></set>", ids[ARCHIVE_SIZE / 2])),
    ];
    let mut client = Client::connect(&srv, "alice@a.test/phone", false);
    let me = client.handle.jid.clone();
    g.throughput(Throughput::Elements(50));
    for (name, q) in queries {
        let iq = mam_iq(&q);
        let run = || async {
            mam::query(&srv, &alice, &iq, &me).await.expect("a MAM query");
        };
        rt.block_on(run());
        let got = client.drain();
        assert_eq!(got.len(), 51, "{name}: 50 results and the final IQ");
        assert_eq!(got.last().map(Element::name), Some("iq"));
        g.bench_function(BenchmarkId::new(format!("query/{name}"), format!("of-{ARCHIVE_SIZE}")), |b| {
            b.iter_custom(|iters| {
                rt.block_on(async {
                    let start = Instant::now();
                    for _ in 0..iters {
                        run().await;
                        black_box(client.drain());
                    }
                    start.elapsed()
                })
            })
        });
    }
    g.finish();
}

fn roster(c: &mut Criterion) {
    let Bench { rt, srv, _dir } = setup();
    let host = common::host(&srv);
    let mut client = Client::connect(&srv, "alice@a.test/phone", false);
    let me = client.handle.clone();
    rt.block_on(async {
        for i in 0..ROSTER_SIZE {
            let set = Element::parse(&format!(
                "<iq xmlns='jabber:client' type='set' id='s{i}'><query xmlns='jabber:iq:roster'>\
<item jid='contact{i}@example.net' name='Contact {i}'><group>Group {}</group></item></query></iq>",
                i % 5
            ))
            .expect("valid XML");
            from_client(&srv, &host, &me, set).await;
            client.drain();
        }
    });
    let get = Element::parse("<iq xmlns='jabber:client' type='get' id='r1'><query xmlns='jabber:iq:roster'/></iq>").expect("valid XML");
    rt.block_on(from_client(&srv, &host, &me, get.clone()));
    let reply = client.drain();
    let items = reply.first().and_then(|r| r.get_child("query", quark_core::ns::ROSTER)).map_or(0, |q| q.children().count());
    assert_eq!(items, ROSTER_SIZE, "the roster comes back whole");

    let mut g = c.benchmark_group("roster");
    g.warm_up_time(Duration::from_secs(1)).measurement_time(Duration::from_secs(3));
    g.bench_function(BenchmarkId::new("get", format!("{ROSTER_SIZE}-items")), |b| {
        b.iter_custom(|iters| {
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..iters {
                    from_client(&srv, &host, &me, get.clone()).await;
                    black_box(client.drain());
                }
                start.elapsed()
            })
        })
    });
    g.finish();
}

fn accounts(c: &mut Criterion) {
    let Bench { rt, srv, _dir } = setup();
    // One key derivation shared by every account: the lookups don't care whose keys they are.
    let keys = keys_for("correct-horse-battery");
    let imported = Imported { role: Role::Member, enabled: true, created: None };
    rt.block_on(async {
        for i in 0..ACCOUNTS {
            srv.accounts.create_with_keys(DOMAIN, &format!("user{i}"), &keys, &imported).await.expect("creating a bench account");
        }
        // The first call loads every username into memory.
        srv.accounts.exists(DOMAIN, "user0").await.expect("an account lookup");
    });

    let mut g = c.benchmark_group("accounts");
    g.warm_up_time(Duration::from_secs(1)).measurement_time(Duration::from_secs(2));
    let n = format!("of-{ACCOUNTS}");
    g.bench_function(BenchmarkId::new("exists", &n), |b| {
        b.to_async(&rt).iter(|| async { srv.accounts.exists(DOMAIN, black_box("user500")).await.expect("an account lookup") })
    });
    g.bench_function(BenchmarkId::new("scram-keys", &n), |b| {
        b.to_async(&rt).iter(|| async {
            srv.accounts.scram(DOMAIN, black_box("user500"), ScramHash::Sha256).await.expect("an account lookup").expect("an account")
        })
    });
    g.bench_function(BenchmarkId::new("info", &n), |b| {
        b.to_async(&rt)
            .iter(|| async { srv.accounts.info(DOMAIN, black_box("user500")).await.expect("an account lookup").expect("an account") })
    });
    g.finish();
}

criterion_group!(benches, archive, roster, accounts);
criterion_main!(benches);
