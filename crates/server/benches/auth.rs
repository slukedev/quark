mod common;

use std::hint::black_box;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use quark::accounts::{keys_for, ScramHash, HASHES, ITERATIONS};
use quark::sasl::{ChannelBindings, Context, Sasl, Step};
use quark::server::Server;

const PASSWORD: &str = "correct-horse-battery";
const CLIENT_NONCE: &str = "fyko+d2lbbFgONRv9qkxdawL";

fn ctx<'a>(srv: &'a Server, cb: &'a ChannelBindings) -> Context<'a> {
    Context { host: common::DOMAIN, accounts: &srv.accounts, cb, secure: true, plus_offered: false, tokens: None }
}

fn field<'a>(msg: &'a str, key: &str) -> &'a str {
    msg.split(',').find_map(|p| p.strip_prefix(key)).unwrap_or_else(|| panic!("no {key} in {msg}"))
}

/// The client side of SCRAM with its salted password already worked out, as a client that
/// caches it does: what is left per sign-in is a few HMACs.
struct ScramClient {
    hash: ScramHash,
    client_key: Vec<u8>,
    stored_key: Vec<u8>,
}

impl ScramClient {
    async fn new(srv: &Server, hash: ScramHash) -> ScramClient {
        let cb = ChannelBindings::default();
        let first = format!("n,,n=alice,r={CLIENT_NONCE}");
        let (_, step) = Sasl::start(&ctx(srv, &cb), hash.mechanism(), Some(first.as_bytes())).await;
        let Step::Challenge(sf) = step else { panic!("expected a SCRAM challenge, got {step:?}") };
        let sf = String::from_utf8(sf).expect("a UTF-8 challenge");
        let salt = B64.decode(field(&sf, "s=")).expect("a base64 salt");
        let iterations: u32 = field(&sf, "i=").parse().expect("an iteration count");
        assert_eq!(iterations, ITERATIONS);
        let salted = hash.salted_password(PASSWORD.as_bytes(), &salt, iterations);
        let client_key = hash.hmac(&salted, b"Client Key");
        let stored_key = hash.hash(&client_key);
        ScramClient { hash, client_key, stored_key }
    }

    fn client_final(&self, server_first: &[u8]) -> String {
        let sf = std::str::from_utf8(server_first).expect("a UTF-8 challenge");
        let without = format!("c=biws,r={}", field(sf, "r="));
        let auth = format!("n=alice,r={CLIENT_NONCE},{sf},{without}");
        let sig = self.hash.hmac(&self.stored_key, auth.as_bytes());
        let proof: Vec<u8> = self.client_key.iter().zip(&sig).map(|(a, b)| a ^ b).collect();
        format!("{without},p={}", B64.encode(proof))
    }

    /// One whole server-side exchange: the account's keys from the database, the challenge,
    /// the proof check and the server signature.
    async fn sign_in(&self, srv: &Server) {
        let cb = ChannelBindings::default();
        let cx = ctx(srv, &cb);
        let first = format!("n,,n=alice,r={CLIENT_NONCE}");
        let (s, step) = Sasl::start(&cx, self.hash.mechanism(), Some(first.as_bytes())).await;
        let (Some(mut s), Step::Challenge(sf)) = (s, step) else { panic!("expected a SCRAM challenge") };
        let fin = self.client_final(&sf);
        match s.step(&cx, fin.as_bytes()).await {
            Step::Success { .. } => {}
            other => panic!("expected success, got {other:?}"),
        }
    }
}

fn name(h: ScramHash) -> &'static str {
    h.mechanism().trim_start_matches("SCRAM-")
}

fn hashing(c: &mut Criterion) {
    let mut g = c.benchmark_group("auth/pbkdf2");
    g.sample_size(20).warm_up_time(Duration::from_secs(1)).measurement_time(Duration::from_secs(3));
    let salt = [7u8; 16];
    for h in HASHES {
        g.bench_function(BenchmarkId::new(name(h), ITERATIONS), |b| {
            b.iter(|| h.salted_password(black_box(PASSWORD.as_bytes()), &salt, ITERATIONS))
        });
    }
    // Creating an account or changing a password derives keys for every hash.
    g.bench_function("keys_for/all-hashes", |b| b.iter(|| keys_for(black_box(PASSWORD))));
    g.finish();
}

fn sasl(c: &mut Criterion) {
    let rt = common::runtime();
    let dir = tempfile::tempdir().expect("a temporary directory");
    let srv = common::server(dir.path());
    rt.block_on(common::create_accounts(&srv, &["alice"]));

    let mut g = c.benchmark_group("auth/sasl");
    g.warm_up_time(Duration::from_secs(1)).measurement_time(Duration::from_secs(3));
    for h in HASHES {
        let client = rt.block_on(ScramClient::new(&srv, h));
        rt.block_on(client.sign_in(&srv));
        g.bench_function(BenchmarkId::new(h.mechanism(), "exchange"), |b| b.to_async(&rt).iter(|| client.sign_in(&srv)));
    }

    // PLAIN hashes the password on every sign-in; an unknown name is hashed too, so both cost
    // the same and timing doesn't tell which names exist.
    g.sample_size(20);
    let cb = ChannelBindings::default();
    for (label, user) in [("known-user", "alice"), ("unknown-user", "mallory")] {
        let initial = format!("\0{user}\0{PASSWORD}");
        let ok = matches!(rt.block_on(Sasl::start(&ctx(&srv, &cb), "PLAIN", Some(initial.as_bytes()))).1, Step::Success { .. });
        assert_eq!(ok, user == "alice");
        g.bench_function(BenchmarkId::new("PLAIN", label), |b| {
            b.to_async(&rt).iter(|| async { Sasl::start(&ctx(&srv, &cb), "PLAIN", Some(initial.as_bytes())).await.1 })
        });
    }
    g.finish();
}

criterion_group!(benches, hashing, sasl);
criterion_main!(benches);
