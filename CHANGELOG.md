# Changelog

## Unreleased

### Deployment

- Quark checks its own DNS: the `_xmpp-client`, `_xmpps-client`, `_xmpp-server` and
  `_xmpps-server` SRV records of each domain are compared with the ports the world reaches it on,
  at start, hourly and after a config or settings change. A missing or wrong record (for example
  a container published on 5322 with no SRV record, which apps that try 5222 can't find) is a
  warning in the log and in the dashboard's "Needs you" list, with the exact record to create.
  The result is in the admin `snapshot` as each host's `dns`.
- New `[public]` section (`c2s_port`, `c2s_tls_port`, `s2s_port`, `s2s_tls_port`) and
  `QUARK_PUBLIC_C2S_PORT`, `QUARK_PUBLIC_C2S_TLS_PORT`, `QUARK_PUBLIC_S2S_PORT` and
  `QUARK_PUBLIC_S2S_TLS_PORT`, for when the published ports differ from the listen ports.
  Without them the listen ports are assumed.
- New `QUARK_TRUSTED_PROXIES` (comma separated IPs or networks) replaces
  `http.trusted_proxies`, and wins over the file on every start and reload.
- A request with proxy headers from a private address that isn't a trusted proxy is logged once,
  naming the address and `http.trusted_proxies`. Behind Docker this is usually a proxy reaching
  Quark through a published port, which shows up as the network's gateway. The refusal web
  clients get without HTTPS now mentions the setting too. docs/config.md has a compose example
  with Quark and its proxy on a shared network.
- Empty entries in `QUARK_PROXY_PROTOCOL` are ignored instead of failing the start.

### Sign-in

- After a SASL2 sign-in with Bind2, or an inline resume, the stream features list what the
  modules offer (CSI, roster versioning, pre-approval), as XEP-0388 §2.6.1 asks; Conversations
  and Monal now use CSI and roster versioning.
- FAST offers `HT-SHA-256-EXPR` on TLS 1.3, so Conversations and Monal keep their tokens there.
- `<sasl-channel-binding>` is only sent alongside a -PLUS mechanism; Monal took the list without
  one on TLS 1.2 for an attack and disabled the account.
- Carbons enabled inside Bind2 are confirmed in `<bound/>`.
- A Bind2 device signing in for the first time gets the messages stored while nobody was online;
  known devices keep catching up from the archive (XEP-0386 §3.2).
- A `<resume/>` whose session ends during the handover gets `<failed/>` and can bind on the same
  stream, inline in SASL2 too, instead of a dropped connection.
- Imported accounts keep every hash's keys with their own salt (Prosody's SCRAM-SHA-1 is no longer
  dropped), and the import notes say which apps a missing hash locks out until a dashboard
  sign-in. SCRAM client-first messages with two usernames or nonces are refused.
- New `limits.trusted_networks`: failed sign-ins and sign-ups from these networks (a Movim
  instance, a Trillian relay, a carrier-grade NAT) count per address and username, and they skip
  the per-address cap on connections signing in. Every wrong password counts, including each of
  Pidgin's mechanism retries. `max_unauthenticated` and `max_unauthenticated_per_ip` are now
  documented.
- IPv4-mapped IPv6 networks (`::ffff:203.0.113.0/120`) in network lists are read as IPv4 and
  match; before, they silently never matched.
- A stream header without a version is answered without one before the refusal (RFC 6120 §4.7.5).

### Group chats

- A settings form sent to a room that doesn't exist yet (Beagle IM and Siskin create rooms this
  way) creates it, configured and unlocked, with the sender as owner. Each person can have at most
  5 such rooms nobody has joined yet; an unjoined one is removed after 10 minutes.
- A room created by joining and never configured (Dino, Trillian, Pidgin or Movim when the
  settings dialog is closed) still starts locked with status 201, but opens as an instant room
  after 30 seconds, or 10 minutes while its owner has the settings form open, and at once when
  the owner sends a message, invites someone or changes an affiliation. Such rooms used to be
  destroyed after 10 minutes, with their history.
