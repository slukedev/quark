# What Gluon relies on

Gluon (`src/server/chat/quark.ts`, `quark-map.ts`, `backend.ts`) drives Quark through
[the admin API](admin-api.md). Beyond the API itself, it assumes:

1. **First start in an empty `/etc/quark`** creates `quark.toml` (with the domains from
   `QUARK_DOMAIN` and admins from `QUARK_ADMINS`) and the `/etc/quark/certs` folder.
2. **The container user is named `quark`** in `/etc/passwd`; Gluon chowns copied keys to it.
   `quark ctl` works as the container's default user.
3. **The snapshot always lists `invites` and `invites_register`** in `modules`, even when sign-up
   is `closed` (admins can still invite).
4. **Notifications**: Gluon creates `gluon@<domain>` (member; `exists` is fine), then calls
   `message.send` from `gluon@<domain>/notify`, one message per recipient. A local recipient
   without an account answers `not_found`. For a group chat it sends
   `from: "<room>@<service>/<nick>"`, `to: "<room>@<service>"`, which Quark posts into the room as a
   groupchat message under that nick.
5. **`turn.builtIn: false`** means the built-in relay is turned off in the config; `turn.running`
   means it is listening.
6. **`settings.set` notes** are plain sentences shown to people. **`config.check` `line`** is
   1-based or null. **`config.get` returns the exact file text** (Gluon compares it to catch
   stale saves).
7. **`invite.page` is null when the web side is off**; Gluon then uses its own page and
   `invite.peek`.
8. Image `ghcr.io/slukedev/quark:0.2`; project URL `https://github.com/slukedev/quark`.
9. **Updates.** The image installs updates onto its data volume (`QUARK_INSTALL=volume`, the
   image's default after 0.3.0) when an admin asks or `[update] auto = "install"`, and the
   entrypoint runs one only while the container uses the image it was installed over: pulling a
   new image and recreating the container always runs the new image. `update.check` answers
   `mode: "volume"` and `canInstall: true` there, and `update.install` works. To keep updates
   to Gluon alone, start the container with `QUARK_INSTALL=container` (then `mode: "container"`,
   `canInstall: false`, `update.install` answers `invalid`, as before) or set `auto = "notify"`
   or `"off"` and don't call `update.install`. Existing calls and fields are unchanged; new fields
   are only added.
