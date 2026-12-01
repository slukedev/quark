# Results

## Headline: default settings

Each server as it ships, history on. One round, so there's no spread to mark.

| Test | Quark | ejabberd | Prosody | Quark vs ejabberd | Quark vs Prosody |
|---|---|---|---|---|---|
| Sign-ins (PLAIN): Sign-ins per second | 961 | 158 | 143 | 6.1× better | 6.7× better |
| Sign-ins (SCRAM): Sign-ins per second | 3,028 | 135 | 182 | 22× better | 17× better |
| Message round trip: Round trip, typical (p50) | 0.94 ms | 60.7 ms | 11.5 ms | 65× better | 12× better |
| Throughput, 100 conversations: Messages per second | 18,510 | 647 | 1,798 | 29× better | 10× better |
| Throughput, 500 conversations: Messages per second | 6,368 | 913 | 1,071 | 7.0× better | 5.9× better |
| Throughput, 4 KB messages: Messages per second | 11,700 | 204 | 508 | 57× better | 23× better |
| Fixed-rate messaging: Highest rate kept (p99 < 100 ms, none lost) | 8,000 | < 250 | 1,000 | > 32× better | 8.0× better |
| Group chats: Deliveries per second at that rate | 64,000 | 8,000 | 200 | 8.0× better | 320× better |
| Presence: Presence deliveries per second at that rate | 64,000 | 32,000 | 4,000 | 2.0× better | 16× better |
| Server pings: Pings answered per second | 138,872 | 37,961 | 6,878 | 3.7× better | 20× better |
| History catch-up: History pages per second | 2,431 | 3.30 | 77.6 | 737× better | 31× better |
| Offline messages: Sign-in to all 50 messages, typical (p50) | 43.3 ms | 301 ms | 553 ms | 7.0× better | 13× better |
| Stream resumption: Resumption, typical (p50) | 15.3 ms | 1,106 ms | 202 ms | 72× better | 13× better |
| Community server day: Server CPU | 11.3% | 60.3% | 55.7% | 5.3× better | 4.9× better |
| Idle connections: Memory per connection | 18.2 KiB | 154 KiB | 32.7 KiB | 8.4× better | 1.8× better |

## History off: routing only

The same servers with message history turned off, which measures how fast each one moves
stanzas between people.

| Test | Quark | ejabberd | Prosody | Quark vs ejabberd | Quark vs Prosody |
|---|---|---|---|---|---|
| Message round trip: Round trip, typical (p50) | 0.306 ms | 1.18 ms | 3.31 ms | 3.8× better | 11× better |
| Throughput, 100 conversations: Messages per second | 147,092 | 20,453 | 10,338 | 7.2× better | 14× better |
| Throughput, 500 conversations: Messages per second | 154,812 | 17,208 | 8,975 | 9.0× better | 17× better |
| Throughput, 4 KB messages: Messages per second | 74,452 | 17,762 | 1,631 | 4.2× better | 46× better |
| Fixed-rate messaging: Highest rate kept (p99 < 100 ms, none lost) | ≥ 128,000 | 16,000 | 4,000 | ≥ 8.0× better | ≥ 32× better |
| Group chats: Deliveries per second at that rate | 64,000 | 16,000 | 500 | 4.0× better | 128× better |
| Community server day: Server CPU | 2.80% | 9.10% | 10.7% | 3.2× better | 3.8× better |

## Charts

![login-plain.svg](charts/login-plain.svg)

![login-scram.svg](charts/login-scram.svg)

![latency.svg](charts/latency.svg)

![throughput-100.svg](charts/throughput-100.svg)

![throughput-500.svg](charts/throughput-500.svg)

![throughput-4k.svg](charts/throughput-4k.svg)

![rate.svg](charts/rate.svg)

![muc.svg](charts/muc.svg)

![presence.svg](charts/presence.svg)

![iq.svg](charts/iq.svg)

![history.svg](charts/history.svg)

![offline.svg](charts/offline.svg)

![resume.svg](charts/resume.svg)

![mixed.svg](charts/mixed.svg)

![idle.svg](charts/idle.svg)

![rate-sweep.svg](charts/rate-sweep.svg)

![muc-sweep.svg](charts/muc-sweep.svg)

![presence-sweep.svg](charts/presence-sweep.svg)

## Every test

### Sign-ins, password sent as is (SASL PLAIN), 100 at once

| | Quark | ejabberd | ejabberd, SQLite | Prosody |
|---|---|---|---|---|
| Sign-ins per second | 961 | 158 | 215 | 143 |
| Sign-in time, typical (p50) (ms) | 94.7 | 602 | 358 | 635 |
| Sign-in time, slowest 1% (p99) (ms) | 259 | 905 | 1,565 | 1,647 |
| Server CPU (%) | 171 | 183 | 168 | 94.9 |
| Failed sign-ins | 0 | 0 | 0 | 0 |

