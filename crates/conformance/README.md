# xmpp-conformance

A black-box conformance suite for XMPP servers. It talks to a server over TCP exactly as a client would and checks what comes back against the specifications. It needs nothing from the server's code, so the same tests run against Quark or any other server.

```sh
cargo test -p xmpp-conformance
```

By default every test starts its own in-process Quark (through `quark-testkit`) with a certificate from a throwaway CA, creates its accounts directly in storage, and runs at the XEP-0479 "advanced" level, so an extension that level requires must be present rather than skipped. `cargo test --workspace` and CI run it this way.

## Coverage

| Spec | What is checked | File |
| --- | --- | --- |
| RFC 6120 §4, §11 | Stream headers, stream ids, versions, namespaces, stream errors and closing, restricted XML, UTF-8, fragmentation, pipelining, whitespace keepalives | `tests/rfc6120_streams.rs` |
| RFC 6120 §5, RFC 7590, XEP-0368 | STARTTLS offer and restart, TLS 1.2, certificate validity, Direct TLS | `tests/rfc6120_tls.rs` |
| RFC 6120 §6, RFC 4616, RFC 5802, RFC 7677, RFC 9266 | Mechanism names, SCRAM-SHA-1/256 with server signature checks, SCRAM-PLUS (tls-exporter), downgrade protection, failure conditions, retries, authzid handling | `tests/rfc6120_sasl.rs` |
| RFC 6120 §7 | Resource binding, conflicts, limits, binding order | `tests/rfc6120_bind.rs` |
| RFC 6120 §8 | `from` stamping and anti-spoofing, IQ rules, error syntax, unmodified routing of extensions, large and escaped content, ordering | `tests/rfc6120_stanzas.rs` |
| RFC 6121 §2 | Roster get, set, push, update, remove, every error case, authorization, versioning | `tests/rfc6121_roster.rs` |
| RFC 6121 §3, Appendix A | Subscription states, delivery order around roster pushes, stored requests, auto-replies, unsubscribe and cancel, roster removal, pre-approval | `tests/rfc6121_subscriptions.rs` |
| RFC 6121 §4 | Initial presence, broadcast, probes, unavailable on disconnect, directed presence, presence leaks | `tests/rfc6121_presence.rs` |
| RFC 6121 §8, RFC 7622, XEP-0160 | Delivery rules per stanza type and priority, case and width mapping, trailing dots, `jid-malformed`, offline storage | `tests/rfc6121_delivery.rs` |
| XEP-0030 | Server and account identities, features, items, nodes | `tests/xep0030_disco.rs` |
| XEP-0198 | Enable, `h` counting, acks, resumption with redelivery, failed resumption | `tests/xep0198_stream_management.rs` |
| XEP-0199, 0092, 0054, 0077, 0215, 0352 | Ping, version, vCard (including authorization), registration (conflict, cancel, password change), external services, client state indication | `tests/xep_basic_services.rs` |
| XEP-0280, 0191, 0313 | Carbons (sent, received, private, disable, forgery), blocking (inbound, outbound, pushes), MAM (stanza ids, ordering, paging, privacy) | `tests/xep_im_extensions.rs` |
| XEP-0045, 0363, 0114 | MUC create, join, talk, private messages, nickname rules, subject; upload slots and limits; component handshake, routing and spoofing | `tests/xep_services.rs` |

168 live tests, plus 15 unit tests for the harness itself (including the SCRAM vectors from RFC 5802 and RFC 7677, and an XML parser checked at every TCP split point). The XEP-0114 tests skip against Quark, which has no external components.

## How results are judged

- MUST-level rules fail the test. Messages cite the section, for example `RFC 6121 2.3.3: duplicate group names`.
- SHOULD-level rules also fail by default, with `SHOULD-level requirement not met` in the message. Set `XMPP_ONLY_MUST=1` to report them without failing.
- Where a spec allows several behaviors (resource conflicts, ignore-or-bounce delivery rules), every allowed one passes.
- An optional extension the server does not advertise is skipped with a `SKIP` line on stderr (`--nocapture` shows them), unless the profile or `XMPP_REQUIRE` makes it mandatory.
- Some checks look for security problems directly: spoofed `from`, other users' rosters, vCards, archives and passwords, forged carbons and component spoofing.

