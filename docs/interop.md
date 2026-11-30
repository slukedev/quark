# Interoperability testing

Quark's own suite (`crates/testkit/tests`) drives a real server over the wire, but with a client
written for Quark. Real apps are built on other libraries, each with its own habits, so Quark is
also checked against those.

## XMPP Interop Testing (Smack)

The [XMPP Interop Testing](https://xmpp-interop-testing.github.io/) project packages Smack's
integration tests for servers; Openfire, ejabberd and Prosody run it too. CI runs it on every push
([`.github/workflows/interop.yml`](../.github/workflows/interop.yml)). To run it locally against a
Quark listening on `localhost:5222` with an admin account `admin@localhost`:

```sh
curl -sSfL -o sint.jar https://github.com/XMPP-Interop-Testing/smack-sint-server-extensions/releases/download/v1.8.0/smack-sint-server-extensions-1.8.0-jar-with-dependencies.jar
# The 1.8.0 jar lists a resolver service that only exists for Java 18+ in a jar not marked
# multi-release; without this, Java 18 and newer abort at the first DNS lookup.
zip -q -d sint.jar META-INF/services/java.net.spi.InetAddressResolverProvider
java -Dsinttest.service=localhost -Dsinttest.host=127.0.0.1 \
  -Dsinttest.securityMode=required -Dsinttest.acceptAllCertificates=true \
  -Dsinttest.adminAccountUsername=admin -Dsinttest.adminAccountPassword=adminpassword \
  -Dsinttest.enabledConnections=tcp -jar sint.jar
```

`-Dsinttest.enabledTests=MultiUserChatOccupantIntegrationTest` runs one class. Each test's
stanzas are logged under `-DlogDir=…` with the debugger
`org.igniterealtime.smack.inttest.util.ModifiedStandardSinttestDebuggerMetaFactory`.

## Other client libraries

Before a release, it's worth signing in with the libraries below and walking through the
features they use. Anything that misbehaves is a bug report with the library's wire log.

| Library | Apps | Worth checking |
|---|---|---|
| slixmpp, aioxmpp | Poezio, bots | SCRAM-PLUS fallback on TLS 1.2, MUC, MAM, PEP publish-options, push |
| Converse.js, Strophe.js, xmpp.js | web chat | WebSocket and BOSH behind a TLS proxy, XEP-0156 discovery, CORS, subscription flow, OMEMO |
| libstrophe | Profanity | TLS 1.2 and 1.3, stream resumption, resource conflicts |
| python-nbxmpp | Gajim | SASL2, bookmarks, OMEMO, vCard4 |
| tokio-xmpp, xmpp-rs | Rust clients | sign-in, MUC autojoin via bookmarks, MAM |
| mellium, go-xmpp | Go clients, go-sendxmpp | STARTTLS quirks, SASL2 + Bind2, FAST |
| loudmouth | mcabber | PLAIN, legacy session |

### OMEMO

`crates/testkit/tests/omemo.rs` covers the patterns of the OMEMO apps: Conversations, Cheogram,
Monal, Siskin and Dino (legacy device list and bundle nodes with publish-options, reconfiguring
after precondition-not-met; Dino does only legacy OMEMO), Gajim and Converse.js (OMEMO 2 device
list item `current`, one bundle item per device), Pidgin with lurch and Profanity (no item ids, no publish-options,
`max_items='1'`), fetches by people who aren't contacts here and on other servers, and the group
chat prerequisites. Trillian has no OMEMO; the same file checks that a plain client beside an
OMEMO one on the same account gets fallback bodies and no key notifications. With real apps, check
that a new device shows up for a contact, that a message to a contact who never added you
decrypts, and that a members-only non-anonymous group offers encryption.

Things these found that Quark's own tests didn't, all covered by protocol tests now:

- go-xmpp sends a newline after `<starttls/>` and waits for features after SASL2 success.
- Most -PLUS clients default to `tls-unique` on TLS 1.2, which rustls can't do, so -PLUS is only
  offered on TLS 1.3.
- slixmpp tries every -PLUS mechanism before plain SCRAM; those tries mustn't count as wrong
  passwords.
- Converse.js answers every `subscribed` with another `subscribe`.
- Smack waits for the MUC self-presence to carry the id of the presence that caused it.

### Creating group chats

XEP-0045 locks a room made by a join (status 201) until its owner submits the settings form or
accepts the defaults. Several apps do neither, so Quark meets them halfway, and
`crates/testkit/tests/muc.rs` covers each pattern:

- Dino, Trillian, and Pidgin or Movim when the person closes the settings dialog, only join.
  The room still starts locked, so apps that configure see status 201 and the form, but it
  accepts the defaults by itself after 30 to 40 seconds (10 minutes once the owner has asked for
  the form, since someone is filling it in), and at once when the owner sends a message or
  invites someone, or changes an affiliation without the form open. A room nobody set up is
  never destroyed for it, and nothing goes into a locked room's archive.
- Beagle IM and Siskin send the new room's settings form before the room exists, then join.
  For a local user who may create rooms, Quark makes the room from that form, unlocked, with
  them as owner; their join enters it without status 201. A temporary room made this way that
  nobody joins within 10 minutes goes away, and one person can have at most five such rooms
  waiting for them.

## App notes

### Pidgin

- Calls: libpurple finds STUN only through a `_stun._udp` SRV record for the chat domain and
  ignores the relay the server announces (XEP-0215). Publish one pointing at the call relay's
  port, 3478 by default (`turn.listen` in [docs/config.md](config.md)). Calls that need a TURN
  relay don't work from Pidgin.
- File transfer: Pidgin has no HTTP upload. Without a direct connection between the two sides it
  falls back to in-band bytestreams (XEP-0047), which go through the server and so count against
  `limits.c2s_bytes_per_sec` (64 KiB a second by default, about 50 KiB of file a second). Raise
  it if Pidgin users send large files; Quark has no SOCKS5 proxy (XEP-0065).

### Trillian

- Desktop connects to the server directly. Add the server as an XMPP (Jabber) account and set
  its host and port there; the sign-in screen Trillian opens with is for Trillian's own service,
  not for XMPP servers.
- Mobile and web don't connect themselves: Trillian's cloud (Cerulean's servers) connects for
  them. So the server needs public DNS for its domain (`_xmpp-client._tcp` SRV or an A/AAAA
  record), port 5222 (or 5223) open to the internet, and a certificate from a public CA, not the
  self-signed fallback. Servers reachable only on a LAN or VPN, through split-horizon DNS or a
  firewall allowlist, can't be used from those apps.
- Give each Trillian sign-in its own resource. Trillian uses the same one by default, so two
  sign-ins on one account keep replacing each other.
- Every mobile and web user reaches the server from the same few cloud addresses, and the
  per-address limits (`limits.auth_failures_per_minute`, `limits.registrations_per_hour`) count
  them together: a few wrong passwords from one user can lock all of them out for a while. List
  those networks in `limits.trusted_networks` to count them per address and username instead
  ([docs/config.md](config.md)), if you know them.
