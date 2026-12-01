# How the benchmark works

The short version is in [README.md](README.md). This page is for checking the method, adding a
test, or running it yourself.

## Run it

You need Linux, Docker, Rust (the load generator and Quark are built from this checkout) and
Python 3.10 or newer.

```bash
cd benchmark
./bench.py setup      # builds everything, creates each server's starting state (~10 min)
./bench.py run        # standard profile, 3 rounds, then writes results/<date>/report.md
```

Useful variations:

```bash
./bench.py run --profile quick --repeat 1                 # a 15-minute smoke test
./bench.py run --profile full                             # longer steps and measurements
./bench.py run --variants quark,prosody --scenarios latency,rate
./bench.py run --server-cpus 0-3 --loadgen-cpus 4-11      # pick the cores yourself
./bench.py report results/<run>                           # rebuild the report and charts
./bench.py clean                                          # remove every container and volume
QUARK_IMAGE=ghcr.io/slukedev/quark:0.4 ./bench.py setup   # benchmark a published image instead
```

By default the server gets half of the machine's CPUs (4 at most) and the load generator gets
the rest. Each server is capped at 4 GB of memory.

For a quick look at one server without the orchestrator, the load generator runs on its own:

```bash
cargo run --release -p xmppbench -- --addr 172.18.0.2:5222 --domain quark.bench --scenario rate --pairs 100 --rates 1000,5000,20000
cargo run --release -p xmppbench -- --help    # every flag
cargo test -p xmppbench                       # the framer, histograms and SCRAM against the RFC vectors
```

## What makes the numbers trustworthy

- **Same starting state every round.** `setup` creates each server's accounts, contacts and
  message archives once, then keeps a copy of its data volumes. Before every round the copy is
  restored, so an archive that grew in round 1 can't slow down round 2, and every server starts
  from the same 5,000 accounts and 20,000 archived messages.
- **No test inherits another's work.** Between tests the orchestrator waits until the server
  has been idle (under 5% of a core for 2 seconds), so an archive still being written after a
  throughput test can't slow down the next one.
- **One server at a time.** Only the server being measured is running, pinned to its own cores
  with a memory cap. The load generator runs natively (no Docker networking in the way) on the
  other cores, so the two never compete for a CPU.
- **Repeated, and the spread is shown.** The standard profile runs every test three times, in a
  different server order each round. The report shows the median and marks any result whose
  rounds differ by more than 10%.
- **Real clients.** Every client signs in the way a chat app does: TCP, STARTTLS, TLS 1.3, SASL,
  resource binding and initial presence, waiting for its own presence to come back. The load
  generator (`loadgen/`, the `xmppbench` crate) is written in Rust on Tokio and rustls, and
  shares no code with Quark. It reads stanzas with a small hand-written framer instead of a full
  XML parser, so it can keep up with the fastest server, and the report flags any test where it
  was busier than 90% of its CPUs.
- **Every stanza is counted.** Latency tests check that what was sent arrived. Lost messages,
  duplicate deliveries, short history pages and failed sign-ins are reported next to the speed.
- **No coordinated omission.** The rate tests (`rate`, `muc`, `presence`) send on a fixed
  schedule whatever the server does, and measure latency from when each stanza was due, not
  when it was finally written. A server that stalls can't make the senders wait and hide it.
- **Precise percentiles.** Latencies go into HdrHistogram-style histograms (within 0.8%), per
  client, merged at the end. The report shows typical (p50), slowest 1% (p99), slowest 0.1%
  (p99.9) and worst.
- **Server cost measured directly.** CPU time and resident memory come from the container's
  cgroup and `/proc` four times a second, lined up with each test's measured window, so a
  result can say "this rate took 140% of a core" rather than just "it was fast".

## The tests