- Mechanism used: Quark PLAIN, ejabberd PLAIN, ejabberd, SQLite PLAIN, Prosody PLAIN.

### Sign-ins, strongest SCRAM each server offers, 100 at once

| | Quark | ejabberd | ejabberd, SQLite | Prosody |
|---|---|---|---|---|
| Sign-ins per second | 3,028 | 135 | 176 | 182 |
| Sign-in time, typical (p50) (ms) | 25.0 | 725 | 494 | 485 |
| Sign-in time, slowest 1% (p99) (ms) | 159 | 1,139 | 1,663 | 1,532 |
| Authentication step, typical (ms) | 7.58 | 618 | 114 | 29.3 |
| Server CPU (%) | 143 | 186 | 172 | 94.7 |
| Failed sign-ins | 0 | 0 | 0 | 0 |

- Mechanism used: Quark SCRAM-SHA-512, ejabberd SCRAM-SHA-512, ejabberd, SQLite SCRAM-SHA-512, Prosody SCRAM-SHA-1.
- Servers that send a new salt on every sign-in (ejabberd, ejabberd, SQLite) make the client hash the password each time; that client time is left out of the sign-in times.

### Message round trip at light load: 10 conversations, 1 message in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Round trip, typical (p50) (ms) | 0.94 | 0.306 | 60.7 | 13.1 | 1.18 | 11.5 | 3.31 |
| Round trip, slowest 1% (p99) (ms) | 2.26 | 0.604 | 113 | 25.0 | 2.16 | 23.9 | 3.76 |
| Round trip, slowest 0.1% (p99.9) (ms) | 3.31 | 0.916 | 125 | 35.1 | 2.90 | 27.8 | 3.89 |
| Round trip, worst (ms) | 14.3 | 18.6 | 132 | 40.7 | 7.68 | 71.8 | 7.25 |
| Messages per second | 19,302 | 62,491 | 320 | 1,456 | 16,733 | 1,520 | 6,255 |

### Messages/s: 100 conversations, 10 in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Messages per second | 18,510 | 147,092 | 647 | 1,379 | 20,453 | 1,798 | 10,338 |
| Round trip, typical (p50) (ms) | 102 | 13.2 | 2,966 | 1,384 | 96.8 | 1,004 | 194 |
| Round trip, slowest 1% (p99) (ms) | 247 | 21.9 | 3,588 | 1,696 | 155 | 1,548 | 200 |
| Server CPU (%) | 170 | 199 | 149 | 104 | 197 | 99.8 | 100 |

### Messages/s: 500 conversations, 10 in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Messages per second | 6,368 | 154,812 | 913 | 1,356 | 17,208 | 1,071 | 8,975 |
| Round trip, typical (p50) (ms) | 1,565 | 63.7 | 10,682 | 7,373 | 569 | 8,028 | 971 |
| Round trip, slowest 1% (p99) (ms) | 1,843 | 106 | 13,042 | 10,682 | 840 | 11,600 | 1,679 |
| Server CPU (%) | 122 | 199 | 157 | 113 | 197 | 99.9 | 99.9 |

### Messages/s with 4 KB messages: 50 conversations, 10 in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Messages per second | 11,700 | 74,452 | 204 | 656 | 17,762 | 508 | 1,631 |
| Megabytes per second (MB/s) | 47.9 | 305 | 0.834 | 2.69 | 72.8 | 2.08 | 6.68 |
| Round trip, typical (p50) (ms) | 95.7 | 13.9 | 4,358 | 1,516 | 56.1 | 2,007 | 610 |
| Round trip, slowest 1% (p99) (ms) | 224 | 20.4 | 6,128 | 1,827 | 85.5 | 2,146 | 651 |
| Server CPU (%) | 173 | 199 | 132 | 102 | 200 | 99.8 | 99.9 |

### Fixed-rate one-to-one messaging: highest rate with p99 under 100 ms and nothing lost

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Highest rate kept (p99 < 100 ms, none lost) (msg/s) | 8,000 | ≥ 128,000 | < 250 | 500 | 16,000 | 1,000 | 4,000 |

<details><summary>Every step (median p99 ms; ✗ = failed: late, lost, or the senders fell behind)</summary>