- Locked rooms never hold history, and posting into one through the admin API is refused.

### Personal eventing (PEP)

- Legacy bookmarks (`storage:bookmarks`) reach the owner's devices when they come online, so
  Beagle IM and Siskin see and autojoin their rooms. A legacy publish now merges into the
  XEP-0402 bookmarks instead of replacing them: a room it leaves out is only removed when the
  publishing device had seen the current list, so a stale one-room document no longer deletes
  every other bookmark.
- Nodes can be configured with `pubsub#publish_model` `open` or `subscribers`, so others can
  comment on Movim posts. Others may retract only their own items, at most 64 items each per node,
  and everything others publish stays under a quarter of the account's storage. Private, key,
  avatar and bookmark nodes never take others' items. An account may have up to 2048 nodes.
- Item retrieval supports RSM paging (`max`, `after`, `before`, newest first), wherever `<set>`
  appears in the request, and `pubsub#rsm` is advertised. Plain requests still list oldest first.
- Full microblog and comment nodes drop their oldest post instead of refusing a new one; the
  account storage quota answers `policy-violation` instead of `resource-constraint`, which Movim
  retried forever.
- `urn:xmpp:avatar:data` keeps 4 items, so apps publishing two image formats don't lose the
  first.
- `pubsub#item_expire` is honoured (Movim stories), between a minute and a year.
- Errors to `items` requests no longer echo the request, except `item-not-found`.

### Archive, accounts and services

- Messages in archive results carry the archive's `<stanza-id/>` (XEP-0359), equal to the result
  id; Kaidan only remembers messages by it, and lost offline messages and history paging without
  it.
- An empty `<before/>` next to `<after>` in an archive query means just `<after>` (Movim's
  first sync got 250 messages instead of 500).
- Asking for the sign-up form on an invite-only or closed server without an invite now answers
  `forbidden` with the reason, instead of a form that is refused once filled in; open sign-up
  forms have an optional invite code field (Kaidan).
- A password change or account removal addressed to one's own full JID is handled by the server
  (Beagle IM and Siskin send it there), and the reply comes from that JID.
