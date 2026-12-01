# Results

## Headline: default settings

Each server as it ships, history on. Medians over every round; ✱ marks a result whose rounds
differed by more than 10%.

| Test | Quark | ejabberd | Prosody | Quark vs ejabberd | Quark vs Prosody |
|---|---|---|---|---|---|
| Sign-ins (PLAIN): Sign-ins per second | 898 | 141 | 99.8 ✱ | 6.4× better | 9.0× better |
| Sign-ins (SCRAM): Sign-ins per second | 2,357 ✱ | 115 | 116 ✱ | 21× better | 20× better |
| Message round trip: Round trip, typical (p50) | 1.11 ms ✱ | 69.1 ms | 17.3 ms | 62× better | 16× better |
| Throughput, 100 conversations: Messages per second | 14,738 ✱ | 496 | 1,186 ✱ | 30× better | 12× better |
| Throughput, 500 conversations: Messages per second | 5,776 ✱ | 886 | 965 ✱ | 6.5× better | 6.0× better |
| Throughput, 4 KB messages: Messages per second | 10,392 ✱ | 184 | 416 | 57× better | 25× better |
| Fixed-rate messaging: Highest rate kept (p99 < 100 ms, none lost) | 8,000 | < 250 | 500 | > 32× better | 16× better |
| Group chats: Deliveries per second at that rate | 32,000 ✱ | 8,000 | < 200 | 4.0× better | > 160× better |
| Presence: Presence deliveries per second at that rate | 64,000 | 16,000 | 4,000 ✱ | 4.0× better | 16× better |
| Server pings: Pings answered per second | 139,750 | 26,474 | 6,270 ✱ | 5.3× better | 22× better |
| History catch-up: History pages per second | 1,523 ✱ | 2.80 | 62.0 ✱ | 544× better | 25× better |
| Offline messages: Sign-in to all 50 messages, typical (p50) | 55.0 ms | 346 ms | 741 ms ✱ | 6.3× better | 13× better |
| Stream resumption: Resumption, typical (p50) | 15.9 ms ✱ | 1,090 ms | 350 ms ✱ | 68× better | 22× better |
| Community server day: Server CPU | 12.6% ✱ | 71.5% | 71.5% ✱ | 5.7× better | 5.7× better |
| Idle connections: Memory per connection | 25.3 KiB ✱ | 167 KiB | 33.0 KiB | 6.6× better | 1.3× better |

## History off: routing only

The same servers with message history turned off, which measures how fast each one moves
stanzas between people.

| Test | Quark | ejabberd | Prosody | Quark vs ejabberd | Quark vs Prosody |
|---|---|---|---|---|---|
| Message round trip: Round trip, typical (p50) | 0.322 ms | 1.16 ms ✱ | 3.86 ms | 3.6× better | 12× better |
| Throughput, 100 conversations: Messages per second | 137,511 | 16,876 | 8,887 | 8.1× better | 15× better |
| Throughput, 500 conversations: Messages per second | 129,123 | 13,771 ✱ | 6,537 ✱ | 9.4× better | 20× better |
| Throughput, 4 KB messages: Messages per second | 39,435 ✱ | 13,437 | 1,482 ✱ | 2.9× better | 27× better |
| Fixed-rate messaging: Highest rate kept (p99 < 100 ms, none lost) | ≥ 128,000 | 8,000 ✱ | 4,000 ✱ | ≥ 16× better | ≥ 32× better |
| Group chats: Deliveries per second at that rate | 64,000 | 16,000 | < 200 | 4.0× better | > 320× better |
| Community server day: Server CPU | 4.50% ✱ | 13.2% ✱ | 16.8% ✱ | 2.9× better | 3.7× better |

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
| Sign-ins per second | 898 | 141 | 172 | 99.8 ✱ |
| Sign-in time, typical (p50) (ms) | 109 | 700 | 528 | 971 ✱ |
| Sign-in time, slowest 1% (p99) (ms) | 136 ✱ | 1,004 | 1,303 ✱ | 1,319 ✱ |
| Server CPU (%) | 167 | 181 | 169 | 92.0 |
| Failed sign-ins | 0 | 0 | 0 | 0 |