| offered/s | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| 250 | 2.35 · CPU 9% | 2.16 · CPU 2% | 848 ✗ · CPU 136% | 13.6 · CPU 32% | 2.35 · CPU 7% | 21.9 · CPU 25% | 13.8 · CPU 8% |
| 500 | 2.42 · CPU 23% | 2.16 · CPU 5% |  | 15.6 · CPU 57% | 2.26 · CPU 12% | 15.9 · CPU 40% | 19.8 · CPU 19% |
| 1,000 | 2.45 · CPU 34% | 2.13 · CPU 7% |  | 204 ✗ · CPU 115% | 2.42 · CPU 19% | 30.6 · CPU 74% | 16.3 · CPU 28% |
| 2,000 | 2.32 · CPU 48% | 2.22 · CPU 12% |  |  | 2.32 · CPU 31% | 2,507 ✗ · CPU 100% | 19.1 · CPU 57% |
| 4,000 | 2.45 · CPU 74% | 2.19 · CPU 17% |  |  | 2.70 · CPU 58% |  | 61.2 · CPU 98% |
| 8,000 | 2.80 · CPU 108% | 2.19 · CPU 26% |  |  | 3.28 · CPU 105% |  | 1,319 ✗ · CPU 100% |
| 16,000 | 293 ✗ · CPU 154% | 2.26 · CPU 46% |  |  | 4.08 · CPU 160% |  |  |
| 32,000 |  | 2.48 · CPU 77% |  |  | 1,483 ✗ · CPU 200% |  |  |
| 64,000 |  | 3.22 · CPU 196% |  |  |  |  |  |
| 128,000 |  | 11.7 · CPU 195% |  |  |  |  |  |

</details>

### Group chats: 100 rooms of 20 people, every post delivered to all 20

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Highest posting rate kept (posts/s) | 3,200 | 3,200 | 400 | 400 | 800 | 10.0 | 25.0 |
| Deliveries per second at that rate | 64,000 | 64,000 | 8,000 | 8,000 | 16,000 | 200 | 500 |

<details><summary>Every step (median p99 ms; ✗ = failed: late, lost, or the senders fell behind)</summary>

| offered/s | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| 10 | 3.31 · CPU 3% | 3.02 · CPU 1% | 5.73 · CPU 5% | 10.2 · CPU 7% | 4.64 · CPU 3% | 69.1 · CPU 9% | 92.7 · CPU 8% |
| 25 | 3.09 · CPU 4% | 2.64 · CPU 2% | 6.88 · CPU 11% | 9.66 · CPU 16% | 5.02 · CPU 8% | 131 ✗ · CPU 28% | 95.7 · CPU 18% |
| 50 | 2.70 · CPU 5% | 2.45 · CPU 4% | 7.07 · CPU 20% | 7.46 · CPU 21% | 4.13 · CPU 12% |  | 110 ✗ · CPU 36% |
| 100 | 2.58 · CPU 8% | 2.58 · CPU 7% | 10.6 · CPU 38% | 10.0 · CPU 42% | 5.02 · CPU 25% |  |  |
| 200 | 2.54 · CPU 14% | 2.58 · CPU 14% | 8.51 · CPU 58% | 64.3 · CPU 72% | 7.01 · CPU 47% |  |  |
| 400 | 2.67 · CPU 28% | 2.61 · CPU 26% | 15.8 · CPU 108% | 82.4 · CPU 132% | 8.51 · CPU 86% |  |  |
| 800 | 3.09 · CPU 50% | 2.64 · CPU 42% | 1,516 ✗ · CPU 185% | 6,324 ✗, 15,857 lost · CPU 154% | 26.0 · CPU 153% |  |  |
| 1,600 | 3.50 · CPU 90% | 3.44 · CPU 87% |  |  | 3,031 ✗ · CPU 185% |  |  |
| 3,200 | 21.4 · CPU 173% | 3.89 · CPU 127% |  |  |  |  |  |
| 6,400 | 1,712 ✗ · CPU 177% | 2,572 ✗ · CPU 173% |  |  |  |  |  |

</details>

### Presence: a status change reaches 20 contacts

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Highest status-change rate kept | 3,200 | 1,600 | 200 |
| Presence deliveries per second at that rate | 64,000 | 32,000 | 4,000 |

<details><summary>Every step (median p99 ms; ✗ = failed: late, lost, or the senders fell behind)</summary>

| offered/s | Quark | ejabberd | Prosody |
|---|---|---|---|
| 25 | 3.09 · CPU 3% | 3.57 · CPU 5% | 29.8 · CPU 8% |
| 50 | 2.64 · CPU 4% | 3.18 · CPU 9% | 37.1 · CPU 18% |
| 100 | 2.80 · CPU 8% | 3.50 · CPU 17% | 37.6 · CPU 34% |
| 200 | 2.77 · CPU 15% | 3.44 · CPU 30% | 36.1 · CPU 46% |
| 400 | 3.02 · CPU 29% | 4.19 · CPU 55% | 232 ✗ · CPU 91% |
| 800 | 2.96 · CPU 47% | 6.24 · CPU 105% |  |
| 1,600 | 3.89 · CPU 76% | 25.5 · CPU 187% |  |
| 3,200 | 6.62 · CPU 118% | 7,897 ✗, 161,647 lost · CPU 199% |  |
| 6,400 | 214 ✗ · CPU 185% |  |  |

