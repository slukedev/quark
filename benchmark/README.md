# XMPP server benchmark results: Quark vs ejabberd vs Prosody

**Quark is faster than ejabberd and Prosody in almost every test: 1.9× to 125× depending on the
workload, with 1.8–5.1× less memory per connection.**

| | vs ejabberd 26.09 | vs Prosody 13.0 |
|---|---|---|
| Message round trip (typical) | **125× faster** | **23× faster** |
| Messages per second, 50 senders | **21× more** | **7.1× more** |
| Messages per second, message history off | **6.8× more** | **26× more** |
| Sign-ins per second | **1.9× more** | **4.0× more** |
| Memory per connection | **5.1× less** | **1.8× less** |

Measured 2026-11-28 on one machine (Intel i7-8700, SATA SSD), Quark 0.3.0, ejabberd 26.09,
Prosody 13.0. Each server got the same 4 CPU cores and ran alone.

## Default settings, message history on

This is what you get from each server's stock configuration: chat messages are stored for
history (ejabberd `mod_mam` on Mnesia, Prosody `mod_mam` on its file store, Quark's built-in
history on SQLite).

| test | ejabberd | Prosody | Quark | vs ejabberd | vs Prosody |
|---|---|---|---|---|---|
| Message round trip, 10 conversations (typical) | 83.7 ms | 15.3 ms | **0.67 ms** | 125× | 23× |
| Message round trip, 10 conversations (worst 1%) | 145 ms | 27.8 ms | **9.4 ms** | 15× | 3.0× |
| Messages/s, 50 senders, 1 in flight each | 376 | 1,116 | **7,881** | 21× | 7.1× |
| Messages/s, 100 senders, 10 in flight each | 384 | 1,341 | **4,943** | 13× | 3.7× |
| Messages/s, 500 senders, 10 in flight each | 938 | 1,074 | **2,388** | 2.5× | 2.2× |
| Sign-ins/s, 200 at once | 269 | 128 | **509** | 1.9× | 4.0× |
| Sign-in time, 200 at once (typical) | 719 ms | 1,149 ms | **386 ms** | 1.9× | 3.0× |
| Memory per idle connection, 5,000 clients | 197 KiB | 68 KiB | **39 KiB** | 5.1× less | 1.8× less |

## Message history off (routing only)

The same servers with message storage turned off, which measures how fast each one moves
messages between clients.

| test | ejabberd | Prosody | Quark | vs ejabberd | vs Prosody |
|---|---|---|---|---|---|
| Message round trip, 10 conversations (typical) | 0.77 ms | 2.0 ms | **0.21 ms** | 3.7× | 9.5× |
| Message round trip, 10 conversations (worst 1%) | 1.25 ms | 10.9 ms | **0.37 ms** | 3.4× | 29× |
| Messages/s, 50 senders, 1 in flight each | 25,920 | 4,379 | **90,162** | 3.5× | 21× |
| Messages/s, 100 senders, 10 in flight each | 25,967 | 7,478 | **166,858** | 6.4× | 22× |
| Messages/s, 500 senders, 10 in flight each | 23,858 | 6,320 | **162,729** | 6.8× | 26× |

## What the numbers say

- **Quark wins almost every test.** The smallest lead is 1.9× (sign-ins vs ejabberd); the largest is
  125× (message round trip vs ejabberd's default setup).
- **ejabberd is held back by its default message archive.** Without it, ejabberd routes about
  26,000 messages a second; with it, a few hundred, slowing further as the archive grows.
  Moving ejabberd's data to SQLite, which its configuration recommends, gives a steady ~500
  messages a second and a 37.6 ms round trip. Against that setup Quark's round trip is 56×
  faster, not 125×.
- **Prosody runs on one CPU core.** It is single-threaded by design, so it used one of the four
  cores it was given, while ejabberd and Quark used all four. Its message archive costs it about
  7× in round-trip time.
- **Quark's lead shrinks under heavy load with history on.** Its throughput falls from 18,700
  messages a second (20 clients) to 2,400 (1,000 clients) while its CPU use drops, which points
  to contention in its history storage. At that load, its worst-1% round trip is level with
  Prosody's (11.9 s vs 11.6 s, the only measurement where Quark doesn't lead), though its typical
  round trip is still 1.9× faster (4.4 s vs 8.2 s). With history off, Quark sustains ~165,000
  messages a second at the same load.
- **Memory:** 5,000 idle signed-in clients took 1.1 GB on ejabberd, 356 MB on Prosody and
  328 MB on Quark (the figures above subtract each server's starting memory).

## How it was measured

- **Same machine, same resources.** Each server ran in Docker pinned to the same 4 CPU cores with
  a 4 GB memory cap, while the other servers were paused. The load generator ran on 6 separate
  cores.
- **Real clients.** A purpose-built Go client did the full sign-in a chat app does: TLS 1.3,
  password authentication, resource binding and presence. Messages are one-to-one chat messages
  with a 100-byte body. A round trip is A → server → B → server → A.
- **5,000 test accounts** on each server.
- **Rate limits lifted on all three.** All load came from one machine, so each server's
  per-client protections were raised the same way: ejabberd's traffic shaper (3 KB/s per client),
  Prosody's rate limit (10 KB/s) and Quark's per-client limit (64 KiB/s) and per-address sign-in
  limit. Otherwise the tests would measure the protections, not the servers.
- **Prosody's open-files limit was raised.** The Prosody Docker image starts it with a 1,024
  open-files limit, which made it fail past ~1,000 clients. The benchmark starts it with the
  container's limit instead.
- **One run per test.** Each throughput test ran 30 seconds after a 3-second warm-up.

Raw data: [`final.jsonl`](xmpp-bench/results/final.jsonl) (one JSON line per test) and
[`final-table.txt`](xmpp-bench/results/final-table.txt) (every metric). The code, server configs
and exact image versions are in the [benchmark README](xmpp-bench/README.md); `setup.sh` then
`run.sh` in `xmpp-bench/` reproduces everything.