- Mechanism used: Quark PLAIN, ejabberd PLAIN, ejabberd, SQLite PLAIN, Prosody PLAIN.

### Sign-ins, strongest SCRAM each server offers, 100 at once

| | Quark | ejabberd | ejabberd, SQLite | Prosody |
|---|---|---|---|---|
| Sign-ins per second | 2,357 ✱ | 115 | 145 | 116 ✱ |
| Sign-in time, typical (p50) (ms) | 40.2 ✱ | 848 | 651 ✱ | 815 ✱ |
| Sign-in time, slowest 1% (p99) (ms) | 67.1 ✱ | 1,237 ✱ | 1,581 | 1,188 ✱ |
| Authentication step, typical (ms) | 11.8 ✱ | 709 | 183 ✱ | 50.9 ✱ |
| Server CPU (%) | 150 ✱ | 181 | 172 | 92.4 |
| Failed sign-ins | 0 | 0 | 0 | 0 |

- Mechanism used: Quark SCRAM-SHA-512, ejabberd SCRAM-SHA-512, ejabberd, SQLite SCRAM-SHA-512, Prosody SCRAM-SHA-1.
- Servers that send a new salt on every sign-in (ejabberd, ejabberd, SQLite) make the client hash the password each time; that client time is left out of the sign-in times.

### Message round trip at light load: 10 conversations, 1 message in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Round trip, typical (p50) (ms) | 1.11 ✱ | 0.322 | 69.1 | 18.8 ✱ | 1.16 ✱ | 17.3 | 3.86 |
| Round trip, slowest 1% (p99) (ms) | 2.93 ✱ | 0.684 ✱ | 118 | 35.1 ✱ | 2.51 ✱ | 30.8 ✱ | 5.98 |
| Round trip, slowest 0.1% (p99.9) (ms) | 4.58 ✱ | 1.50 ✱ | 134 | 49.4 ✱ | 4.83 ✱ | 40.2 ✱ | 8.51 ✱ |
| Round trip, worst (ms) | 8.53 ✱ | 9.31 ✱ | 140 | 58.2 ✱ | 13.3 ✱ | 42.6 ✱ | 19.1 ✱ |
| Messages per second | 16,306 ✱ | 58,972 | 292 | 1,026 ✱ | 16,534 ✱ | 1,010 | 5,225 ✱ |

### Messages/s: 100 conversations, 10 in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Messages per second | 14,738 ✱ | 137,511 | 496 | 1,012 | 16,876 | 1,186 ✱ | 8,887 |
| Round trip, typical (p50) (ms) | 123 ✱ | 14.4 | 3,588 | 1,942 | 116 ✱ | 1,614 | 220 |
| Round trip, slowest 1% (p99) (ms) | 338 ✱ | 22.7 | 5,079 | 2,174 | 204 ✱ | 1,991 ✱ | 313 ✱ |
| Server CPU (%) | 155 | 198 | 149 | 101 | 199 | 99.6 | 99.5 |

### Messages/s: 500 conversations, 10 in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Messages per second | 5,776 ✱ | 129,123 | 886 | 1,083 | 13,771 ✱ | 965 ✱ | 6,537 ✱ |
| Round trip, typical (p50) (ms) | 1,696 ✱ | 75.3 | 10,289 | 9,503 | 709 ✱ | 10,420 ✱ | 1,548 ✱ |
| Round trip, slowest 1% (p99) (ms) | 2,089 | 136 | 12,648 | 13,566 | 1,090 ✱ | 15,139 ✱ | 1,794 ✱ |
| Server CPU (%) | 115 | 198 | 154 | 104 | 198 | 99.4 | 99.4 |