## Testing another server

Set `XMPP_DOMAIN` and the tests go to that server instead:

```sh
XMPP_DOMAIN=example.com XMPP_HOST=127.0.0.1 XMPP_CA_FILE=ca.pem cargo test -p xmpp-conformance
```

Every test creates throwaway accounts and removes them afterwards, so tests run in parallel and leave nothing behind.

| Variable | Meaning | Default |
| --- | --- | --- |
| `XMPP_DOMAIN` | The XMPP domain under test | in-process Quark |
| `XMPP_HOST`, `XMPP_PORT` | Where to connect | domain, 5222 |
| `XMPP_CA_FILE` | PEM file of trusted roots for the server certificate | Web PKI roots |
| `XMPP_TLS_INSECURE` | `1` accepts any certificate (skips the certificate test) | off |
| `XMPP_PROVISION` | `ibr` (XEP-0077) or `command` | `ibr` |
| `XMPP_PROVISION_CREATE_CMD`, `XMPP_PROVISION_DELETE_CMD` | Shell commands with `{user}`, `{domain}` and `{password}` placeholders, for `command` | |
| `XMPP_PROFILE` | `core`, `im` or `advanced` (XEP-0479 server levels): which optional areas must be present | `core` |
| `XMPP_REQUIRE`, `XMPP_SKIP` | Comma-separated areas to require or skip, for example `xep0198,xep0280` | |
| `XMPP_DIRECT_TLS_PORT` | Enables the XEP-0368 tests | |
| `XMPP_COMPONENT_NAME`, `XMPP_COMPONENT_SECRET`, `XMPP_COMPONENT_HOST`, `XMPP_COMPONENT_PORT` | Enable the XEP-0114 tests | port 5347 |
| `XMPP_ONLY_MUST` | `1` turns SHOULD-level checks into notes | off |
| `XMPP_TIMEOUT_MS`, `XMPP_SILENCE_MS` | Reply timeout, and how long negative tests wait to be sure nothing arrives | 5000, 750 |
| `XMPP_LOG_TRAFFIC` | `1` prints every byte sent and every item received | off |

`XMPP_ONLY_MUST`, `XMPP_REQUIRE`, `XMPP_SKIP`, the timeouts and `XMPP_LOG_TRAFFIC` also apply to the in-process Quark.

Area names are `xep0045`, `xep0054`, `xep0077`, `xep0092`, `xep0114`, `xep0160`, `xep0191`, `xep0198`, `xep0199`, `xep0215`, `xep0280`, `xep0313`, `xep0352`, `xep0363`, `xep0368`, `rosterver`, `preapproval`, `scram-plus` and `scram-sha256`.

## Writing a test

Tests are modules of one binary (`tests/main.rs`), which also decides the server through its `target()` function.

```rust
conformance_test!(roster_starts_empty, accounts = 1, |ctx| {
    let mut a = ctx.login(0).await?;
    let roster = a.roster().await?;
    ensure!(im::roster_items(&roster).is_empty(), "RFC 6121 2.1.4: a new roster is empty: {roster}");
    Ok(())
});
```

Use `ensure!`/`bail!` for MUST-level rules and `ctx.should(...)` for SHOULD-level ones, and cite the section in the message.

## Checking the suite itself

`reference/run-prosody.sh` starts a throwaway Prosody with every optional area enabled and runs the suite against it, as a second opinion on the tests. Against Prosody 0.12.4, 145 of 168 live tests pass and 4 skip (Prosody lacks SCRAM-SHA-256, SCRAM-PLUS and disco nodes). The 23 failures (16 MUST, 7 SHOULD) were each checked on the wire and are deviations in Prosody, for example stanzas before authentication getting stanza errors instead of `<not-authorized/>` (RFC 6120 4.3.5), empty and duplicate roster groups being accepted (RFC 6121 2.3.3), and a MUC join without a nickname being ignored (XEP-0045 7.2.1). Results are the same on every run. The script refuses to start if something already listens on port 5222.