| Id | What it does | What it shows |
|---|---|---|
| `login-plain` | 2,000 full sign-ins, 100 at once, password sent as is (SASL PLAIN) | sign-in rate and time, with the server checking the password against its stored hash |
| `login-scram` | the same with the strongest SCRAM mechanism each server offers | what modern apps do; the client keeps its salted password between sign-ins, as Conversations, Monal and Dino do |
| `latency` | 10 conversations, one message in flight each (A → server → B → server → A) | round-trip time at light load |
| `throughput-100`, `-500` | 100 or 500 conversations, 10 messages in flight each | messages per second when the server is saturated |
| `throughput-4k` | 50 conversations with 4 KB messages | bulk traffic, TLS and parsing cost |
| `rate` | 100 senders at a fixed total rate, stepping 250 → 128,000 messages/s | the highest rate a server keeps with p99 under 100 ms and nothing lost |
| `muc` | 100 group chats of 20 people, everyone posting, stepping 10 → 6,400 posts/s | group chat fan-out (each post is delivered 20 times, up to 128,000 deliveries/s) |
| `presence` | 210 people in groups of 21 who all have each other as contacts; status changes at a stepping rate | presence fan-out to 20 contacts |
| `iq` | 50 clients with 10 pings each in flight (XEP-0199) | per-stanza cost without routing |
| `history` | 20 people with 1,000 archived messages each page back 50 at a time (XEP-0313) | message history catch-up, as an app opening a chat does |
| `offline` | 50 people sign in to 50 messages each that arrived while they were away | offline storage and the sign-in flood |
| `resume` | 200 phones with stream management lose their connection and resume (XEP-0198) | reconnecting after a network change, compared with a full sign-in |
| `mixed` | 1,000 people online, 200 messages/s to random people, 50 pings/s, for 40 s | what an ordinary busy day costs in CPU and memory |
| `idle` | 5,000 people signed in and idle | memory per connection |

Accounts are split by test (`bench.py` lists the ranges), so no test sees another's contacts,
archives or offline messages.

## The servers

| Variant | What it is |
|---|---|
| `quark` | Quark built from this checkout, stock settings (history kept 3 months, SQLite). |
| `quark-nohistory` | The same with history off: routing only. |
| `ejabberd` | The official image, its stock `ejabberd.yml` (Mnesia, `mod_mam` on). |
| `ejabberd-sqlite` | The same with everything in SQLite, the backend the stock config recommends for the archive. |
| `ejabberd-nohistory` | The stock config with `mod_mam` removed. |
| `prosody` | The official image, internal file storage, archive on (`mod_mam`, `mod_muc_mam`). |
| `prosody-nohistory` | The official image without the archive. |

The tests marked "base" in `bench.py` (sign-ins, presence, pings, offline messages, resumption,
idle memory) don't depend on the archive, so they run on the three stock variants only.

### Changes from stock, and why

All the load comes from one machine, so per-client and per-address protections would measure
the protection, not the server. Each server's were lifted the same way:

- **ejabberd:** `c2s_shaper` (3 KB/s per client) set to `none`. Listeners bound to IPv4
  (`0.0.0.0` instead of `::`) so it also starts where Docker has no IPv6, and automatic Let's
  Encrypt requests off (`acme: auto: false`; the made-up domain can't get a certificate). Its
  image sometimes stops itself while starting (a listener restart race); `bench.py` notices and
  starts it again, which never affects a measurement.
- **Prosody:** the per-client rate limit (10 KB/s) raised to 100 MB/s. Started directly as its
  user, because the image's entrypoint goes through `runuser`, whose PAM limits cut open files to
  1,024 and make stock Prosody fail past about 1,000 clients. A group chat component
  (`conference.prosody.bench`) is added, since the image has none by default.
- **Quark:** the per-client traffic limit (64 KiB/s) and the per-address sign-in limit raised
  (`servers/quark/quark.toml`).
  Quark also limits each group chat member to 4 messages a second (bursts of 20), and that
  can't be switched off, so the group chat test spreads its load over 2,000 people: even its
  highest step is 3.2 posts a second each. An earlier version with 200 people measured that
  limit instead of the server.

Nothing else is tuned: no extra cores for Prosody (it is single-threaded by design), no Erlang
VM flags for ejabberd, no database tuning for any of them.

## Adding a test

1. Add a scenario to `loadgen/src/scenarios.rs` and to the `match` in `run`. Call
   `ctx.out.measured(start, end)` around the measured part and `ctx.out.emit(json!(...))` once
   with the results.
2. Add it to `scenarios()` in `bench.py`, with the variants it applies to.
3. Add its metrics to `METRICS` in `report/report.py`; mark the headline one `key=True`.
4. If it needs accounts set up in advance, give it its own user range and do the setup in
   `setup()`, so it lands in the saved starting state.

## Microbenchmarks

The in-process Criterion benchmarks for Quark's hot paths live with the code:

```bash
cargo bench -p quark-core    # XML parsing and writing, JIDs, stanzas
cargo bench -p quark         # SASL, the archive and other server internals
```

They need no Docker and are the quick way to check a change to a hot path before running the
whole comparison.