### Messages/s with 4 KB messages: 50 conversations, 10 in flight each

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Messages per second | 10,392 ✱ | 39,435 ✱ | 184 | 379 | 13,437 | 416 | 1,482 ✱ |
| Megabytes per second (MB/s) | 42.6 ✱ | 162 ✱ | 0.752 | 1.55 | 55.0 | 1.71 | 6.07 ✱ |
| Round trip, typical (p50) (ms) | 122 ✱ | 25.0 ✱ | 5,734 | 2,736 | 73.2 | 2,441 | 684 |
| Round trip, slowest 1% (p99) (ms) | 245 ✱ | 45.3 ✱ | 7,766 | 3,457 | 138 | 2,700 | 823 ✱ |
| Server CPU (%) | 181 | 179 ✱ | 133 | 77.9 | 198 | 99.3 | 99.5 |

### Fixed-rate one-to-one messaging: highest rate with p99 under 100 ms and nothing lost

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Highest rate kept (p99 < 100 ms, none lost) (msg/s) | 8,000 | ≥ 128,000 | < 250 | 500 | 8,000 ✱ | 500 | 4,000 ✱ |

<details><summary>Every step (median p99 ms; ✗ = failed: late, lost, or the senders fell behind)</summary>

| offered/s | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| 250 | 1.75 · CPU 13% | 1.62 · CPU 4% | 1,352 ✗ · CPU 136% | 18.8 · CPU 40% | 2.13 · CPU 12% | 34.0 · CPU 42% | 17.0 · CPU 12% |
| 500 | 1.80 · CPU 25% | 1.64 · CPU 8% |  | 26.2 · CPU 70% | 2.35 · CPU 20% | 56.1 · CPU 68% | 19.3 · CPU 21% |
| 1,000 | 1.80 · CPU 40% | 1.61 · CPU 13% |  | 1,384 ✗ · CPU 94% | 2.16 · CPU 32% | 602 ✗ · CPU 99% | 20.1 · CPU 39% |
| 2,000 | 1.80 · CPU 66% | 1.58 · CPU 22% |  |  | 2.61 · CPU 57% |  | 20.6 · CPU 59% |
| 4,000 | 2.48 · CPU 93% | 1.64 · CPU 36% |  |  | 3.41 · CPU 92% |  | 66.0 ✗ · CPU 95% |
| 8,000 | 4.26 · CPU 133% | 1.64 · CPU 50% |  |  | 8.51 · CPU 133% |  | 905 ✗ · CPU 99% |
| 16,000 | 432 ✗ · CPU 162% | 1.72 · CPU 77% |  |  | 108 ✗ · CPU 197% |  |  |
| 32,000 |  | 3.89 · CPU 118% |  |  | 4,358 ✗ · CPU 199% |  |  |
| 64,000 |  | 2.90 · CPU 184% |  |  |  |  |  |
| 128,000 |  | 26.5 · CPU 196% |  |  |  |  |  |

</details>

### Group chats: 100 rooms of 20 people, every post delivered to all 20

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Highest posting rate kept (posts/s) | 1,600 ✱ | 3,200 | 400 | 200 | 800 | < 10 | < 10 |
| Deliveries per second at that rate | 32,000 ✱ | 64,000 | 8,000 | 4,000 | 16,000 | < 200 | < 200 |

<details><summary>Every step (median p99 ms; ✗ = failed: late, lost, or the senders fell behind)</summary>