- vCard4 requests in the old raw IQ mode (Beagle IM and Siskin's profile editor) read and write
  the `urn:xmpp:vcard4` node, with its access rules.
- The call relay is also listed by IP address, first, for apps that don't resolve names (Kaidan),
  and credential requests honour a `transport` attribute.
- The upload service advertises the `message` and `profile` upload purposes, so Conversations
  uploads full-size profile pictures; they expire with other files after `files.keepDays`.

### Push

- Tigase's push extensions, which Siskin uses, are supported and advertised:
  - `tigase:push:encrypt:aes-128-gcm`: notifications carry the sender, the text and the kind,
    encrypted with the key the app sent, so they show who wrote what without the push service
    or Apple seeing it. The payload is cut to the app's `max-size`.
  - `tigase:push:filter:muted:0`: muted chats wake nothing.
  - `tigase:push:filter:groupchat:0`: per room, always, only on a mention of the nickname (as a
    whole word, in any case) or never.
  - `tigase:push:jingle:0`: an incoming call is a VoIP push, so the phone rings; the rest of a
    call's signalling wakes nothing.
  - `tigase:push:priority:0`: `high` or `low`, for apps that ask for it. Apps that don't keep
    the `high`/`normal` hint Monal's push server reads.
- When a device fetches the messages stored while nobody was online, the other devices that use
  these extensions get a `message-count` 0 notification, so they can clear theirs (at most once
  a minute).
- Members can register as offline members of a group chat (Tigase's room registration field,
  used by Siskin): while none of their devices is in the room, its messages wake them by push,
  following their groupchat rule.
- Two devices binding the same resource (every iPhone running Siskin is "iPhone") no longer
  silence each other's notifications; when Quark can't tell which one is online, the most
  recently registered counts as the online one.
- docs/interop.md has notes for Pidgin (calls need a `_stun._udp` record; file transfer is limited
  by `c2s_bytes_per_sec`) and Trillian, and lists Dino with the legacy OMEMO apps.

### Standards

- New `xmpp-conformance` crate: a black-box suite of 168 tests that checks a server on the wire
  against RFC 6120, 6121, 7590 and 7622 and the server XEPs in the XMPP Compliance Suites
  (XEP-0479). `cargo test --workspace` runs it against Quark at the advanced level; with
  `XMPP_DOMAIN` set it tests any other server. See crates/conformance/README.md.
- A stanza sent before STARTTLS on a server that requires TLS now ends the stream with
  `<not-authorized/>` instead of `<policy-violation/>` (RFC 6120 §4.3.5).
- A stream opened to a domain Quark doesn't serve gets a header `from` one of Quark's own
  domains before the `<host-unknown/>` error, instead of echoing the unknown name
  (RFC 6120 §4.9.1.3).
- Bytes that aren't UTF-8 end the stream with `<unsupported-encoding/>` instead of
  `<not-well-formed/>` (RFC 6120 §11.6), on client and server streams.
- An inbound `subscribed`, `unsubscribe` or `unsubscribed` reaches the account's devices before
  the roster push it causes, so clients can tell the contact's answer from a change made on
  another device (RFC 6121 §3.1.6, §3.2.3, §3.3.3).

## 0.4.0 - 2026-11-28

### Updates

- The edge track (`[update] channel = "edge"`) now means every commit on main: CI builds each one
  and publishes it to a rolling `edge` pre-release on GitHub, with a manifest naming the commit.
  It used to mean tagged pre-releases, which neither track installs now; configs that say
  `edge` keep working and follow main. Edge is the recommended track for now.
- Binaries know their commit, its time and their track (`quark build-info`), and compare edge
  builds by commit, never going back to an older build, whatever the clocks say.
- The official image updates itself: updates go onto the data volume (`QUARK_INSTALL=volume`,
  the image's new default) when it is a writable volume, and the entrypoint runs one only while
  the container uses the image it was installed over, the update isn't older and it passes its
  check; any other image deployed wins. `QUARK_INSTALL=container` keeps the old report-only
  behaviour, and is what any other container image counts as.
- Installs keep only the current and the previous build, check for free space, clear leftovers of
  cut downloads, fsync before the rename, run one at a time, don't start or finish during a
  shutdown, follow redirects only to GitHub's download hosts, send ETags and wait as long as
  GitHub's rate limit says. A stop signal no longer re-executes a freshly installed binary.
- New admin command `update.status`; `update.check` adds the running and newer builds, commits
  between them on edge, the track and why an install can't update itself (docs/admin-api.md).
  Existing fields are unchanged; `mode` can be `"volume"`.
- The dashboard's Update page (Settings > Updates): the track, automatic updates, the newer
  build's commits or release notes, and Update now with download progress, the restart and
  the result, without a page reload.
- Images and release binaries are stamped with their commit; release archives are built by one
  shared workflow.

### Passwords and sign-in

- New passwords have no minimum length unless the new `minPassword` setting asks for one (off by
  default; 1 to 128 characters, 8 when turned on). It applies wherever the 8 character rule did:
  in-band registration and password changes, `account.create`, `account.update` and the
  dashboard's own password change. Admins in chat apps (XEP-0133) and imports still choose any
  password. An empty password is always refused.
- Dashboard sign-ins no longer make one account wait after wrong passwords unless the new
  `lockout` setting is on (off by default; after 1 to 100 tries, waits doubling up to 1 to 1440
  minutes, 10 tries and 5 minutes when turned on). The limits per address stay as they were.
- Wrong current passwords in the dashboard's password change now count per address too, like
  failed sign-ins, so a session cookie alone can't guess the password faster.
- Both are in the dashboard under Settings, Passwords and sign-in. The People and My account
  pages check new passwords against the minimum before sending them. `me.get` adds `minPassword`. `settings.set` keeps
  `minPassword` and `lockout` as they were when the settings sent leave them out, like
  `pushServer`.

### Push app server

- An optional XEP-0357 app server on `push.<domain>` (the `pushServer` setting, off by default).
  Devices register with the ad-hoc commands `register-push-apns` and `register-push-fcm`
  (Conversations' p2 wire format) and get a node and a secret; this server or any other then
  publishes to it. Each publish with the right secret from the registering account's domain
  becomes an HMAC-SHA256 signed request to the HTTPS gateway in `[push_gateway]` carrying only
  the device token, topic, environment, priority, the app's account label and the message
  count.
- Per-device push and per-account registration rate limits, caps on devices per account, per
  other server and from other servers in all, expiry of devices unused for `keep_days`, and
  removal when the gateway answers 410 or another 4xx about the device (not 401, 403, 404, 405,
  408, 409, 415 or 429, which are about this server's setup or the moment). Only hashes of the secrets are stored, and tokens and
  secrets never reach the logs.
- Publishes are answered from their own tasks, never holding up the link they came in on, with
  bounds on how many run and how many wait for the gateway. One kept-alive HTTPS client, tight
  timeouts, capped answer reads, one more try for a 502/503/504 or a failed connection, no retry
  for other 4xx, `Retry-After` honoured, and a growing rest for a gateway that keeps failing.
- `push_gateway.url` must be `https://`, or plain `http://` to a loopback address only.
- `pushServer.federated` lets accounts on other servers register too.
- The admin snapshot adds `pushHost`, `pushDevices` and `pushGateway` (whether `[push_gateway]`
  is set, never its values). `settings.set` keeps `pushServer` as it was when the settings sent
  leave it out (Gluon's `ChatSettings` has no such field), and fills in fields it leaves out.
- New environment override: `QUARK_PUSH_GATEWAY_SECRET`.

### OMEMO

- `account.omemo` lists an account's OMEMO devices, legacy and OMEMO 2, with labels and identity
  key fingerprints; `account.omemo.remove` takes one out of both device lists and deletes its
  bundles, with the notifications a client would cause (docs/admin-api.md). Admins use them for
  any account, members in the dashboard for their own. Labels lose the characters that hide or
  reorder text (bidi marks and isolates, zero-width and filler characters, soft hyphens, tag
  characters), so one device can't be labelled to look like another.
- Asking a single-item node for item `current` finds its item whatever id the publisher gave it,
  so OMEMO 2 clients read device lists that other clients published without that id.
- Legacy OMEMO keeps one node per device, so an account whose apps were reinstalled over the
  years could reach the limit of 512 nodes and then fail to save bookmarks or an avatar. Now,
  only at that limit, the bundle node of a device no longer in the device list that was updated
  longest ago is deleted to make room, with the usual delete notification. The OMEMO 2 bundles
  node does the same when full: the oldest bundle of an unlisted device goes, instead of
  the new one being refused. Bundles of listed devices are never removed, not even from an
  OMEMO 2 bundles node a client set to keep fewer bundles than that (it used to push out the
  oldest, leaving that device unable to receive). A bundle updated in the last ten minutes is
  left alone too, since apps publish a new device's bundle just before they list the device;
  and when a device list can't be read, nothing is taken as unlisted.

### Fixes

- In group chats, OMEMO 2 messages without a fallback body count as messages: they are no longer
  dropped quietly over the rate limit like chat states, and visitors without a voice hear why.
- A stanza dropped for bad addresses is logged by name only, never with its content.
- On a server with several domains, a domain's admin could name an address on another domain
  in the dashboard by writing it as `user@other/x@theirs` (to send a message as that user, or to
  destroy a group chat there). Addresses are now read the way the commands read them.
- A node's delete notification goes to the subscribers it had at the moment it was deleted.
- Every PEP publish (read markers, bookmarks, avatars, keys) checked the account's storage quota
  by reading every item the account keeps, megabytes for an account with many OMEMO devices. An
  index now answers it without touching the payloads.
- Upload slots and invite links name the port of Quark's own HTTPS listener (`listen.https`, or
  `http.tls`) when clients reach it directly, as the plain-HTTP redirect already did. They used
  to say `https://<domain>` on port 443, so with nothing listening there every upload hung until
  the client timed out. Behind a TCP proxy (`listen.proxy_protocol`, Fly.io) links stay on 443.
- Without a TLS listener of its own or `http.public_url`, Quark says at startup that links
  assume a TLS proxy on port 443.
- Uploads through a reverse proxy failed whenever the proxy forwarded the file chunked, as
  proxies do for HTTP/2 and HTTP/3 clients when they don't know the length up front: every such
  PUT was refused with 411 Length Required. Chunked uploads are taken now, with the slot's size
  enforced as they stream to disk.
- A PUT whose `Content-Type` differs from the one in the slot request is no longer refused. The
  file is served with the slot's type either way, so refusing only broke apps that label the
  upload differently (an encrypted file as `application/octet-stream`, `image/jpg`).
- Turning file sharing off now refuses uploads to slots handed out before; links to files already
  shared keep working.
- A full disk answers an upload with 507 instead of 500, and an uploads folder removed while the
  server runs is made again instead of failing every upload until a restart.
- The upload preflight allows whatever request headers a browser asks for, so web clients that
  add one of their own can upload.
- `http.public_url` is checked at startup (an `http://` or `https://` base address, no query) and
  can be set with `QUARK_PUBLIC_URL`, for containers that publish the HTTPS listener under
  another port. When links name a port other than 443, Quark says so at startup.
- A stanza made of tens of thousands of tiny elements took some forty times its size in
  memory, so a few connections could exhaust a small server before signing in. Stanzas may
  now hold one element, attribute or text per 16 bytes of the stanza limit, on every transport
  and on links between servers, and before signing in a client's elements are limited to
  32 KB. Ordinary stanzas, large bodies included, are far below both.
- Links to other servers are capped (`s2s.max_outgoing`, 2000 by default). Each new domain a
  message names starts one, so an account could open connections until the server ran out of
  sockets for everyone; past the cap, messages to servers not yet linked bounce with a "try
  again later" error.
- A PLAIN sign-in with a username that doesn't exist takes as long to fail as one with a wrong
  password, so the timing no longer tells which accounts exist. SCRAM and the dashboard already
  did this.
- A bug that panicked while using the database no longer leaves every later read or write
  failing until a restart: the half-done transaction is rolled back and the next one goes on.
- A session whose task fails on a bug is signed out, so contacts see it leave and new messages
  go to the account's other devices or offline storage, instead of it staying online and
  swallowing them until a restart.
- FAST tokens are kept for at most 64 devices per account, and device ids longer than 256
  characters get none, so signing in again and again under new device names can't grow the
  database without end.
- The container no longer rewrites the owner of every file in its folders at each start, only
  of those that aren't the quark user's yet, so a server with many uploads starts quickly.

## 0.3.0 - 2026-11-28

### Host it on Fly.io

- `fly.toml` and docs/fly.md: one Machine with one volume runs chat apps, federation, calls,
  web chat and the dashboard, every port passed through to Quark.
- Certificates from Let's Encrypt or any ACME CA (`[acme]`, off by default): one per domain and
  component over HTTP-01 on the web listener, stored in `<cert_dir>/<name>.acme/` and hot
  reloaded, renewed 30 days before expiry (a third of the life for short-lived ones) with
  jitter, retried with backoff, never blocking startup. Names with a valid certificate from
  elsewhere are left alone.
- PROXY protocol v2 on every TCP listener for proxies in `listen.proxy_protocol`, so limits and
  logs see the real client behind a pass-through proxy.
- `listen.https`: the web listener with Quark's own TLS; plain HTTP then redirects there, except
  ACME challenges, `/health` and `/metrics`.
- `turn.udp_bind` binds the call relay's UDP elsewhere than its TCP (Fly's
  `fly-global-services`).
- New environment overrides: `QUARK_CERT_DIR`, `QUARK_LISTEN_HTTPS`, `QUARK_PROXY_PROTOCOL`,
  `QUARK_ACME`, `QUARK_ACME_EMAIL`, `QUARK_TURN_UDP_BIND`.
- With several certificates for a name, the one that lasts longest is used.

### Dashboard and updates

- A web dashboard at `/dashboard`, signed in with the chat account (docs/dashboard.md). Admins
  get every admin command; members their own devices, sessions, password and friend invites.
- Update checks against GitHub releases (`[update]`), and self-updates for binary installs:
  SHA256SUMS check, a test run of the new binary, an atomic swap keeping `quark.old`, re-exec in
  place and rollback when the new binary doesn't start. Containers only report.
- The dashboard is same-origin only: the session cookie is the only way in, sign-in doesn't
  return it to page scripts, and `/dashboard/api` sends no CORS headers. The admin token on
  `/admin/api` is unchanged.
- New admin commands `update.check` and `update.install`.

### Hardening

- Failed client sign-ins are counted per IPv6 /64 in a fixed-size table.
- `POST /admin/api` checks the token before reading the body; request bodies must arrive within
  60 seconds.
- Database reads use a free reader connection when one is free.
- Dependencies updated; images build on Debian trixie.

## 0.2.0 - 2026-11-12

Quark is now free software under the GNU GPL, version 3 or later, and targets Linux.

### Works with more apps

- go-xmpp (go-sendxmpp) signs in: whitespace after `<starttls/>` is tolerated, and SASL2 success
  is followed by stream features even with Bind2 or inline resumption.
- Profanity, mellium and other libraries on TLS 1.2 sign in: -PLUS mechanisms are only offered
  where `tls-exporter` exists (TLS 1.3).
- Clients that probe -PLUS mechanisms (slixmpp, Poezio) are no longer locked out after a few good
  logins; only wrong secrets count as failed sign-ins.
- Converse.js no longer loops forever after adding a contact.
- Plain WebSocket or BOSH streams are refused at `<open/>` when TLS is required.
- Messages to malformed JIDs and IQs without an id get errors instead of silence; failed stream
  resumptions let the client bind; stale acks are ignored; every legal stream header style is
  accepted; carriage returns survive delivery.

### Standards

- Stanzas to a bare JID keep their `to`, and error messages to a bare JID are dropped
  (RFC 6121 §8.5.2.1).
- Account disco#info only answers people allowed to see the account's presence; disco on a PEP
  node describes the node; pubsub sent to the domain no longer lands in the sender's PEP.
- Stored subscription requests keep their id and extensions.
- MUC: your own presence reflects the id you sent (Smack's leave no longer hangs), and the error
  conditions for kicking, banning and silencing match XEP-0045.
- FAST tokens follow XEP-0484's two-slot rotation and its error conditions.
- Bind2 sessions get offline messages from the archive instead of twice (XEP-0386 §3.2).
- Admins may set any non-empty password through XEP-0133 commands, an account lists the server's
  commands to itself, and "list online users" asks how many first (§4.21).
- Another user's missing vCard is an error, not an empty card (XEP-0054 §3.3).
- Closing a stream waits briefly for the client to hang up, so clients don't lose the closing
  tag or a stream error to the TLS close.

### History and group chats

- Your own group chat lines no longer appear in your personal history.
- Chat states and markers in group chats no longer use up the message allowance.
- Unconfirmed OMEMO messages without a fallback body are redelivered like any other.

### Faster

- Archiving no longer makes the sender wait for the database: rows are committed in batches.

### Project

- CI runs the XMPP Interop Testing suite; cargo-deny checks licenses and advisories.
- Dependencies updated past open advisories in rustls, rustls-webpki, rmcp, rustix and SQLite.
- Release binaries for x86_64 and aarch64 Linux.
