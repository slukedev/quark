# Quark vs ejabberd vs Prosody

How Quark compares with the two most used XMPP servers, measured the same way on the same
machine, with every result checked for lost or late messages. The method, the code and how to
run it yourself are in [METHOD.md](METHOD.md).

**With default settings Quark led all 15 tests: from 1.8× (memory per idle connection, against
Prosody) to over 700× (loading message history, against ejabberd). With message history
turned off it led all 7 routing tests as well.**

Measured 2026-12-01 on a 4-CPU cloud VM (Intel Xeon, 2.3 GHz). Each server got the same 2 CPUs
and 4 GB, ran alone, and started from the same saved state; the load generator (Rust, in
[`loadgen/`](loadgen)) had the other 2 CPUs. Quark 0.4.0 (server code as of `fcc7331`),
ejabberd 26.09, Prosody 13.0. One round of every test. Full report:
[results/2026-12-01/report.md](results/2026-12-01/report.md).

## Default settings

What you get from each server as it ships, message history on (Quark: SQLite; ejabberd:
Mnesia; Prosody: its file store).

| Test | Quark | ejabberd | Prosody | vs ejabberd | vs Prosody |
|---|---|---|---|---|---|
| Message round trip, light load (typical) | **0.94 ms** | 60.7 ms | 11.5 ms | 65× | 12× |
| Highest steady message rate (p99 under 100 ms, nothing lost) | **8,000/s** | under 250/s | 1,000/s | over 32× | 8× |
| Messages/s, 100 conversations flat out | **18,510** | 647 | 1,798 | 29× | 10× |
| Messages/s, 500 conversations flat out | **6,368** | 913 | 1,071 | 7.0× | 5.9× |
| Messages/s, 4 KB messages | **11,700** | 204 | 508 | 57× | 23× |
| Group chat deliveries/s (100 rooms of 20) | **64,000** | 8,000 | 200 | 8× | 320× |
| Presence deliveries/s (20 contacts each) | **64,000** | 32,000 | 4,000 | 2× | 16× |
| Sign-ins/s (SCRAM, 100 at once) | **3,028** | 135 | 182 | 22× | 17× |
| Sign-ins/s (PLAIN, 100 at once) | **961** | 158 | 143 | 6.1× | 6.7× |
| History pages/s (50 messages each) | **2,431** | 3.3 | 77.6 | 737× | 31× |
| Offline messages: sign-in to all 50 delivered | **43 ms** | 301 ms | 553 ms | 7.0× | 13× |
| Reconnecting with stream resumption | **15 ms** | 1,106 ms | 202 ms | 72× | 13× |
| Server pings answered/s | **138,872** | 37,961 | 6,878 | 3.7× | 20× |
| CPU for a busy day (1,000 online, 200 msg/s) | **11.3%** | 60.3% | 55.7% | 5.3× less | 4.9× less |
| Memory per idle connection (5,000 online) | **18 KiB** | 154 KiB | 33 KiB | 8.4× less | 1.8× less |

## Message history off

The same servers with history off, which measures how fast each one moves stanzas.

| Test | Quark | ejabberd | Prosody | vs ejabberd | vs Prosody |
|---|---|---|---|---|---|
| Message round trip, light load (typical) | **0.31 ms** | 1.18 ms | 3.31 ms | 3.8× | 11× |
| Highest steady message rate | **at least 128,000/s** | 16,000/s | 4,000/s | over 8× | over 32× |
| Messages/s, 100 conversations flat out | **147,092** | 20,453 | 10,338 | 7.2× | 14× |
| Messages/s, 500 conversations flat out | **154,812** | 17,208 | 8,975 | 9.0× | 17× |
| Messages/s, 4 KB messages | **74,452** | 17,762 | 1,631 | 4.2× | 46× |
| Group chat deliveries/s (100 rooms of 20) | **64,000** | 16,000 | 500 | 4× | 128× |
| CPU for a busy day | **2.8%** | 9.1% | 10.7% | 3.2× less | 3.8× less |

