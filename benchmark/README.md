# Quark vs ejabberd vs Prosody

How Quark compares with the two most used XMPP servers, measured the same way on the same
machine, with every result checked for lost or late messages. The method, the code and how to
run it yourself are in [METHOD.md](METHOD.md); every number below links back to raw data.

**With default settings Quark led all 15 tests: from 1.3× (memory per idle connection, against
Prosody) to over 500× (loading message history, against ejabberd). With message history
turned off it led all 7 routing tests as well.**

Measured 2026-11-30 on a 4-CPU cloud VM (Intel Xeon, 2.1 GHz). Each server got the same 2 CPUs
and 4 GB, ran alone, and started every round from the same saved state; the load generator had
the other 2 CPUs. Quark 0.4.0 (commit `fcc7331`), ejabberd 26.09, Prosody 13.0. Medians of 3
rounds; ✱ marks results whose rounds differed by more than 10%. Full report:
[results/2026-11-30/report.md](results/2026-11-30/report.md).

## Default settings

What you get from each server as it ships, message history on (Quark: SQLite; ejabberd:
Mnesia; Prosody: its file store).

| Test | Quark | ejabberd | Prosody | vs ejabberd | vs Prosody |
|---|---|---|---|---|---|
| Message round trip, light load (typical) | **1.11 ms** ✱ | 69.1 ms | 17.3 ms | 62× | 16× |
| Highest steady message rate (p99 under 100 ms, nothing lost) | **8,000/s** | under 250/s | 500/s | over 32× | 16× |
| Messages/s, 100 conversations flat out | **14,738** ✱ | 496 | 1,186 ✱ | 30× | 12× |
| Messages/s, 500 conversations flat out | **5,776** ✱ | 886 | 965 ✱ | 6.5× | 6.0× |
| Messages/s, 4 KB messages | **10,392** ✱ | 184 | 416 | 57× | 25× |
| Group chat deliveries/s (100 rooms of 20) | **32,000** ✱ | 8,000 | under 200 | 4.0× | over 160× |
| Presence deliveries/s (20 contacts each) | **64,000** | 16,000 | 4,000 ✱ | 4.0× | 16× |
| Sign-ins/s (SCRAM, 100 at once) | **2,357** ✱ | 115 | 116 ✱ | 21× | 20× |
| Sign-ins/s (PLAIN, 100 at once) | **898** | 141 | 99.8 ✱ | 6.4× | 9.0× |
| History pages/s (50 messages each) | **1,523** ✱ | 2.80 | 62.0 ✱ | 544× | 25× |
| Offline messages: sign-in to all 50 delivered | **55 ms** | 346 ms | 741 ms ✱ | 6.3× | 13× |
| Reconnecting with stream resumption | **15.9 ms** ✱ | 1,090 ms | 350 ms ✱ | 68× | 22× |
| Server pings answered/s | **139,750** | 26,474 | 6,270 ✱ | 5.3× | 22× |
| CPU for a busy day (1,000 online, 200 msg/s) | **12.6%** ✱ | 71.5% | 71.5% ✱ | 5.7× less | 5.7× less |
| Memory per idle connection (5,000 online) | **25 KiB** ✱ | 167 KiB | 33 KiB | 6.6× less | 1.3× less |

## Message history off

The same servers with history off, which measures how fast each one moves stanzas.

| Test | Quark | ejabberd | Prosody | vs ejabberd | vs Prosody |
|---|---|---|---|---|---|
| Message round trip, light load (typical) | **0.32 ms** | 1.16 ms ✱ | 3.86 ms | 3.6× | 12× |
| Highest steady message rate | **at least 128,000/s** | 8,000/s ✱ | 4,000/s ✱ | over 16× | over 32× |
| Messages/s, 100 conversations flat out | **137,511** | 16,876 | 8,887 | 8.1× | 15× |
| Messages/s, 500 conversations flat out | **129,123** | 13,771 ✱ | 6,537 ✱ | 9.4× | 20× |
| Messages/s, 4 KB messages | **39,435** ✱ | 13,437 | 1,482 ✱ | 2.9× | 27× |
| Group chat deliveries/s (100 rooms of 20) | **64,000** | 16,000 | under 200 | 4.0× | over 320× |
| CPU for a busy day | **4.5%** ✱ | 13.2% ✱ | 16.8% ✱ | 2.9× less | 3.7× less |

<p>
  <img src="results/2026-11-30/charts/rate-sweep.svg" alt="p99 latency against offered message rate for each server" width="720">
</p>
<p>
  <img src="results/2026-11-30/charts/muc-sweep.svg" alt="p99 latency against offered group chat posting rate for each server" width="720">
</p>

## What the numbers say

- **Quark wins everywhere, by the most where storage is involved.** Its biggest leads are
  history (544× ejabberd, 25× Prosody), sign-ins (about 20× both) and round trips with history
  on (62× ejabberd, 16× Prosody). Its smallest is idle memory against Prosody: 25 KiB per
  connection against 33.
- **Quark's history is its own bottleneck under heavy load.** With history on, its steady rate
  is 8,000 messages/s and it falls from 14,700 to 5,800 messages/s when 100 conversations
  become 500, while the CPU drops from 160% to 116%: writers wait on the archive. With history
  off the same server keeps at least 128,000 messages/s (the top step of the test, at 196% CPU).
  The microbenchmarks agree: routing a chat message costs about 72 µs with its archive write and
  5 µs for one that isn't archived.
- **ejabberd's stock archive is the slow part of ejabberd.** On Mnesia (the default, which
  ejabberd's own log calls "not recommended") it couldn't keep a steady 250 messages/s under
  100 ms, and a page of history took 7 s. With everything in SQLite, as its config suggests,
  it keeps 500 messages/s and serves 414 history pages/s; with history off it routes 8,000 to
  16,000 a second. ejabberd's stream resumption takes just over a second (1,090 ms typical),
  against Quark's 16 ms.
- **Prosody runs on one core.** It is single-threaded by design, so it used one of its two
  CPUs throughout (CPU near 100%, never 200%). In group chats it delivers the typical message
  in 3 to 6 ms, but about one in ten waits 30 to 130 ms even at 10 posts a second and 10% CPU,
  in every round, which misses the 100 ms target for the slowest 1%. Its archive costs it about
  5× in latency and 8× in steady rate.
- **ejabberd uses the most memory:** 1.2 GB with 5,000 people online, against 330 MB for
  Prosody and 304 MB for Quark.

### How sure these are

Each result is the median of 3 rounds, each from the same starting state. Results marked ✱
moved by more than 10% between rounds, but none of the conclusions depend on it: in every test
above, Quark's worst round beat the other server's best round.
The steady-rate tests double the rate at each step, so a "highest rate" is accurate to within
a factor of 2. Two more complete runs on fresh setups are in progress to check run-to-run
agreement; their results and a comparison will be added in [results/](results/).

This machine is smaller than a typical server: 2 CPUs per server, a 2.1 GHz cloud CPU. Absolute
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

`./bench.py run --profile quick --repeat 1` is a 15-minute smoke test. [METHOD.md](METHOD.md)
has every option, what each test does, and how to add one.

For a quick check of Quark's hot paths without Docker, the Criterion microbenchmarks
(`cargo bench -p quark-core`, `cargo bench -p quark`) cover XML parsing, JIDs, SASL, routing,
the archive and rosters.
