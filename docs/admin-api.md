# Quark admin API

Quark is managed through one JSON protocol, reachable two ways:

- **`quark ctl`** inside the container (or on the host). It reads one JSON request from standard
  input, sends it over the admin Unix socket (`<data_dir>/admin.sock`, mode 0600), prints one JSON
  response line and exits 0 (also on a refused request; non-zero only when the server can't be
  reached). This is what Gluon uses: `docker exec -i <container> quark ctl`, so no port is opened
  and secrets never show up in a process list.
- **HTTP** `POST /admin/api` on the web listener, with `Authorization: Bearer <admin token>`. The
  token lives in `<data_dir>/admin.token` (created on first start). Off unless `admin_api = true` in `[http]`.
- **The dashboard** `POST /dashboard/api/call` with a signed-in admin's session cookie, from the
  dashboard page Quark serves itself ([dashboard.md](dashboard.md)). Same commands and answers;
  members get only `status`, the `me.*` commands below, and `account.omemo` and
  `account.omemo.remove` for their own account (`forbidden` for any other `jid`). The admin token above is a separate
  thing and is never accepted there.

## Envelope

Request:

```json
{ "cmd": "account.create", "args": { "host": "chat.example.com", "user": "sam", "password": "…", "role": "member" } }
```

Response:

```json
{ "ok": true, "value": { … } }
{ "ok": false, "code": "exists", "error": "There's already an account called sam@chat.example.com." }
```

`error` is a plain sentence meant to be shown to a person as is. `code` is stable and machine
readable: `invalid`, `not_found`, `exists`, `not_enabled`, `config`, `internal`, and
`unavailable` (GitHub can't be reached for an update). The dashboard adds `unauthorized` (HTTP
401), `forbidden` (403) and `rate_limited` (429, with `Retry-After` in seconds).

Changes are written to the audit log (log target `quark::audit`) with `via` (socket, http,
dashboard) and, from the dashboard, the signed-in JID as `actor`.

All times are **milliseconds since the Unix epoch**. All JIDs are normalized (lowercase local and
domain parts).

## Shared shapes

`Settings` is exactly Gluon's `ChatSettings` (`src/lib/chat-types.ts`):

```ts
{
  signUp: "closed" | "invite" | "open",
  history: "off" | "1w" | "1m" | "3m" | "1y" | "never",
  groups: { on: boolean, host: string, whoCreates: "everyone" | "admins" },
  files: { on: boolean, host: string, maxMb: number, keepDays: number },
  push: boolean,
  federation: boolean,
  web: boolean,
  calls: { on: boolean, host: string },
  // Quark's own: the push app server (docs/config.md#push-app-server). Off by default.
  pushServer: { on: boolean, host: string /* push.<domain> */, federated: boolean },
  // Quark's own: a minimum length for new passwords. Off by default (any password but an empty one).
  minPassword: { on: boolean, length: number /* 1 to 128, 8 by default */ },
  // Quark's own: dashboard sign-ins for one account wait after wrong passwords. Off by default.
  lockout: { on: boolean, tries: number /* 1 to 100, 10 */, minutes: number /* 1 to 1440, 5 */ },
  welcome: string | null,
  contact: string | null,
}
```

Quark applies every setting live. Nothing needs a restart. `pushServer`, `minPassword` and
`lockout` aren't part of Gluon's `ChatSettings`: when `settings.set` gets settings without one,
it stays as it was, and fields left out of one take their defaults. With `federated`, accounts on
other servers may register devices with the push server too.

`minPassword` applies to passwords people choose themselves (in-band registration and password
changes, `me.password`) and to those set with `account.create` and `account.update`. Admins
using the ad-hoc commands in a chat app (XEP-0133) choose any password, and imports keep theirs.
Passwords already set keep working. An empty password is always refused.