<p>
  <img src="results/2026-12-01/charts/rate-sweep.svg" alt="p99 latency against offered message rate for each server" width="720">
</p>
<p>
  <img src="results/2026-12-01/charts/muc-sweep.svg" alt="p99 latency against offered group chat posting rate for each server" width="720">
</p>

## What the numbers say

- **Quark wins everywhere, by the most where storage is involved.** Its biggest leads are
  history (737× ejabberd, 31× Prosody), round trips with history on (65× ejabberd, 12×
  Prosody), resumption and sign-ins. Its smallest is idle memory against Prosody: 18 KiB per
  connection against 33.
- **Quark's history is its own bottleneck under heavy load.** With history on, its steady rate
  is 8,000 messages/s and it falls from 18,500 to 6,400 messages/s when 100 conversations
  become 500: writers wait on the archive. With history off the same server keeps at least
  128,000 messages/s (the top step of the test) and 155,000 flat out. The microbenchmarks agree:
  routing a chat message costs about 72 µs with its archive write and 5 µs for one that isn't
  archived.
- **ejabberd's stock archive is the slow part of ejabberd.** On Mnesia (the default, which
  ejabberd's own log calls "not recommended") it couldn't keep a steady 250 messages/s under
  100 ms, and a page of history took 6 s. With everything in SQLite, as its config suggests,
  it keeps 500 messages/s and serves 466 history pages/s; with history off it routes 16,000 to
  20,000 a second. Its stream resumption always takes just over a second.
- **Prosody runs on one core.** It is single-threaded by design, so it used one of its two
  CPUs throughout. In group chats it delivers the typical message in a few milliseconds, but a
  steady minority waits up to about 100 ms even at 10 posts a second and light CPU, which is
  why its group chat rates sit right at the edge of the 100 ms target.
- **ejabberd uses the most memory:** 1.1 GB with 5,000 people online, against 329 MB for
  Prosody and 308 MB for Quark.

### How sure these are

This is one round of every test. An earlier run of 3 rounds with the previous load generator
([results/2026-11-30](results/2026-11-30/report.md)) reached the same conclusions: Quark led
every test, and in each one Quark's worst round beat the other server's best. Single rounds can
still be off by one step in the rate sweeps, which double the rate each step, so a "highest
rate" is accurate to within a factor of 2. `./bench.py run` repeats everything 3 times by
default, and `./bench.py compare` checks separate runs against each other.

The Rust load generator measures Quark higher than the earlier Go one did (for example 18,500
against 14,700 messages/s for 100 conversations, on a slightly faster VM), and the report
flagged no test where it was busier than 90% of its CPUs.

This machine is smaller than a typical server: 2 CPUs per server on a cloud CPU. Absolute
numbers will be higher on real hardware; the ratios are what carries over, and even those
depend on core count (Prosody can't use more than one).

## Changes from stock

All load came from one machine, so per-client protections were lifted the same way on all
three: ejabberd's traffic shaper (3 KB/s per client), Prosody's rate limit (10 KB/s), and
Quark's per-client limit (64 KiB/s) and per-address sign-in limit. Quark also limits each group
chat member to 4 messages a second, which can't be switched off, so the group chat test
spreads its load over 2,000 people. ejabberd's listeners were moved to IPv4 and its automatic
Let's Encrypt requests turned off; Prosody gets a group chat service and the open-files limit
its image otherwise cuts to 1,024. Details in [METHOD.md](METHOD.md#changes-from-stock-and-why).

## Run it

```bash
cd benchmark
./bench.py setup     # builds the load generator and Quark, creates every server's starting state
./bench.py run       # 3 rounds of everything (about 3 hours on 4 CPUs), then results/<date>/report.md
```

`./bench.py run --repeat 1` is one round (about an hour), `--profile quick --repeat 1` a
15-minute smoke test. [METHOD.md](METHOD.md) has every option, what each test does, and how to
add one.

For a quick check of Quark's hot paths without Docker, the Criterion microbenchmarks
(`cargo bench -p quark-core`, `cargo bench -p quark`) cover XML parsing, JIDs, SASL, routing,
the archive and rosters.
