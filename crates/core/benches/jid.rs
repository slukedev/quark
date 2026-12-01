use std::collections::HashMap;
use std::hint::black_box;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use quark_core::Jid;

/// ASCII lowercase takes the fast path; mixed case and non-ASCII go through stringprep.
const CASES: [(&str, &str); 7] = [
    ("domain", "example.org"),
    ("bare", "alice@example.org"),
    ("full", "alice@example.org/Conversations.Xk3a"),
    ("full-mixed-case", "Alice@Example.ORG/Phone"),
    ("full-non-ascii", "Ålice@Exämple.org/Phöne"),
    ("full-cjk", "李小龙@例子.测试/手机"),
    ("full-long-resource", "alice@example.org/gajim.5f3a9c1e-7b2d-4e6f-8a0b-1c3d5e7f9a2b"),
];

fn parse(c: &mut Criterion) {
    let mut g = c.benchmark_group("jid/parse");
    g.warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(2));
    for (name, s) in CASES {
        Jid::parse(s).expect("a valid JID");
        g.bench_with_input(BenchmarkId::from_parameter(name), s, |b, s| b.iter(|| Jid::parse(black_box(s))));
    }
    g.finish();
}

fn ops(c: &mut Criterion) {
    let mut g = c.benchmark_group("jid/ops");
    g.warm_up_time(Duration::from_millis(500)).measurement_time(Duration::from_secs(2));
    let full = Jid::parse("alice@example.org/Conversations.Xk3a").expect("a valid JID");
    let same = full.clone();
    let other = Jid::parse("alice@example.org/Dino.p9Qz").expect("a valid JID");
    g.bench_function("to_string", |b| b.iter(|| black_box(&full).to_string()));
    g.bench_function("to_bare", |b| b.iter(|| black_box(&full).to_bare()));
    g.bench_function("eq-same", |b| b.iter(|| black_box(&full) == black_box(&same)));
    g.bench_function("eq-other-resource", |b| b.iter(|| black_box(&full) == black_box(&other)));
    // The session registry and caches key on JIDs.
    let map: HashMap<Jid, u32> =
        (0..10_000).map(|i| (Jid::parse(&format!("user{i}@example.org/res{i}")).expect("a valid JID"), i)).collect();
    let probe = Jid::parse("user4242@example.org/res4242").expect("a valid JID");
    g.bench_function("hashmap-get-10k", |b| b.iter(|| map.get(black_box(&probe))));
    g.finish();
}

criterion_group!(benches, parse, ops);
criterion_main!(benches);
