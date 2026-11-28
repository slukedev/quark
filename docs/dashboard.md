# Dashboard

Quark serves a web dashboard at `/dashboard` on its web listener (port 5280 behind your TLS
proxy, or its own HTTPS listener). The page and its API share one origin; no other site can use
the API. Sign in with a chat account and its password. Admins see and change everything the
[admin API](admin-api.md) can; members see their own account: devices, OMEMO keys, dashboard
sessions, password, encryption keys (the OMEMO devices other apps encrypt to, with their fingerprints), and
invites for friends when sign-up allows them. Admins see and remove any person's encryption keys.

```toml
[dashboard]
enabled = true
session_hours = 12   # a session ends after this long unused, and after 7 days whatever

[update]
auto = "notify"      # off | notify | install
channel = "stable"   # stable | edge (pre-releases too)
```

All of it applies on `reload`.

## Signing in

- The password is checked against the account's stored SCRAM keys, the same ones chat apps use.
  Quark never has the password itself.
- A wrong name and a wrong password get the same answer and take the same time.
- Failed sign-ins slow down: after 5 from one address (an IPv6 /64 counts as one) each try waits
  twice as long as the last, up to 15 minutes. Wrong current passwords when changing your own
  count the same way.
- One account is never made to wait for wrong passwords unless the `lockout` setting is on
  (Settings, Passwords and sign-in). Then, after its number of tries for one account (10 by
  default), sign-ins to that account wait from any address, doubling up to its longest wait (5
  minutes by default). Anyone can make an account wait by failing on purpose, which is why it's
  off by default.
- The counts live in fixed-size tables, so a flood of addresses can't grow memory.
- Turned-off accounts can't sign in. Sign-in over plain HTTP from a public address is refused:
  put Quark behind a TLS proxy and list it in `http.trusted_proxies`.

## Sessions

- The token is 256 random bits. The database keeps only its SHA-256.
- It only travels as an HttpOnly cookie (`quark_dash`, Secure, SameSite=Strict,
  Path=/dashboard). Sign-in doesn't return it in the JSON, so page scripts never see it, and an
  `Authorization` header is ignored.
- Requests that change something must send `X-Quark-Dashboard: 1`, which a page on another site
  can't add without a CORS preflight. Quark answers no preflight and sends no CORS headers on the
  dashboard API.
- `origins` in `[dashboard]` (from development builds before 0.3.0) is still read so old configs load, logs a warning once,
  and does nothing.
- Each account keeps its 10 newest sessions. Changing the password ends the others (all of them
  when an admin resets it); turning the account off, changing its role or deleting it ends all.
- Every change made from the dashboard goes to the audit log (`quark::audit`) with the
  signed-in JID as `actor`.

## Updates

Quark checks `https://api.github.com/repos/slukedev/quark/releases` a few minutes after it
starts and then about every 6 hours (`auto = "off"` stops that). `update.check` shows the newest
release for the channel; `update.install` installs it.

- **In a container** (the image sets `QUARK_INSTALL=container`; `/.dockerenv` and
  `/run/.containerenv` count too) Quark only reports new releases. Update the image (Gluon does).
- **A binary install** can update itself when the folder holding the binary is writable by
  the user Quark runs as. With `auto = "install"` it does so on its own.

Installing: download `quark-<tag>-<target>.tar.gz` and `SHA256SUMS` from the release (archives up
to 256 MB, 10 minutes, every request with a timeout), check the archive's SHA-256, unpack the
binary next to the running one, run its `--version` (it must name the release) and
`check-config` on the running config, then rename it over the running binary. The previous
binary stays as `quark.old`. Older or equal versions are never installed.

Restarting: Quark shuts down cleanly and re-executes the new binary in the same process (same
PID and arguments), so systemd and other supervisors see one service that kept running. If the
new binary then fails to start, it puts `quark.old` back and runs that.

**What the checksum does and doesn't prove.** `SHA256SUMS` comes from the same release as the
archive, so it catches a broken or truncated download, not a malicious release: whoever can
publish releases on the repository can ship any binary. If that matters to you, set
`auto = "notify"` and install updates yourself.

## Building the UI in

`cargo build` embeds `web/dist` when it exists (build it with `npm ci && npm run build` in
`web/`), and otherwise serves a short page saying the dashboard wasn't built in. Cargo notices a
new `web/dist` only after `touch crates/server/build.rs`, or with `QUARK_WEB_DIST=/abs/path/to/dist`.
The image, CI and release builds do the UI first.