`lockout` applies to dashboard sign-ins and to the current password `me.password` checks: after
`tries` wrong passwords for one account, each try for it waits, starting at 2 seconds and
doubling up to `minutes`, from any address, until a right password or an hour (or `minutes`, if
longer) without failures. Turning it off lifts any wait at once. Chat apps signing in (SASL) are
never held per account. The limits per address apply either way (see
[dashboard.md](dashboard.md#signing-in)).

`Invite`:

```ts
{ token: string, username: string | null, role: "member" | "admin", created: number, expires: number,
  uri: string /* xmpp:chat.example.com?register;preauth=TOKEN or xmpp:user@host?register;preauth=… */,
  page: string | null /* https://<host>/invite/<token> when web is on */, reusable: boolean, reset: boolean }
```

## Commands

### `status`
`{}` → `{ server: "quark", version: string, startedAt: number, configFile: string, dataDir: string }`.
Cheap; use it as a liveness check.

### `snapshot`
`{}` →

```ts
{
  server: "quark",
  version: string,            // e.g. "0.1.0"
  startedAt: number,
  configFile: string,         // path inside the container, e.g. /etc/quark/quark.toml
  certDir: string,            // where <host>.crt / <host>.key are picked up (hot reloaded)
  hosts: [{
    host: string,
    settings: Settings,
    admins: string[],         // JIDs listed in the config file (outrank roles set here)
    accounts: [{
      user: string,
      role: "member" | "admin",
      enabled: boolean,
      created: number | null,
      passwordChanged: number | null,
      lastActive: number | null,
      devices: [{ resource: string, client: string | null, ip: string | null, secure: boolean,
                  since: number | null, resumable: boolean, inactive: boolean }],
    }],
    invites: Invite[],
    rooms: [{ jid: string, name: string | null, description: string | null, public: boolean,
              membersOnly: boolean, persistent: boolean, occupants: number }],
    groupsHost: string | null,  // null when groups are off
    filesHost: string | null,   // null when files are off
    pushHost: string | null,    // null when the push server is off
    pushDevices: number | null, // devices registered with it, null when it is off
    pushGateway: boolean,       // whether [push_gateway] is complete (url, key_id, secret); never the values
    // Prosody-compatible module names for what is on, so Gluon's capability list works unchanged:
    // tls saslauth carbons pep bookmarks smacks csi_simple mam muc muc_mam http_file_share
    // cloud_notify s2s bosh websocket invites invites_register server_contact_info
    // turn_external external_services blocklist vcard4 vcard_legacy register ping time version
    // uptime lastactivity offline roster disco private account_activity welcome
    // push_appserver (the push server, which Prosody has as a community module)
    modules: string[],
    requireEncryption: boolean,
    tls: { selfSigned: boolean, notAfter: number | null, issuer: string | null } | null,
    // The SRV self-check (docs/config.md#public-ports-and-srv-records). "skipped" for domains
    // without public DNS; "unchecked" before the first check, or when a lookup failed and
    // nothing else is wrong; "warning" when some app or server can't find a listener. Problems
    // of severity "info" (no direct TLS record) don't change an "ok".
    dns: {
      status: "ok" | "warning" | "unchecked" | "skipped",
      checkedAt: number | null,
      problems: [{
        service: "_xmpp-client._tcp" | "_xmpps-client._tcp" | "_xmpp-server._tcp" | "_xmpps-server._tcp",
        kind: "missing" | "wrong-port" | "not-offered",
        severity: "warning" | "info",
        message: string,          // a plain sentence
        found: number[],          // ports the existing records name (at most 16)
        record: { name: string, priority: number, weight: number, port: number, target: string },  // to create
        zone: string,             // the same as a zone file line
      }],
      unchecked: [{ service: string, reason: string }],  // lookups that failed
      ports: { c2s: number | null, c2sTls: number | null, s2s: number | null, s2sTls: number | null },  // public ports
    },
  }],
  turn: { builtIn: boolean, port: number, relayMin: number, relayMax: number, running: boolean },
  stats: { c2s: number, s2sIn: number, s2sOut: number, stanzasIn: number, stanzasOut: number },
}
```

### Accounts
- `account.create` `{ host, user, password, role: "member"|"admin" }` → `true`.
  `exists` when taken. Usernames match `^[a-z0-9][a-z0-9._-]{0,63}$`.
- `account.update` `{ host, user, password?, role?, enabled?, signOut?: true | "<resource>" }` →
  `{ closed: number }` (sessions closed). Turning an account off or changing its password also
  closes its sessions.
- `account.delete` `{ host, user }` → `true` (also when it didn't exist). Removes roster, archive,
  PEP data and closes sessions.

### OMEMO keys (XEP-0384)
Both OMEMO versions: legacy 0.3 (`eu.siacs.conversations.axolotl`) and OMEMO 2 (`urn:xmpp:omemo:2`).
`jid` is the account's bare JID; `invalid` with a resource or without a local part, `not_found` for
an account that doesn't exist.

- `account.omemo` `{ jid }` →

  ```ts
  { devices: [{
      id: number,                        // the device id (1 to 4294967295)
      label: string | null,              // from the OMEMO 2 device list, 128 characters at most,
                                         // without control or invisible characters
      versions: ("legacy" | "v2")[],     // the device lists that have it
      fingerprint: string | null,        // the identity key: 64 lowercase hex characters (32 bytes,
                                         // without legacy's 0x05 type byte), OMEMO 2's when both
                                         // bundles have one; null without a readable bundle
      updated: string | null,            // RFC 3339, when its bundle (or else the list) was published
  }] }
  ```

  Newest first, then by id. Devices are the ones in a device list; bundles of devices in neither
  aren't listed. `updated` is a string here, unlike the milliseconds elsewhere in this API.
- `account.omemo.remove` `{ jid, id }` → `{ removed: true }`. Takes the device out of both device
  lists and deletes its legacy bundle node and its OMEMO 2 bundle item, notifying contacts and the
  account's own apps as if one of them had done it. `id` is a JSON number; `not_found` when the
  account has nothing of that device (so a second call says so). An app still signed in with that
  device adds it back the next time it starts; sign it out first.

### Moving accounts (XEP-0227)
Accounts move between servers in the Portable Import/Export Format, which Prosody
(`mod_storage_xep0227`) and ejabberd (`export_piefxis` / `import_piefxis`) also read and write.

- `account.export` `{ host?: string, users?: string[] }` → `{ xml: string, accounts: number }`.
  Every account on every domain, or on `host`, or just `users` there (`not_found` when one doesn't
  exist). Each `<user/>` carries its SCRAM keys (Quark never has passwords), contacts, vCard,
  private XML storage, waiting offline messages, a `<account xmlns='urn:quark:pie:0' role
  enabled created/>` element, and whatever modules add (PEP, archives). **The keys let someone
  test passwords offline: treat an export like a password database.**
- `account.import` `{ xml: string, host?: string }` →
  `{ created: string[], skipped: [{ jid, reason }], notes: string[] }`. Only `host`'s accounts
  when given. Accounts that already exist, invalid usernames and domains this server doesn't
  serve are skipped (nothing is overwritten); `invalid` when the text isn't an export or holds no
  accounts. Up to 32 MB per request.
  - Keys come from `<scram-credentials/>` (SHA-1, SHA-256, SHA-512, each with its own salt and
    iteration count), else from a plain `password` attribute (kept as is, whatever
    `minPassword` says), else the account gets a random password and a note suggests a reset
    invite.
  - Prosody keeps SCRAM-SHA-1 keys only, and ejabberd may keep SCRAM-SHA-256 only. Apps that
    sign in only with a hash the account has no keys for are told the password is wrong:
    SCRAM-SHA-1 locks out Dino, Movim and Pidgin; SCRAM-SHA-256 Beagle IM and Siskin;
    SCRAM-SHA-512 Conversations, Monal and Kaidan. (Saying anything else would tell anyone which
    usernames exist.) One sign-in with the password on the dashboard, or in an app that uses
    PLAIN, fills in the other keys, as does a new password. `notes` has one line per missing
    hash, and the server log says when a sign-in was refused for this reason.
  - Imports don't send welcome messages.

### Invites (XEP-0401 / XEP-0379)
- `invite.create` `{ host, username: string|null, role, days: number, reusable: boolean, reset?: boolean }`
  → `Invite`. `exists` when `username` is taken. With `reset: true` (and the `username` of an
  existing account) the link sets a new password instead of making an account, and signs the
  account's devices out. Returned invites also carry `inviter` (a JID, for invites members made
  for friends, or null) and `uses`.
- `invite.revoke` `{ host, token }` → `true`.
- `invite.peek` `{ host, token }` → `{ expires, username, uri } | null`.

### Group chats
- `room.create` `{ service, room, name, description, public, membersOnly, owner: string|null }` → `{ jid }`.
- `room.destroy` `{ jid, reason: string|null }` → `true`.

### Settings
- `settings.get` `{ host }` → `Settings`.
- `settings.set` `{ host, settings: Settings }` → `{ applied: true, notes: string[] }`.

### Config file
- `config.get` `{}` → `{ file: string, text: string }`.
- `config.check` `{ text }` → `{ ok: boolean, line: number | null, message: string }`.
- `config.set` `{ text }` → `{ ok: true }` after checking, writing atomically and reloading.
  Refused with `config` when the text doesn't check.
- `reload` `{}` → `{ reloaded: true, certs: number }`. Re-reads the config file and certificates.

### Calls (XEP-0215)
- `turn.set` `{ secret: string | null, host: string | null, port: number | null }` → `true`.
  With a secret, Quark hands out time-limited TURN credentials (coturn's `use-auth-secret`
  scheme) for an external relay. Without one, it uses its built-in relay when that's enabled.

### Messages
- `message.send` `{ from: string /* bare or full JID on this server, or the domain */, to: string,
  body: string, subject?: string }` → `true`. For server notifications (Gluon alerts) without
  signing in as a client.

### Updates
`Build` is `{ version: string, commit: string | null /* 40 hex */, time: number | null /* the commit's */,
channel: "stable" | "edge" | "dev" }`.

- `update.check` `{}` → `{ current: string, latest: string | null, notes: string | null, url: string | null,
  published: number | null, mode: "binary" | "volume" | "container", canInstall: boolean,
  auto: "off" | "notify" | "install", checkedAt: number, build: Build, channel: "stable" | "edge",
  latestBuild: Build | null, commits: { sha, title, url }[] | null, totalCommits: number | null,
  compareUrl: string | null, repoUrl: string | null, installBlocked: string | null }`. Asks GitHub
  unless it did in the last five minutes. `latest` is the version of the newest build on
  `[update] channel` that is newer than this one, or null; on edge it can equal `current`, with
  `latestBuild.commit` telling them apart. `commits` lists up to 20, newest first, between this
  build and the edge build. `installBlocked` says in one sentence why this install can't update
  itself (a container updated with its image, a read-only volume, a folder Quark can't write,
  a build with nothing for this CPU), or is null.
- `update.install` `{}` → `{ started: true }`. Checks again, then downloads, checks and swaps in
  the build in the background and restarts (see [dashboard.md](dashboard.md#updates)). `invalid`
  when `installBlocked` is set, when nothing is newer, while shutting down, or while another
  install runs.
- `update.status` `{}` → `{ phase: "idle" | "checking" | "downloading" | "verifying" | "installing" |
  "restarting" | "failed", received: number, total: number | null, target: Build | null,
  error: string | null, startedAt: number, build: Build }`. How an install is going, without
  asking GitHub. After the restart a new process answers: a new `startedAt`, and `build` says
  whether it is the target or the build before (a rollback).

### Your own account (dashboard only)
Always about the signed-in account; arguments can't name another one.
- `me.get` `{}` → `{ jid, role, created, passwordChanged, lastActive, devices: [{ resource, client, ip, since,
  current }], storageMb, canInvite, minPassword: number | null }`. `minPassword`: the characters
  a new password needs, null when there is no minimum.
- `me.password` `{ current, next }` → `{}`. Ends the account's other dashboard sessions. Wrong
  current passwords count like failed dashboard sign-ins (`rate_limited` once they wait).
- `me.signout` `{ resource }` → `{}`. Signs that device out.
- `me.sessions` `{}` → `[{ id, created, lastSeen, ua, current }]`; `me.sessions.revoke` `{ id }` → `{}`.
- `me.invite` `{}` → `Invite` for a friend (a week, one use). `forbidden` while sign-up is closed.
