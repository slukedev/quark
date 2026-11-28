# Quark vs ejabberd vs Prosody: XMPP server benchmark

Reproducible speed/throughput/memory comparison, run on leech (i7-8700, 6c/12t, 23 GB, SATA SSD)
on 2026-11-28.

Images used for the published results (pin these to reproduce exactly):

| server | image | version |
|---|---|---|
| ejabberd | `ghcr.io/processone/ejabberd@sha256:1842577c33c8088ea15a2a7f940a7b8ffcfb09a4d1c0e713caf03df663f3b069` | 26.09 |
| Quark | `ghcr.io/slukedev/quark@sha256:89e9ef60a134d54d95366ccee9d30321dccda9792ec0cf40a755f8849ba86ff6` | 0.3.0 |
| Prosody | `prosodyim/prosody@sha256:de851f4e2ef5aeb369fbd295f778a9d7320a8a2782637286befa35e2e571920a` | 13.0 (nightly build 106) |

```bash
EJABBERD_IMAGE=ghcr.io/processone/ejabberd@sha256:1842577c33c8088ea15a2a7f940a7b8ffcfb09a4d1c0e713caf03df663f3b069 \
QUARK_IMAGE=ghcr.io/slukedev/quark@sha256:89e9ef60a134d54d95366ccee9d30321dccda9792ec0cf40a755f8849ba86ff6 \
PROSODY_IMAGE=prosodyim/prosody@sha256:de851f4e2ef5aeb369fbd295f778a9d7320a8a2782637286befa35e2e571920a \
./setup.sh
```

## Results

Each server ran alone (the others paused) on the same 4 cores (`--cpuset-cpus 0-3`, 4 GB cap);
the load generator ran on cores 6–11. Per-client rate limits were lifted on all three servers
(see "Fairness" below). Full numbers: `results/final-table.txt`; raw JSON: `results/final.jsonl`.

**Default settings, message history on:**

| test | ejabberd | Prosody | Quark | Quark vs ejabberd | Quark vs Prosody |
|---|---|---|---|---|---|
| Message round trip, 10 pairs (p50) | 83.7 ms | 15.3 ms | **0.67 ms** | 125× | 23× |
| Sign-ins/s, 200 at once | 269 | 128 | **509** | 1.9× | 4.0× |
| Throughput, 50 senders × 1 | 376 msg/s | 1,116 msg/s | **7,881 msg/s** | 21× | 7.1× |
| Throughput, 100 senders × 10 | 384 msg/s | 1,341 msg/s | **4,943 msg/s** | 13× | 3.7× |
| Throughput, 500 senders × 10 | 938 msg/s | 1,074 msg/s | **2,388 msg/s** | 2.5× | 2.2× |
| Memory per idle connection | 197 KiB | 68 KiB | **39 KiB** | 5.1× less | 1.8× less |

**Message history off (routing only):**

| test | ejabberd | Prosody | Quark | Quark vs ejabberd | Quark vs Prosody |
|---|---|---|---|---|---|
| Message round trip, 10 pairs (p50) | 0.77 ms | 2.0 ms | **0.21 ms** | 3.7× | 9.5× |
| Throughput, 50 senders × 1 | 25,920 msg/s | 4,379 msg/s | **90,162 msg/s** | 3.5× | 21× |
| Throughput, 100 senders × 10 | 25,967 msg/s | 7,478 msg/s | **166,858 msg/s** | 6.4× | 22× |
| Throughput, 500 senders × 10 | 23,858 msg/s | 6,320 msg/s | **162,729 msg/s** | 6.8× | 26× |

ejabberd with all data in SQLite (WAL), the backend its config recommends for the archive:
37.6 ms round trip, ~460–506 msg/s at every load level (one database writer).

## What it does

`setup.sh` starts benchmark copies of the servers (production instances are not touched) on an
isolated Docker network `xmppbench`, each with 5000 users `bench1..bench5000` / `benchpass`.

| variant | what it is |
|---|---|
| `ejabberd` | image's stock `ejabberd.yml`, changes: host `ejabberd.bench`, `c2s_shaper: none`. Mnesia storage, message archive (`mod_mam`) on. |
| `ejabberd-sqlite` | same, all data in SQLite (`servers/ejabberd/ejabberd-sqlite.yml`), DB file pre-created in WAL mode. |
| `ejabberd-noarch` | same as `ejabberd` with `mod_mam` removed. |
| `quark` | stock Quark, `log = "info"`, history kept 3 months (default), `[limits]` raised (`servers/quark/quark.toml`). |
| `quark-noarch` | same, history `off`. |
| `prosody` | stock image config, archive on (`PROSODY_RETENTION_DAYS=7` enables `mod_mam`), c2s rate limit lifted, internal file storage. |
| `prosody-noarch` | same, no archive. |