</details>

### Server pings (XEP-0199): 50 clients, 10 in flight each

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Pings answered per second | 138,872 | 37,961 | 6,878 |
| Round trip, typical (p50) (ms) | 3.44 | 12.9 | 77.3 |
| Round trip, slowest 1% (p99) (ms) | 7.58 | 18.6 | 102 |
| Server CPU (%) | 190 | 199 | 99.9 |

### History catch-up (XEP-0313): 20 people page back 50 messages at a time

| | Quark | ejabberd | ejabberd, SQLite | Prosody |
|---|---|---|---|---|
| History pages per second | 2,431 | 3.30 | 466 | 77.6 |
| Page load time, typical (p50) (ms) | 8.16 | 6,128 | 43.3 | 232 |
| Page load time, slowest 1% (p99) (ms) | 15.9 | 11,862 | 74.2 | 428 |
| Server CPU (%) | 186 | 158 | 199 | 99.9 |
| Short or failed pages | 0 | 0 | 0 | 0 |

### Offline messages: 50 people sign in to 50 waiting messages each

| | Quark | ejabberd | ejabberd, SQLite | Prosody |
|---|---|---|---|---|
| Sign-in to all 50 messages, typical (p50) (ms) | 43.3 | 301 | 346 | 553 |
| Sign-in to all 50 messages, slowest 1% (p99) (ms) | 161 | 341 | 379 | 1,301 |
| Storing 50 messages, typical (p50) (ms) | 313 | 2,310 | 2,376 | 3,883 |
| Storing 50 messages, slowest 1% (p99) (ms) | 391 | 3,090 | 2,458 | 5,531 |
| Messages never delivered | 0 | 0 | 0 | 0 |

### Reconnecting phones: stream resumption (XEP-0198), 200 at a time

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Resumption, typical (p50) (ms) | 15.3 | 1,106 | 202 |
| Resumption, slowest 1% (p99) (ms) | 22.4 | 1,187 | 358 |
| Full sign-in, for comparison, typical (p50) (ms) | 109 | 362 | 237 |
| Failed resumptions | 0 | 0 | 0 |

### A day on a community server: 1,000 people online, 200 messages/s, 50 pings/s

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Server CPU (% of a core) | 11.3 | 2.80 | 60.3 | 27.9 | 9.10 | 55.7 | 10.7 |
| CPU time per 1,000 messages (ms) | 563 | 144 | 3,079 | 1,411 | 467 | 2,845 | 549 |
| Delivery, typical (p50) (ms) | 0.31 | 0.157 | 2.35 | 1.40 | 0.306 | 8.77 | 0.237 |
| Delivery, slowest 1% (p99) (ms) | 0.692 | 0.43 | 15.7 | 16.5 | 0.812 | 1,352 | 27.8 |
| Server memory (MiB) | 218 | 195 | 432 | 486 | 412 | 170 | 168 |
| Messages lost | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

### Memory: 5,000 people signed in and idle

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Memory per connection (KiB) | 18.2 | 154 | 32.7 |
| Server memory with everyone online (MiB) | 308 | 1,105 | 329 |
| Server memory before (MiB) | 219 | 354 | 170 |
| Server CPU while idle (%) | 1.80 | 1.00 | 0.9 |
| Sign-in time, 200 at once, typical (p50) (ms) | 436 | 1,303 | 1,057 |
| Failed sign-ins | 0 | 0 | 0 |

## Setup

- Run on 2026-12-01 02:12:49 UTC, profile `standard`, 1 round(s), took 53 min.
- Intel(R) Xeon(R) Processor @ 2.30GHz, 4 CPUs, 16 GiB, Linux 6.18.44-fc-v1045, Docker 29.9.3.
- Each server on CPUs 0-1 with 4g of memory; the load generator on CPUs 2-3.
- Versions: Quark: quark 0.4.0, Quark, history off: quark 0.4.0, ejabberd: ejabberd 26.9.0, ejabberd, SQLite: ejabberd 26.9.0, ejabberd, history off: ejabberd 26.9.0, Prosody: Prosody 13.0, Prosody, history off: Prosody 13.0.
- Quark built from commit `737addd`.
- ejabberd image: `ghcr.io/processone/ejabberd:26.09` (`ghcr.io/processone/ejabberd@sha256:ec5cf7bc85627fd9bde47309a34600d6c16895e9808807ec9ff57426f2508115`)
- prosody image: `prosodyim/prosody:13.0` (`prosodyim/prosody@sha256:12bc0b9b5ff8e2198557e53c7261dce90728557ecf0f1906c4eea3869a6bee44`)
- quark image: `quark-bench:local` (`quark-bench@sha256:14f01c727f8ab2d022fdd365da2b98b318c2df8bc6372684c634659209302682`)