| offered/s | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| 10 | 2.42 · CPU 2% | 2.32 · CPU 1% | 7.26 · CPU 5% | 9.15 · CPU 6% | 5.34 · CPU 4% | 119 ✗ · CPU 13% | 109 ✗ · CPU 10% |
| 25 | 2.48 · CPU 4% | 3.66 · CPU 3% | 7.52 · CPU 13% | 10.8 · CPU 16% | 6.18 · CPU 11% | 108 ✗ · CPU 28% | 80.4 · CPU 18% |
| 50 | 3.09 · CPU 7% | 2.19 · CPU 6% | 6.82 · CPU 21% | 11.3 · CPU 27% | 5.66 · CPU 17% |  | 94.7 · CPU 28% |
| 100 | 2.26 · CPU 12% | 2.06 · CPU 9% | 8.38 · CPU 41% | 12.5 · CPU 47% | 6.62 · CPU 33% |  | 102 ✗ · CPU 56% |
| 200 | 2.38 · CPU 23% | 2.29 · CPU 16% | 13.9 · CPU 77% | 23.2 · CPU 84% | 8.16 · CPU 61% |  |  |
| 400 | 2.64 · CPU 40% | 2.48 · CPU 30% | 36.6 · CPU 137% | 1,827 ✗ · CPU 134% | 17.8 · CPU 109% |  |  |
| 800 | 3.34 · CPU 71% | 2.38 · CPU 54% | 5,079 ✗ · CPU 176% |  | 90.6 · CPU 164% |  |  |
| 1,600 | 4.96 · CPU 121% | 3.73 · CPU 91% |  |  | 6,783 ✗ · CPU 189% |  |  |
| 3,200 | 132 ✗ · CPU 183% | 9.28 · CPU 150% |  |  |  |  |  |
| 6,400 | 2,998 ✗ · CPU 178% | 2,441 ✗ · CPU 174% |  |  |  |  |  |

</details>

### Presence: a status change reaches 20 contacts

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Highest status-change rate kept | 3,200 | 800 | 200 ✱ |
| Presence deliveries per second at that rate | 64,000 | 16,000 | 4,000 ✱ |

<details><summary>Every step (median p99 ms; ✗ = failed: late, lost, or the senders fell behind)</summary>

| offered/s | Quark | ejabberd | Prosody |
|---|---|---|---|
| 25 | 3.70 · CPU 3% | 4.58 · CPU 7% | 35.1 · CPU 10% |
| 50 | 2.54 · CPU 5% | 3.82 · CPU 13% | 45.3 · CPU 20% |
| 100 | 2.64 · CPU 10% | 4.02 · CPU 24% | 45.3 · CPU 38% |
| 200 | 2.32 · CPU 17% | 4.77 · CPU 47% | 58.6 · CPU 67% |
| 400 | 2.45 · CPU 31% | 7.39 · CPU 81% | 232 ✗ · CPU 99% |
| 800 | 2.45 · CPU 51% | 30.6 · CPU 129% | 7,897 ✗ · CPU 100% |
| 1,600 | 2.51 · CPU 86% | 2,540 ✗ · CPU 196% |  |
| 3,200 | 9.66 · CPU 143% |  |  |
| 6,400 | 815 ✗ · CPU 185% |  |  |

</details>

### Server pings (XEP-0199): 50 clients, 10 in flight each

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Pings answered per second | 139,750 | 26,474 | 6,270 ✱ |
| Round trip, typical (p50) (ms) | 3.47 | 18.3 | 77.3 ✱ |
| Round trip, slowest 1% (p99) (ms) | 7.33 ✱ | 32.4 ✱ | 122 ✱ |
| Server CPU (%) | 192 | 193 | 99.3 |

### History catch-up (XEP-0313): 20 people page back 50 messages at a time

| | Quark | ejabberd | ejabberd, SQLite | Prosody |
|---|---|---|---|---|
| History pages per second | 1,523 ✱ | 2.80 | 414 ✱ | 62.0 ✱ |
| Page load time, typical (p50) (ms) | 13.1 ✱ | 7,176 ✱ | 47.9 ✱ | 317 ✱ |
| Page load time, slowest 1% (p99) (ms) | 25.5 ✱ | 10,551 ✱ | 87.6 ✱ | 420 ✱ |
| Server CPU (%) | 169 | 156 | 199 | 99.4 |
| Short or failed pages | 0 | 0 | 0 | 0 |

### Offline messages: 50 people sign in to 50 waiting messages each

| | Quark | ejabberd | ejabberd, SQLite | Prosody |
|---|---|---|---|---|
| Sign-in to all 50 messages, typical (p50) (ms) | 55.0 | 346 | 473 | 741 ✱ |
| Sign-in to all 50 messages, slowest 1% (p99) (ms) | 179 ✱ | 387 | 553 ✱ | 1,319 ✱ |
| Storing 50 messages, typical (p50) (ms) | 354 ✱ | 2,408 ✱ | 3,523 ✱ | 3,621 ✱ |
| Storing 50 messages, slowest 1% (p99) (ms) | 436 ✱ | 3,097 | 3,746 ✱ | 4,882 ✱ |
| Messages never delivered | 0 | 0 | 0 | 0 |

