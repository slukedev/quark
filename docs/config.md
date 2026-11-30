# Configuration

Quark reads `quark.toml` (default `/etc/quark/quark.toml`, or `--config` / `QUARK_CONFIG`). Every
key is optional. On first start without a file, Quark writes a starter one from the environment.

Day-to-day chat settings (who can sign up, a minimum password length, the account lockout,
history, group chats, files, push, the push server, federation, web, calls, welcome message,
admin contact) are **not** in this file: they live in the database, apply
live, and are changed with `quark ctl` (`settings.set`) or Gluon. A `[host.settings]` table only
seeds them for a domain Quark hasn't seen before.

## Environment

| Variable | Effect |
|---|---|
| `QUARK_CONFIG` | Path of the config file. |
| `QUARK_DOMAIN` | Comma-separated domains to serve, added to those in the file. |
| `QUARK_ADMINS` | Comma-separated admin JIDs (each added to its domain). |
| `QUARK_DATA_DIR` | Overrides `server.data_dir`. |
| `QUARK_CERT_DIR` | Overrides `tls.cert_dir`. |
| `QUARK_LISTEN_HTTPS` | Comma-separated addresses for `listen.https`, e.g. `[::]:5443`. |
| `QUARK_PROXY_PROTOCOL` | Comma-separated networks for `listen.proxy_protocol`, e.g. `172.16.0.0/16`. |
| `QUARK_PUBLIC_URL` | Overrides `http.public_url`, e.g. `https://chat.example.com` for a container that publishes `listen.https` on another port (see [Upload links](#upload-links)). |
| `QUARK_ACME` | Turns `[acme]` on with a directory: `letsencrypt`, `letsencrypt-staging` or a URL; `off` turns it off. |
| `QUARK_ACME_EMAIL` | Overrides `acme.email`. |
| `QUARK_TURN_UDP_BIND` | Overrides `turn.udp_bind`. |
| `QUARK_TURN_PORT`, `QUARK_TURN_RELAY_MIN`, `QUARK_TURN_RELAY_MAX` | Move the call relay (`turn.listen` port and relay range). In a container, publish them with the same numbers outside and inside. |
| `QUARK_LOG` | Overrides `server.log` (a `tracing` filter, e.g. `quark=debug`). |
| `QUARK_INSTALL` | How Quark was installed, which decides where updates go ([dashboard.md](dashboard.md#updates)): `binary` replaces itself, `volume` (what the image sets) installs onto the data volume, `container` only reports. Without it, a container counts as `container`. |
| `QUARK_UPDATE_DIR` | With `volume`: where updates are kept (`/var/lib/quark/bin`). |
| `QUARK_WEB_DIST` | At build time: the dashboard UI to embed, instead of `web/dist`. |
| `QUARK_PUSH_GATEWAY_SECRET` | Overrides `push_gateway.secret`, so it can come from a secret store. |
| `QUARK_TURN_EXTERNAL_IP` | Overrides `turn.external_ip`: the public IP the call relay advertises. Needed in Docker and behind NAT. |
| `QUARK_TRUSTED_PROXIES` | Comma-separated IPs or networks that replace `http.trusted_proxies` (not added to it), e.g. `172.20.0.5` or `172.20.0.0/16`. Empty means no change. |
| `QUARK_PUBLIC_C2S_PORT`, `QUARK_PUBLIC_C2S_TLS_PORT`, `QUARK_PUBLIC_S2S_PORT`, `QUARK_PUBLIC_S2S_TLS_PORT` | Override the `[public]` ports: where a container's listeners are published, when that isn't 5222, 5223, 5269 and 5270 (see [Public ports and SRV records](#public-ports-and-srv-records)). |

## Reference

```toml
[server]
data_dir = "/var/lib/quark"   # database, uploads, admin socket, self-signed certificates
log = "info"

[[host]]
domain = "chat.example.com"
admins = ["you@chat.example.com"]   # outrank roles set through the admin API
[host.settings]                     # optional seed, Gluon's ChatSettings shape (snake or camel case)
sign_up = "invite"                  # closed | invite | open
history = "3m"                      # off | 1w | 1m | 3m | 1y | never
min_password = { on = false, length = 8 }           # off: any password but an empty one
lockout = { on = false, tries = 10, minutes = 5 }   # dashboard waits per account; off by default

[listen]
c2s = ["[::]:5222"]        # clients, STARTTLS
c2s_tls = ["[::]:5223"]    # clients, TLS from the first byte (XEP-0368)
s2s = ["[::]:5269"]        # other servers
s2s_tls = ["[::]:5270"]
http = ["[::]:5280"]       # WebSocket, BOSH, uploads, invite pages, metrics (plain HTTP; put a TLS proxy in front)
https = []                 # the same with Quark's own TLS, e.g. ["[::]:5443"]; plain http then redirects here
proxy_protocol = []        # networks of TCP proxies that send PROXY v2 headers, e.g. ["172.16.0.0/16"] (see below)

[limits]
c2s_stanza_bytes = 262144         # also caps PEP items and node list replies, with s2s_stanza_bytes; 32 KB before signing in
s2s_stanza_bytes = 524288         # a stanza may also hold one element, attribute or text per 16 bytes of these
c2s_bytes_per_sec = 65536       # sustained, with a 4x burst; also caps in-band file transfers (Pidgin)
auth_timeout_secs = 60
resume_secs = 600               # how long a dropped phone can resume its session
max_queue = 10000               # stanzas queued for a slow client before it's cut off
max_sessions_per_account = 64
max_unauthenticated = 2000      # client connections signing in at once (TCP, WebSocket and BOSH together)
max_unauthenticated_per_ip = 64 # of those, from one address (IPv6: per /64); more are closed at once
auth_failures_per_minute = 10   # per address; every wrong password counts, also one retried with another mechanism
registrations_per_hour = 5      # per address (IPv6: per /64) for open sign-up; 4x for members' invites, 4x that in attempts; 20x per trusted_networks address
trusted_networks = []           # shared addresses (Movim, Trillian, carrier-grade NAT), e.g. ["203.0.113.0/24"]; see below

[tls]
cert_dir = "/etc/quark/certs"   # <domain>.crt + <domain>.key, or <domain>/fullchain.pem + privkey.pem; reloaded on change
require_c2s = true              # false: some apps (Movim) then sign in without TLS (see below)
self_signed_fallback = true

[http]
public_url = "https://chat.example.com"   # where clients reach the web listener; see "Upload links" below
admin_api = false                         # POST /admin/api with the token in <data_dir>/admin.token
trusted_proxies = ["127.0.0.0/8", "::1"]  # reverse proxies whose X-Forwarded-For/-Proto count (see below)
metrics = true                            # /metrics for loopback, or private clients through a trusted proxy (see below)
metrics_token = "long-random-string"      # optional: /metrics then needs "Authorization: Bearer <token>", from anywhere
strip_photo_metadata = false              # strip EXIF/GPS from JPEG uploads (breaks shared file hashes; see below)

[public]                      # ports the listeners are published at, for the SRV self-check (see below)
c2s_port = 5322               # each defaults to the port of the first address in its [listen] list
c2s_tls_port = 5323
s2s_port = 5369
s2s_tls_port = 5370

[dashboard]                   # docs/dashboard.md
enabled = true
session_hours = 12            # idle lifetime of a sign-in; at most 168 (a week, also the absolute cap)

[update]                      # docs/dashboard.md#updates
auto = "notify"               # off | notify | install
channel = "stable"            # stable (tagged releases) | edge (every commit on main)

[acme]                        # certificates from Let's Encrypt (see below)
enabled = false
directory = "letsencrypt"     # letsencrypt | letsencrypt-staging | a directory URL
email = "you@example.com"     # optional contact for the CA account
renew_days = 30               # renew this long before expiry (or with a third of the life left)
ca_file = "/etc/quark/ca.pem" # optional: the CA certificate of a private ACME server's HTTPS

[s2s]
require_tls = true
require_valid_certs = false   # true: only servers whose certificate verifies (no self-signed)
idle_secs = 900
blocked = ["spam.example"]
allow_networks = []           # private networks other servers may be found at through DNS, e.g. ["10.0.0.0/8"]
max_incoming = 2000           # connections other servers open to this one, at once
max_outgoing = 2000           # other servers this one connects to at once; past it, messages to new ones bounce

[s2s.routes]                  # fixed addresses instead of DNS (always followed, private ones too)
"chat.internal" = "10.0.0.5:5269"   # or "tls://10.0.0.5:5270" for direct TLS

[push_gateway]                # where the push server sends wake-ups (see below)
url = "https://push.example.com/api/xmpp"   # plain http:// only to this machine (127.0.0.1, ::1, localhost)
key_id = "chat.example.com"   # names this server to the gateway
secret = "…"                  # at least 32 characters, shared with the gateway (or QUARK_PUSH_GATEWAY_SECRET)
keep_days = 30                # devices neither registered nor pushed to for this long are forgotten
max_devices = 10              # per account; the least recently used goes first
pushes_per_minute = 20        # per device, in bursts of as many

[turn]
enabled = true
listen = "0.0.0.0:3478"
udp_bind = "fly-global-services"   # optional: bind UDP here instead (an IP or a name), TCP stays on listen
public_host = "turn.example.com"   # optional, defaults to the calls host
external_ip = "203.0.113.7"        # when behind NAT or in Docker (or QUARK_TURN_EXTERNAL_IP)
relay_min = 49160
relay_max = 49200

[turn.quota]
allocations = 1000            # relayed addresses open at once, in total
allocations_per_user = 16     # per account, but at most an eighth of the port range (min 2)
kbps = 10000                  # per relayed address, both directions; 0 for no limit
max_lifetime_secs = 3600

[turn.peers]
allow_private = false         # relay to 10/8, 172.16/12, 192.168/16, 100.64/10, fc00::/7
allow_loopback = false        # tests only
allow = []                    # networks always allowed, e.g. ["10.1.0.0/16"]
deny = []                     # networks never relayed to
```

The relay only sends where `turn.peers` allows. Loopback, link-local, cloud metadata endpoints,
multicast and reserved ranges are always refused. So are all of the machine's own addresses
(every interface, docker bridges included, re-listed every 30 seconds), except the relay's own
relayed ports, which is how two callers on the same server reach each other.

Private networks are off by default. Turning `allow_private` on lets any account send UDP to
every device on the server's networks (the router, a NAS, containers). Calls don't need it: two
phones on the same home Wi-Fi either connect directly or, when that fails, meet through their
relayed addresses on this server. Turn it on, or better list the networks in `allow`, only if
peers really live on a private network the server can route to, such as a VPN.

Without `external_ip`, relayed addresses are advertised at the address the machine uses to reach
the client. Inside a container or behind NAT that is a private address phones on the internet
can't reach, so calls that need the relay fail; the server logs a warning the first time it
hands one out. Set `external_ip` (or `QUARK_TURN_EXTERNAL_IP`) to the public address. The relay
treats it as one of its own: peers there only reach its relayed ports.

Apps learn about the relay through XEP-0215, by name (`public_host`, else the calls host) and,
listed first, by address: `external_ip` when set, else what the name resolves to (looked up with
a 2-second limit and remembered for 5 minutes). Kaidan only understands addresses there.

Relayed addresses that never get a permission end after 3 minutes, so the ones phones open while
setting up a call and don't use give their ports back quickly. The listener on `[::]` also takes
IPv4 (UDP and TCP). TCP connections must authenticate within 30 seconds and one address (or IPv6
/64) may have at most 16 open.

Apps find the relay through the server (XEP-0215), except Pidgin and other libpurple apps, which
only look for a STUN server in DNS and can't use the relay's short-lived passwords. For their calls
through NAT, publish a `_stun._udp` SRV record for the chat domain pointing at the relay's port:

```
_stun._udp.chat.example.com. 3600 IN SRV 0 0 3478 turn.example.com.
```

### Unencrypted sign-in

With `tls.require_c2s = false`, STARTTLS is offered but not `<required/>`, and some apps take
that as optional: Movim signs in, password and all, without TLS. Keep the default unless every
client reaches the server over a network you trust (a VPN, or a TLS proxy on the same machine).

### Certificates from Let's Encrypt

With `[acme] enabled = true` Quark gets a certificate for every domain and component it serves
(`chat.example.com`, `rooms.chat.example.com`, `upload.chat.example.com`), each on its own, so a
name without DNS yet doesn't hold the others back. The CA checks each name over HTTP-01: it
fetches `http://<name>/.well-known/acme-challenge/...` on port 80, which must reach Quark's web
listener (directly, or through a proxy that passes that path on). Certificates are stored in
`<cert_dir>/<name>.acme/` and picked up like any other; until the first arrives the self-signed
one serves. A name that already has a valid certificate from elsewhere in `cert_dir` (Gluon
copying Caddy's) is left alone. The CA account lives in `<data_dir>/acme/`.

It all runs in the background: startup never waits for the CA. Renewal happens `renew_days`
before expiry, or once a third of the certificate's life is left if that's later, moved
forward by a random part of a day. A failure is retried after 10 minutes, then 20, 40 and so on
up to every 6 hours. Changes to `[acme]` apply on `reload`.

### Sign-in limits and shared addresses

Sign-in limits count per address (an IPv6 /64 is one address). `max_unauthenticated` caps the
connections that haven't signed in yet, from everyone together, and `max_unauthenticated_per_ip`
those from one address; a connection past either is closed before anything is read (the debug
log says which limit it hit). After `auth_failures_per_minute` wrong passwords (or FAST tokens)
from one address, everyone there waits a minute, right password or not
(`temporary-auth-failure`). Every wrong password counts, and each connection gets at most 5
tries. A client that retries one typo with every mechanism it has (Pidgin with Cyrus SASL tries
up to three) uses up that many counts; that is the price of not letting later guesses on a
connection go free. In-band sign-ups are limited by `registrations_per_hour`.

Some clients put many people behind one address: every user of a Movim instance connects from
the Movim host, Trillian's mobile and web apps from Cerulean's servers, and phones from a
carrier-grade NAT. Listing those networks in `trusted_networks` (`["203.0.113.0/24",
"2001:db8::/48"]`) makes failed sign-ins and sign-ups from there count per address and username,
so one person's typos don't lock out the rest, and lifts the per-address cap on connections
signing in (they still count toward `max_unauthenticated`). Sign-ups keep a per-address cap,
counted across usernames: one trusted address makes at most 20 times `registrations_per_hour`
accounts an hour (100 by default), so a script can't sign up name after name. Only list networks
you know: from them, guessing many accounts' passwords at once is only slowed per account.

### TCP proxies and the PROXY protocol

`listen.proxy_protocol` names the networks of proxies that pass TCP connections through and put
a PROXY protocol version 2 header first (Fly.io, HAProxy with `send-proxy-v2`, AWS NLB). It
applies to every TCP listener: clients, servers, web and the call relay. The header's source
address then counts as the client's for limits and logs. Connections from other addresses are
never read for a header, so no one else can claim an address. A connection from a listed
network without a header (a health check from the proxy's host) keeps its own address; a broken
header drops it. Version 1 (text) headers aren't read.

### Public ports and SRV records

Apps find a server by looking up `_xmpp-client._tcp.<domain>`, and other servers by
`_xmpp-server._tcp.<domain>`. Without a record they try the domain itself on port 5222 or 5269
(RFC 6120 §3.2). Direct TLS (`_xmpps-client._tcp`, `_xmpps-server._tcp`, XEP-0368) has no such
fallback: without a record, direct TLS just isn't used. So a container that publishes its
listeners on other ports (`-p 5322:5222`) needs SRV records, or apps and servers won't find it.

`[public]` says where each listener is reached from outside, and `QUARK_PUBLIC_C2S_PORT`,
`QUARK_PUBLIC_C2S_TLS_PORT`, `QUARK_PUBLIC_S2S_PORT` and `QUARK_PUBLIC_S2S_TLS_PORT` override it.
Each port defaults to the one the first address in the matching `[listen]` list uses, and a
listener whose list is empty has none. Ports must be between 1 and 65535.

Quark checks each domain's four SRV records against those ports: in the background at start,
every hour, and after a `reload` or a settings change. Server records aren't checked for a
domain with federation off, nor any records for domains without public DNS (IP addresses,
`localhost`, `*.test`, `*.example`, `*.local`, `*.internal`, `*.home.arpa`, names without a dot).
It finds:

- a STARTTLS port other than 5222 or 5269 without a record: a warning, since apps and servers
  try the standard port and miss this one;
- records that name none of the public port, standard or not: a warning;
- a STARTTLS record with the target `.` (service not offered) while the listener is on: a
  warning;
- no direct TLS record, or one with the target `.`: information only.

Each problem comes with the record to create: priority 0, weight 5, the public port, and as
target the host the existing record names, or the domain when there is none. A
lookup that fails (SERVFAIL, a timeout) counts as "couldn't check", never as missing. Warnings
are logged when the result changes, with the record, and show in the dashboard's overview and
the admin snapshot's `dns` field ([admin-api.md](admin-api.md#snapshot)).

For a compose file that publishes `5322:5222`, `5323:5223` and `5369:5269` for
`chat.example.com`, the records are:

| Name | TTL | Type | Priority | Weight | Port | Target |
|---|---|---|---|---|---|---|
| `_xmpp-client._tcp.chat.example.com.` | 3600 | SRV | 0 | 5 | 5322 | `chat.example.com.` |
| `_xmpps-client._tcp.chat.example.com.` | 3600 | SRV | 0 | 5 | 5323 | `chat.example.com.` |
| `_xmpp-server._tcp.chat.example.com.` | 3600 | SRV | 0 | 5 | 5369 | `chat.example.com.` |

```
_xmpp-client._tcp.chat.example.com.  3600 IN SRV 0 5 5322 chat.example.com.
_xmpps-client._tcp.chat.example.com. 3600 IN SRV 0 5 5323 chat.example.com.
_xmpp-server._tcp.chat.example.com.  3600 IN SRV 0 5 5369 chat.example.com.
```

with `QUARK_PUBLIC_C2S_PORT=5322`, `QUARK_PUBLIC_C2S_TLS_PORT=5323` and
`QUARK_PUBLIC_S2S_PORT=5369` set on the container (Gluon sets them for you). If you also publish
`listen.s2s_tls`, add `_xmpps-server._tcp` the same way.

### Federation and private addresses

Whoever runs a domain's DNS decides where this server connects when it delivers to that domain
or checks a dialback key for it. So without a route, federation only connects to public
addresses: loopback, private, link-local, cloud metadata and reserved ones are skipped, and a
domain that points only there fails as if it had no server. Otherwise a stranger could make the
server probe its own machine and network on any port. Servers on a private network federate
through `[s2s.routes]` or by listing their networks in `allow_networks`.

### Reverse proxies

`X-Forwarded-For` and `X-Forwarded-Proto` are only believed from addresses in
`trusted_proxies`, by default loopback alone; from anyone else they are ignored, since any client
could send them. A proxy on another machine or container must be listed, e.g.
`trusted_proxies = ["172.20.0.5"]` for nginx or Caddy in Docker (its address on a network it
shares with Quark, as below). Being on a private network
doesn't make an address a proxy: under Docker every client reaches the server from the bridge
address. The client address decides sign-in and sign-up limits, so list only your proxies.
`QUARK_TRUSTED_PROXIES` replaces the list; while it's set it wins over the file, also after a
`reload` or a `config.set` from the dashboard.

A request with proxy headers (`X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host`,
`Forwarded`, `X-Real-IP`, `Via`) from a private, loopback or link-local address that isn't listed is logged as a
warning, once per address (at most ten new addresses an hour), naming the address. Such
headers from public addresses are ignored without a word: anyone can send them.

Under Docker, put the proxy and Quark on one network, point the proxy at the container name,
don't publish 5280, and trust only the proxy's address on that network (the network's own
gateway, `.1`, is where published ports arrive from, so a whole-subnet entry would trust it too):

```yaml
services:
  quark:
    image: ghcr.io/slukedev/quark:0.4
    networks: [web]
    environment:
      QUARK_DOMAIN: chat.example.com
      QUARK_TRUSTED_PROXIES: 172.20.0.5      # Caddy's address on "web", not the whole network
    ports: ["5222:5222", "5223:5223", "5269:5269"]   # no 5280: only Caddy reaches it
  caddy:
    image: caddy:2
    networks:
      web: { ipv4_address: 172.20.0.5 }
    ports: ["80:80", "443:443"]
    command: caddy reverse-proxy --from chat.example.com --to quark:5280   # the container name
networks:
  web:
    ipam:
      config: [{ subnet: 172.20.0.0/16 }]
```

> **Warning:** don't proxy through a port published on the host (`--to host.docker.internal:5280`
> or the host's address) from a proxy on another network. Quark then sees the gateway of its own
> Docker network (e.g. `172.19.0.1`), not the proxy, so web chat is refused as unencrypted.
> Don't fix that by trusting the gateway: every connection to a published port arrives from it,
> so anyone on the internet could then claim any address and say they used TLS. Share a network
> instead and trust the proxy's address on it.

Each address (or IPv6 /64) may have at most 512 web connections open; trusted proxies, which
carry everyone's connections, aren't counted.

### Metrics behind a proxy

Without `metrics_token`, `/metrics` answers direct requests from loopback, and requests from a
trusted proxy whose `X-Forwarded-For` names a private client. Other private addresses (a
Prometheus container, the Docker bridge) need the token. A request with other proxy headers
(`X-Forwarded-Proto`, `X-Real-IP`, `Forwarded`, `Via`) but no `X-Forwarded-For` is refused, since
the proxy's own address says nothing about the client. A proxy that adds no headers at all
(nginx's default `proxy_pass`) on loopback looks exactly like a local scraper, so if yours
forwards `/metrics` that way, set `metrics_token` (or don't route `/metrics` through it). With a
token set, only the token counts: local requests need it as well.

### Upload links

Upload slots (XEP-0363) and invite links start with `http.public_url` when it's set. Without
it they use the chat domain:

- with Quark's own TLS (`listen.https`, or `http.tls`), on that listener's port, e.g.
  `https://chat.example.com:5443`, unless `listen.proxy_protocol` is set (Fly.io), where the
  public port is 443;
- otherwise `https://chat.example.com`, port 443, where a TLS proxy (Caddy) has to pass requests
  on to the web listener.

Quark can't see how ports are mapped in front of it. A container that publishes its HTTPS
listener under another number (`-p 443:5443`) needs `http.public_url` (or `QUARK_PUBLIC_URL`)
saying where clients get through, or else publish the same number on both sides. Quark logs at
startup which address links use.

Behind a reverse proxy, a PUT may arrive chunked rather than with a `Content-Length` (proxies do
that for HTTP/2 and HTTP/3 clients); either is fine, and the size the slot named is enforced as
the body streams to disk. A proxy that limits request bodies has to allow the largest file
(`files.maxMb`): nginx needs `client_max_body_size`, and `proxy_request_buffering off` so files
aren't buffered twice.

Files are served with the type the slot was asked for (or one guessed from the name), whatever
type the PUT claims, with `X-Content-Type-Options: nosniff` and a sandboxing
`Content-Security-Policy`. Only images (not SVG), audio, video, plain text and PDF show in the
browser; everything else downloads. Turning file sharing off refuses new uploads at once, slots
already handed out included, while files already shared stay reachable until `files.keepDays`.
A full disk is answered with 507 and the partial file removed.

The upload service lists the `#message` and `#profile` upload purposes (a draft Conversations
uses: it uploads full-size profile pictures only when `#profile` is there). Both are kept like
any other file, so a profile picture's full-size copy also goes after `files.keepDays`; apps keep
the small one in the profile itself.

### Photo metadata

With `strip_photo_metadata = true`, JPEG uploads (recognised by their content, whatever name or
type they're sent with) lose EXIF (camera, time, GPS), XMP, IPTC and
comments as they stream in (the orientation is kept). It's off by default because the stored file
then differs from what was sent: clients that share a file's hash and size with its link
(XEP-0446/0447 stateless file sharing, used by Dino and Gajim) check the download against them and
reject it as corrupt. Most phone apps (Conversations, Monal, Siskin) strip location data before
uploading anyway. Turn it on when you'd rather protect people whose apps don't, and accept that
those hash checks fail for JPEGs.

### Push notifications

With the `push` setting on (the default), apps register an app server (XEP-0357) and Quark wakes
them when a message arrives while their device is offline or its connection dropped. A
notification says only that something arrived, with a priority (`tigase:push:priority:0`):
`high` for what a person reads, `normal` for read markers, reactions and the like, at most once a
minute per device. Monal's app server reads these as Prosody's `mod_cloud_notify_priority_tag`
sends them.

Apps can ask for more with Tigase's extensions, listed in the account's disco#info; Siskin uses
them all:

- `tigase:push:encrypt:0` (`aes-128-gcm`): the app gives a key, and the notification carries the
  sender, the text (cut to the app's `max-size`) and a call's details, encrypted with it. Only
  the app reads them; the text never leaves the server any other way.
- `tigase:push:filter:muted:0`: chats the app muted wake nothing.
- `tigase:push:filter:groupchat:0`: per room, every message, only mentions of a nickname, or none.
  A mention is the nickname as a whole word, in any case (Tigase takes any substring).
- `tigase:push:priority:0` with `<priority/>`: Tigase's `high` and `low` instead of `normal`.
- `tigase:push:jingle:0`: a call invitation (XEP-0353) rings as a call. As with Tigase, apps
  that use these extensions without this one aren't woken by calls, and the rest of a call's
  signalling (accept, retract…) wakes no one.

Apps that use any of these also get a notification with a `message-count` of 0 when another of
the account's devices fetches the offline messages, so they can clear what they showed (at most
once a minute).

Group chats: someone registered with a room (XEP-0045 §7.10) can turn on Tigase's offline-member
field, `{http://tigase.org/protocol/muc}offline`, in the room's registration form (Siskin's
per-room notification switch). The room's messages then wake their apps while none of their
devices is in the room, within the rules above; at most 100 such members per message.

Apps are told apart by the resource they bind, and also by the session that turned push on, so
devices that all bind the same resource (every Siskin iPhone binds "iPhone") don't keep each
other from being woken. When the server can't tell (after a restart, or a device that didn't turn
push on again), the registration enabled last under a connected resource counts as that device:
right for a phone whose push token changed, wrong for two phones sharing a resource until one of
them turns push on again.

### Push app server

Quark always sends push notifications for its own accounts to whatever app server their apps
register (XEP-0357; the `push` setting). It can also be an app server itself, on its own
subdomain, so a phone app that holds its own APNs or FCM key behind an HTTPS gateway can get
pushes from any XMPP server. Turn it on with the `pushServer` setting
(`{ "on": true, "host": "push.chat.example.com", "federated": false }`, off by default) and set
`[push_gateway]`; until both are there it takes no registrations. Its name needs DNS (and gets a
certificate) like the other components. With `federated`, accounts on other servers may
register; publishes from other servers come in only while federation is on.

**Registering a device.** The app sends an ad-hoc command (XEP-0050) to the push server, in the
format Conversations' p2 app server uses. Executing it without a form returns the form.

```xml
<iq type='set' to='push.chat.example.com' id='r1'>
  <command xmlns='http://jabber.org/protocol/commands' node='register-push-apns' action='complete'>
    <x xmlns='jabber:x:data' type='submit'>
      <field var='token'><value>5f0c…c9e</value></field>             <!-- APNs token, hex -->
      <field var='device-id'><value>6F1D2B…</value></field>          <!-- stable per install -->
      <field var='topic'><value>dev.xenia.matrix</value></field>     <!-- optional: bundle id -->
      <field var='environment'><value>sandbox</value></field>        <!-- production (default) | sandbox -->
      <field var='account'><value>acct-7</value></field>             <!-- optional: the app's label -->
    </x>
  </command>
</iq>
```

```xml
<iq type='result' from='push.chat.example.com' id='r1'>
  <command xmlns='http://jabber.org/protocol/commands' node='register-push-apns' sessionid='…' status='completed'>
    <x xmlns='jabber:x:data' type='result'>
      <field var='jid' type='jid-single'><value>push.chat.example.com</value></field>
      <field var='node' type='text-single'><value>9c1e…</value></field>
      <field var='secret' type='text-private'><value>Qm3x…</value></field>
    </x>
  </command>
</iq>
```

`register-push-fcm` takes `token` and `android-id` (or `device-id`), and no topic or environment.
The device is the registering account's bare JID plus its platform and device id: registering
again keeps the node, updates the token and the rest, and issues a new secret (only its hash is
kept), so the app then sends `<enable/>` again. A token registered under a new device id
replaces the old entry. `unregister-push-apns` and `unregister-push-fcm` take the device id and
answer `item-not-found` when there was nothing to remove. Values are checked: APNs tokens are 64
to 200 hex characters, FCM tokens 32 to 4096 letters, digits and `_:-`; ids, topics and labels
have no spaces or line breaks, at most 128 characters for ids and labels and 255 for topics. An
account may register or unregister 10 times a minute. Devices from other servers are capped at
1000 per server and 50,000 in all; past that, new ones get `resource-constraint` (wait) while
known ones may still register again.

The app then enables push on its own server with that node and secret (XEP-0357 §5):

```xml
<enable xmlns='urn:xmpp:push:0' jid='push.chat.example.com' node='9c1e…'>
  <x xmlns='jabber:x:data' type='submit'>
    <field var='FORM_TYPE'><value>http://jabber.org/protocol/pubsub#publish-options</value></field>
    <field var='secret'><value>Qm3x…</value></field>
  </x>
</enable>
```

**Publishes.** A publish to the node counts when it comes from the registering account's bare JID
or its domain, carries the secret in its publish options (compared through hashes, in constant
time), and the device's push allowance isn't used up. Only `message-count` from the summary form
and the `tigase:push:priority:0` priority are read; `normal` and `low` go out quietly, anything
else, or no priority, as `high`. Senders and bodies some servers include are dropped. Answers: a result once the gateway
took it; `item-not-found` (cancel) for an unknown node, another domain's publish, or a token the
gateway called dead, so the user's server drops its registration; `forbidden` for a wrong or
missing secret; `resource-constraint` or `internal-server-error` with type `wait` when the
device is over its rate, the gateway is busy, refused the request or can't be reached, so the
registration is kept. A publish never holds up the connection it came in on, and is answered
within about 20 seconds at most: up to 3 waiting for one of 64 gateway requests in flight, then
the request itself.

**The gateway request.** One `POST` to `push_gateway.url` per publish, JSON:

```json
{ "v": 1, "key": "chat.example.com", "id": "32 hex characters", "ts": 1764331200000,
  "platform": "apns", "token": "5f0c…c9e", "topic": "dev.xenia.matrix", "environment": "sandbox",
  "priority": "high", "account": "acct-7", "count": 1 }
```

`topic`, `environment` and `account` are null when not registered. `X-Quark-Signature:
v1=<hex>` is HMAC-SHA256 with the secret over these lines joined by `\n`: `quark-push-v1`, then
`key`, `id`, `ts`, `platform`, `token`, `topic`, `environment`, `priority`, `account` and
`count`, with null as an empty line. No value can hold a line break, so the gateway can check the
signature however its framework parses the body. It should refuse a `ts` outside a few minutes
and an `id` it has seen, so both servers' clocks should be kept right (NTP). Any 2xx means
delivered, 410 means the token is dead (the node is removed, unless the device registered a new
token meanwhile), 429 means slow down (a `Retry-After` in seconds pauses all requests for that
long, a minute at most). A 401, 403, 404, 405, 408, 409 or 415 means the request or this
server's setup is wrong (a bad signature, an unknown `key`, a wrong URL) and is not sent again;
the node stays. Any other 4xx is about the device itself (its token or platform), and the node
is removed as for a 410. The gateway should answer 501 to a `v` it doesn't speak. A 502, 503 or 504, or a connection that couldn't be made, is tried
once more after a quarter second as a new request (new `id` and `ts`); other 5xx answers and
timeouts aren't. After five failures in a row the gateway gets a rest of a second, doubling up to
a minute, during which publishes are answered at once with a `wait` error; any answer that isn't
a failure ends it. Redirects aren't followed, connecting times out after 5 seconds and the whole
request after 8, and at most 16 KB of the answer is read.

To change the secret without losing pushes, have the gateway accept both the old and the new
one for the `key`, then change it here and `reload`: every request after that uses the new one.

Check a file without starting: `quark check-config /path/to/quark.toml` (errors carry the line).
