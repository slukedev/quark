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
channel = "stable"   # stable (tagged releases) | edge (every commit on main)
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

Admins see **Settings > Updates**: the build that runs (its commit too, on edge), the newer one
with its commits or release notes, the track, and automatic updates. Changes there are written to
`[update]` in the config file and apply at once.

**Tracks.** `stable` follows tagged releases. `edge` follows every commit on main: CI builds each
one and publishes it to the rolling `edge` pre-release on GitHub
(`.github/workflows/edge.yml`). Edge is recommended for now. Builds know their commit and its
time (`quark build-info`), so two edge builds of one version are told apart by commit, and the
later commit wins. Quark never installs an older build: switching from edge to stable keeps the
build that runs until a release is newer.

**Checks.** Quark asks `https://api.github.com/repos/slukedev/quark/releases` a few minutes after
it starts and then about every 6 hours (`auto = "off"` stops that; a failed check is tried again
after 15 minutes, then less often). Answers are kept with their ETag, so asking again costs
nothing against GitHub's limit of 60 requests an hour per address when nothing changed; when
GitHub says to wait, Quark waits as long as GitHub's own clock says. `update.check` shows the
newest build on the track; `update.install` installs it, `update.status` follows it.

**Where updates go**, by install (`QUARK_INSTALL`):

- **A binary** (`binary`, the default outside containers) replaces itself when the folder holding
  it is writable by the user Quark runs as. The previous binary stays as `quark.old`.
- **The official image** (`volume`, which the image sets) installs onto the data volume, in
  `/var/lib/quark/bin` (`QUARK_UPDATE_DIR`), keeping the current and the previous build only. The
  entrypoint starts the build there instead of the image's own when it was installed over this
  same image, is not older than it, and passes its check (`--version`, `build-info` and
  `check-config`, run as the quark user); otherwise it starts the image's binary and logs why.
  So pulling or deploying another image always decides the version, and a broken update can't
  keep the server down. When `/var/lib/quark` is read-only or not a volume (an update would be
  gone after a restart), Quark only reports, and the Update page says why.
- **Report only** (`container`, and any other container image) never replaces anything: update
  the image. Set `QUARK_INSTALL=container` to keep the official image this way.

**Installing.** Download the build's archive for this CPU (`quark-<name>-<target>.tar.gz`, x86_64
or aarch64 Linux, up to 256 MB, 10 minutes) and its checksums from the release, over HTTPS only,
following redirects only to GitHub's download hosts. Check there's room for it (four times the
archive), clear leftovers of a download cut short, write to a temporary file and fsync it, check
its SHA-256, unpack the binary, and run it: `--version` must name the version, `build-info` the
commit (edge), and `check-config` must accept the running config. Then rename it into place. One
install runs at a time, and none starts or finishes once Quark is shutting down.

**Restarting.** Quark closes every session cleanly and re-executes the new binary in the same
process (same PID, arguments and environment), so it needs no supervisor, and systemd, Docker
(`--restart unless-stopped` or none) and Fly see one service that kept running. A stop signal
during an install stops Quark as usual; the new build runs at the next start. If the new binary
fails to start, the previous one is put back (or, for the first update on a volume, the image's
own) and runs instead.

**What the checksum does and doesn't prove.** The checksums come from the same release as the
archive, so they catch a broken or truncated download, not a malicious build: whoever can publish
releases on the repository can ship any binary. If that matters to you, set `auto = "notify"` (or
`QUARK_INSTALL=container`) and update yourself.

## Building the UI in

`cargo build` embeds `web/dist` when it exists (build it with `npm ci && npm run build` in
`web/`), and otherwise serves a short page saying the dashboard wasn't built in. Cargo notices a
new `web/dist` only after `touch crates/server/build.rs`, or with `QUARK_WEB_DIST=/abs/path/to/dist`.
The image, CI and release builds do the UI first.