`loadgen/` is a dependency-free Go XMPP client (`main.go`). Each client does the full sign-in a
chat app does (TCP, STARTTLS, TLS 1.3, SASL PLAIN, bind, presence, waiting for its own presence
echo). `run.sh` pauses every server but the one measured, runs the scenarios, samples the
server's CPU and memory with `docker stats`, and appends JSON lines to `results/`.
`report.py` prints the table.

| scenario | what it measures |
|---|---|
| `login-c50`, `login-c200` | 2000 full sign-ins, 50 / 200 at a time: sign-ins/s and sign-in latency |
| `latency` | 10 pairs, 1 message in flight each: round-trip latency at light load |
| `tput-50x1` | 50 pairs, 1 in flight each |
| `tput-100x10`, `tput-500x10` | 100 / 500 pairs, 10 in flight each: routed messages/s under load |
| `idle-5000` | 5000 signed-in idle clients: memory per connection |

Messages are `type='chat'` with a 100-byte body. A round trip is A → server → B → server → A and
counts as 2 routed messages.

## Run it

```bash
cd xmpp-bench
./setup.sh                                  # ~20 min for all 7 variants, mostly creating users
./run.sh                                    # ~25 min, prints the table at the end
SERVERS="quark prosody" ./run.sh            # some servers
SCENARIOS="latency idle-5000" ./run.sh      # some scenarios
REPEAT=3 ./run.sh                           # medians over 3 rounds
python3 report.py results/<file>.jsonl
```

Ad-hoc run (any flag in `loadgen/main.go`):

```bash
docker run --rm --network xmppbench xmppbench:local -addr bench-quark:5222 -domain quark.bench -scenario msg -pairs 200 -window 10 -duration 30s
```

Diagnostic flags: `-tls=false` (plaintext, needs a server that allows it), `-quickack` (rules out
delayed-ACK stalls on the client side).

Clean up:

```bash
docker rm -f $(docker ps -aq --filter name=bench-) && docker volume rm $(docker volume ls -q --filter name=bench-) && docker network rm xmppbench
```

## Fairness: limits that had to be lifted

All load comes from one IP, so per-client and per-address protections would measure the
protection, not the server. Each server's were lifted the same way:

- **ejabberd**: stock `c2s_shaper` caps each client at 3 KB/s → set to `none`.
- **Quark**: `c2s_bytes_per_sec` (default 64 KiB/s) and the undocumented
  `max_unauthenticated_per_ip` raised. With defaults, 200 simultaneous sign-ins from one address
  are refused ("Too many connections are signing in from your address"), and the 64 KiB/s limit
  throttled the light-load latency test (2.97 ms instead of 0.67 ms). Default-limit results are
  kept in `results/run1.jsonl` for reference.
- **Prosody**: stock `limits` caps each client at 10 KB/s → `PROSODY_C2S_RATE_LIMIT=100mb/s`.
  The image's entrypoint starts Prosody through `runuser`, whose PAM limits drop the open-files
  soft limit to 1024; stock Prosody in this image fails past ~1000 clients ("Too many open
  files"). `setup.sh` starts Prosody directly as its user so it gets the container's limit.

## Findings

- **Quark leads every test.** The largest gaps are round-trip latency vs stock ejabberd (125×)
  and routing throughput vs Prosody (26×).
- **ejabberd's bottleneck is its message archive.** With `mod_mam` on Mnesia, routing drops from
  ~26k msg/s to a few hundred, getting slower as the archive grows. SQLite doesn't fix it: one
  writer, ~500 msg/s. Without the archive ejabberd routes ~26k msg/s on 4 cores.
- **Prosody is single-threaded**, so it is limited to ~1 core whatever it's given (CPU ~100% of
  400%). Its archive costs it ~7× in latency.
- **Quark's history storage contends under load.** With history on, throughput falls from
  18.7k msg/s (20 clients) to 2.4k msg/s (1000 clients) while CPU drops to ~1 core: more
  concurrent writers make it slower. With history off it scales to ~167k msg/s.
- Both ejabberd and Quark default limits (above) are worth knowing about for real deployments.