### Reconnecting phones: stream resumption (XEP-0198), 200 at a time

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Resumption, typical (p50) (ms) | 15.9 ✱ | 1,090 | 350 ✱ |
| Resumption, slowest 1% (p99) (ms) | 28.5 ✱ | 1,253 | 432 ✱ |
| Full sign-in, for comparison, typical (p50) (ms) | 161 ✱ | 379 ✱ | 432 ✱ |
| Failed resumptions | 0 | 0 | 0 |

### A day on a community server: 1,000 people online, 200 messages/s, 50 pings/s

| | Quark | Quark, history off | ejabberd | ejabberd, SQLite | ejabberd, history off | Prosody | Prosody, history off |
|---|---|---|---|---|---|---|---|
| Server CPU (% of a core) | 12.6 ✱ | 4.50 ✱ | 71.5 | 37.4 | 13.2 ✱ | 71.5 ✱ | 16.8 ✱ |
| CPU time per 1,000 messages (ms) | 640 ✱ | 234 ✱ | 3,742 | 1,913 | 680 ✱ | 3,639 ✱ | 853 ✱ |
| Delivery, typical (p50) (ms) | 0.446 ✱ | 0.322 ✱ | 3.22 ✱ | 2.74 | 0.636 | 64.3 ✱ | 0.588 ✱ |
| Delivery, slowest 1% (p99) (ms) | 0.844 ✱ | 0.668 ✱ | 17.0 ✱ | 16.8 ✱ | 1.21 | 2,572 ✱ | 42.8 ✱ |
| Server memory (MiB) | 179 ✱ | 197 | 410 | 329 ✱ | 412 | 169 | 168 |
| Messages lost | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

### Memory: 5,000 people signed in and idle

| | Quark | ejabberd | Prosody |
|---|---|---|---|
| Memory per connection (KiB) | 25.3 ✱ | 167 | 33.0 |
| Server memory with everyone online (MiB) | 304 | 1,174 | 330 |
| Server memory before (MiB) | 180 ✱ | 348 ✱ | 169 |
| Server CPU while idle (%) | 1.10 ✱ | 2.20 ✱ | 0.8 ✱ |
| Sign-in time, 200 at once, typical (p50) (ms) | 618 | 1,663 | 1,352 ✱ |
| Failed sign-ins | 0 | 0 | 0 |

## Setup

- Run on 2026-11-30 22:05:49 UTC, profile `standard`, 3 round(s), took 184 min.
- Intel(R) Xeon(R) Processor @ 2.10GHz, 4 CPUs, 16 GiB, Linux 6.18.44-fc-v880, Docker 29.9.3.
- Each server on CPUs 0-1 with 4g of memory; the load generator on CPUs 2-3.
- Versions: Quark: quark 0.4.0, Quark, history off: quark 0.4.0, ejabberd: ejabberd 26.9.0, ejabberd, SQLite: ejabberd 26.9.0, ejabberd, history off: ejabberd 26.9.0, Prosody: Prosody 13.0, Prosody, history off: Prosody 13.0.
- Quark built from commit `fcc7331`.
- ejabberd image: `ghcr.io/processone/ejabberd:26.09` (`ghcr.io/processone/ejabberd@sha256:ec5cf7bc85627fd9bde47309a34600d6c16895e9808807ec9ff57426f2508115`)
- prosody image: `prosodyim/prosody:13.0` (`prosodyim/prosody@sha256:12bc0b9b5ff8e2198557e53c7261dce90728557ecf0f1906c4eea3869a6bee44`)
- quark image: `quark-bench:local` (`quark-bench@sha256:14f01c727f8ab2d022fdd365da2b98b318c2df8bc6372684c634659209302682`)

