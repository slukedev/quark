# Host Quark on Fly.io

One Fly app runs the whole server: chat apps, federation, calls, web chat, uploads and the
dashboard. The repository's `fly.toml` sets it up: one Machine with one volume, every port passed
straight through to Quark, and certificates from Let's Encrypt that Quark gets and renews
itself.

You need a Fly.io account, a domain you can add DNS records to, and about 15 minutes.

## 1. Install flyctl and sign in

```sh
curl -L https://fly.io/install.sh | sh
fly auth login
```

## 2. Create the app

```sh
fly launch --from https://github.com/slukedev/quark --into quark --copy-config --no-deploy --ha=false
cd quark
```

Pick an app name and a region near you. `--ha=false` matters: Quark keeps its data on the
Machine's volume, so it runs as one Machine.

## 3. Get a dedicated IPv4

Calls need UDP, which Fly only carries on a dedicated IPv4 (billed monthly by Fly). Chat apps
on IPv4 use it too.

```sh
fly ips allocate-v4
fly ips allocate-v6
fly ips list
```

## 4. Tell Quark its domain

Use your chat domain and the IPv4 from `fly ips list`:

```sh
fly secrets set --stage \
  QUARK_DOMAIN=chat.example.com \
  QUARK_ADMINS=you@chat.example.com \
  QUARK_TURN_EXTERNAL_IP=203.0.113.7
```

`QUARK_ACME_EMAIL=you@example.com` is optional: a contact address for Let's Encrypt.

## 5. Add DNS records

| Name | Type | Value |
|---|---|---|
| `chat.example.com` | A | the dedicated IPv4 |
| `chat.example.com` | AAAA | the IPv6 |
| `rooms.chat.example.com` | CNAME | `chat.example.com` |
| `upload.chat.example.com` | CNAME | `chat.example.com` |
| `_xmpp-client._tcp.chat.example.com` | SRV | `0 5 5222 chat.example.com` |
| `_xmpps-client._tcp.chat.example.com` | SRV | `0 5 5223 chat.example.com` |
| `_xmpp-server._tcp.chat.example.com` | SRV | `0 5 5269 chat.example.com` |
| `_xmpps-server._tcp.chat.example.com` | SRV | `0 5 5270 chat.example.com` |

`rooms.` and `upload.` are the group chat and file services; they get certificates of their
own, so other servers can reach them.

## 6. Deploy

```sh
fly deploy --ha=false
fly logs
```

This builds the image from the repository on Fly's builders. To skip the build, deploy the
published image instead: `fly deploy --ha=false --image ghcr.io/slukedev/quark:edge` for the
newest commit on main (recommended for now), or `:0.3` for the latest stable release.

The first start writes `/var/lib/quark/quark.toml`. Until Let's Encrypt has checked the domain
Quark uses a self-signed certificate; once DNS points at the app the log says
`got a certificate from the ACME CA`. If it can't yet (DNS not there), it tries again after 10
minutes, then less often, up to every 6 hours.

## 7. Make the first admin account

```sh
fly ssh console
```

Then, on the Machine, make an invite and open its link in your chat app (Conversations, Monal,
Gajim, Dino...) to pick your password there:

```sh
echo '{"cmd":"invite.create","args":{"host":"chat.example.com","username":"you","role":"admin","days":1,"reusable":false}}' | quark ctl
```

Or make the account with a password directly:

```sh
echo '{"cmd":"account.create","args":{"host":"chat.example.com","user":"you","password":"a long password","role":"admin"}}' | quark ctl
```

`quark ctl` talks to the running server over its local socket, so only people who can
`fly ssh` into the app can do this.

## 8. Open the dashboard

`https://chat.example.com/dashboard`. Sign in with the account from step 7. Point your chat
app at `you@chat.example.com`.

## Updating

Quark updates itself on Fly: the image keeps updates on the volume, so they survive restarts.
Open **Settings > Updates** in the dashboard and pick:

- **Track: Edge** (recommended for now): a build of every commit on main, as soon as CI has
  built it. **Stable** follows tagged releases.
- **Automatic updates: Install**: Quark checks about every 6 hours and installs a newer build on
  its own. **Notify** only shows it, for you to install with **Update now**.

The same in `/var/lib/quark/quark.toml`:

```toml
[update]
channel = "edge"     # or "stable"
auto = "install"     # or "notify", "off"
```

An install downloads the build for the Machine's CPU (x86_64 or arm64), checks its checksum,
test-runs it with your config, swaps it in and restarts Quark in place; chat apps reconnect by
themselves within seconds. If the new build doesn't start, the previous one comes back.

**A deploy still decides.** `fly deploy` of a newer image (from source or with `--image`) always
runs that image: updates installed over the previous image are set aside. Quark then keeps
updating from there.

**Rolling back.** Deploy the version you want: `fly deploy --ha=false --image
ghcr.io/slukedev/quark:0.3.0` (or a tag of an earlier release). Set **Automatic updates** to
**Notify** or **Off** first if it shouldn't move on again.

## Good to know

- **One Machine.** Don't scale to two: each would be a separate server with its own data. To
  move regions, snapshot the volume (Fly takes one daily) and restore it in the new region.
- **Calls** go peer to peer when they can. For the relay, `fly.toml` opens ports 49160 to
  49175: 16 relayed addresses at once, and a call through the relay uses one or two. For more,
  add UDP services for more ports and raise `QUARK_TURN_RELAY_MAX` to match: Fly keeps each
  packet's port number, so every relayed port needs its own service.
- **Client addresses.** Fly's proxy passes each connection through with a PROXY protocol header,
  so sign-in limits and logs see the real client. Quark only reads that header from Fly's
  proxy network (`172.16.0.0/16`).
- **Certificates** live in `/var/lib/quark/certs/<name>.acme/`. Quark renews them 30 days before
  they expire (or with a third of their life left, for short-lived ones). To try things out without Let's Encrypt's rate limits, set
  `QUARK_ACME=letsencrypt-staging` (browsers won't trust those).
- **Settings** in `fly.toml` `[env]` win over `quark.toml` at every start; the rest of
  `quark.toml` (and every chat setting in the dashboard) is yours to change.
