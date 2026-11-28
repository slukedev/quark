import type { IncomingMessage, ServerResponse } from "node:http";
import { randomBytes } from "node:crypto";
import type { Account, Invite, Role, Settings } from "../src/lib/types.ts";
import { createWorld, invite, type Scenario, type World, type DashSessionRec } from "./state.ts";

const DAY = 86_400_000;
const ADMIN_ONLY_FOR_MEMBERS = new Set(["status", "me.get", "me.password", "me.signout", "me.sessions", "me.sessions.revoke", "me.invite"]);

class Refusal extends Error {
  status: number;
  code: string;
  retryAfter?: number;
  constructor(status: number, code: string, message: string, retryAfter?: number) {
    super(message);
    this.status = status;
    this.code = code;
    if (retryAfter !== undefined) this.retryAfter = retryAfter;
  }
}

export interface Mock {
  handle(req: IncomingMessage, res: ServerResponse): Promise<boolean>;
  world(): World;
}

function send(res: ServerResponse, status: number, body: unknown, headers: Record<string, string> = {}) {
  res.writeHead(status, { "content-type": "application/json", "cache-control": "no-store", ...headers });
  res.end(JSON.stringify(body));
}

async function readJson(req: IncomingMessage): Promise<Record<string, unknown>> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const c of req) {
    size += (c as Buffer).length;
    if (size > 1_000_000) throw new Refusal(413, "invalid", "That request is too big.");
    chunks.push(c as Buffer);
  }
  if (!chunks.length) return {};
  try {
    const v = JSON.parse(Buffer.concat(chunks).toString("utf8"));
    return v && typeof v === "object" ? v : {};
  } catch {
    throw new Refusal(400, "invalid", "That request isn't valid JSON.");
  }
}

function cookie(req: IncomingMessage, name: string): string | null {
  const raw = req.headers.cookie ?? "";
  for (const part of raw.split(";")) {
    const [k, ...v] = part.trim().split("=");
    if (k === name) return decodeURIComponent(v.join("="));
  }
  return null;
}

const str = (v: unknown, what: string): string => {
  if (typeof v !== "string") throw new Refusal(400, "invalid", `${what} is missing.`);
  return v;
};

export function createMock(scenario: Scenario = "default"): Mock {
  let w = createWorld(scenario);
  let latency = 0;
  const failNext = new Map<string, string>();

  function hostOf(name: unknown) {
    const h = w.hosts.find((x) => x.host === name);
    if (!h) throw new Refusal(400, "not_found", `This server doesn't serve ${String(name)}.`);
    return h;
  }

  function stats() {
    const now = Date.now();
    const secs = (now - w.stats.t0) / 1000;
    const wave = 6 + 4 * Math.sin(secs / 40) + 2 * Math.sin(secs / 7);
    const devices = w.hosts.reduce((n, h) => n + h.accounts.reduce((m, a) => m + a.devices.length, 0), 0);
    const s2s = w.hosts.some((h) => h.settings.federation) && w.scenario !== "first-run" ? 7 : 0;
    const flow = w.scenario === "first-run" ? 0.2 : wave;
    return {
      c2s: devices,
      s2sIn: s2s ? s2s - 2 : 0,
      s2sOut: s2s,
      stanzasIn: Math.floor(w.stats.base + secs * flow * 1.1),
      stanzasOut: Math.floor(w.stats.base * 1.3 + secs * flow * 1.6),
    };
  }

  function snapshot() {
    return {
      server: "quark",
      version: w.version,
      startedAt: w.startedAt,
      configFile: "/etc/quark/quark.toml",
      certDir: "/etc/quark/certs",
      hosts: w.hosts.map((x) => {
        const h = { ...x, pushGateway: /^\[push_gateway\]/m.test(w.config) };
        const push = h.settings.pushServer;
        if (!push?.on) return { ...h, pushHost: null, pushDevices: null };
        return { ...h, pushHost: push.host, pushDevices: w.pushNodes.get(h.host) ?? 0, modules: [...h.modules, "push_appserver"] };
      }),
      turn: w.turn,
      stats: stats(),
    };
  }

  function session(req: IncomingMessage, mutating: boolean): DashSessionRec {
    const token = cookie(req, "quark_dash");
    if (token && mutating && req.headers["x-quark-dashboard"] !== "1") throw new Refusal(403, "forbidden", "This request is missing the dashboard header.");
    const s = token ? w.sessions.get(token) : undefined;
    if (!s || s.expires < Date.now()) {
      if (token) w.sessions.delete(token);
      throw new Refusal(401, "unauthorized", "Your session ended. Sign in again.");
    }
    s.lastSeen = Date.now();
    return s;
  }

  function findAccount(jid: string): { h: World["hosts"][number]; a: Account } | null {
    const [user, hostName] = jid.split("@");
    const h = w.hosts.find((x) => x.host === hostName);
    const a = h?.accounts.find((x) => x.user === user);
    return h && a ? { h, a } : null;
  }

  function roleOf(h: World["hosts"][number], a: Account): Role {
    return h.admins.includes(`${a.user}@${h.host}`) ? "admin" : a.role;
  }

  function signIn(req: IncomingMessage, body: Record<string, unknown>) {
    let jid = str(body.jid, "Name").trim().toLowerCase();
    const password = str(body.password, "Password");
    if (!jid.includes("@")) {
      if (w.hosts.length !== 1) throw new Refusal(400, "invalid", "Use your full address, like you@" + w.hosts[0]!.host + ".");
      jid = `${jid}@${w.hosts[0]!.host}`;
    }
    // Failures per address always, and per account when that domain's lockout is on.
    const byIp = `ip:${req.socket.remoteAddress ?? "?"}`;
    const byAccount = `account:${jid}`;
    const lockout = w.hosts.find((x) => x.host === jid.split("@")[1])?.settings.lockout;
    const now = Date.now();
    const until = Math.max(w.failures.get(byIp)?.until ?? 0, lockout?.on ? (w.failures.get(byAccount)?.until ?? 0) : 0);
    if (until > now) throw new Refusal(429, "rate_limited", "Too many tries.", Math.ceil((until - now) / 1000));
    const found = findAccount(jid);
    if (!found || w.passwords.get(jid) !== password || !found.a.enabled) {
      const ip = (w.failures.get(byIp)?.count ?? 0) + 1;
      w.failures.set(byIp, { count: ip, until: ip >= 5 ? now + 30_000 * 2 ** (ip - 5) : 0 });
      if (lockout?.on) {
        const n = (w.failures.get(byAccount)?.count ?? 0) + 1;
        const over = n - lockout.tries;
        w.failures.set(byAccount, { count: n, until: over > 0 ? now + Math.min(2_000 * 2 ** (over - 1), lockout.minutes * 60_000) : 0 });
      }
      throw new Refusal(401, "unauthorized", "That name and password don't match.");
    }
    w.failures.delete(byAccount);
    const token = randomBytes(32).toString("base64url");
    const rec: DashSessionRec = { token, id: randomBytes(6).toString("hex"), jid, role: roleOf(found.h, found.a), created: now, lastSeen: now, expires: now + 12 * 3600_000, ua: req.headers["user-agent"] ?? null };
    w.sessions.set(token, rec);
    return rec;
  }

  /** As the server: never empty, and the domain's minimum length when that's on. */
  function checkPassword(h: World["hosts"][number], password: string) {
    if (!password) throw new Refusal(400, "invalid", "The password can't be empty.");
    const min = h.settings.minPassword;
    if (min?.on && [...password].length < min.length) throw new Refusal(400, "invalid", `Passwords here are at least ${min.length} characters.`);
  }

  function applySettings(h: World["hosts"][number], next: Settings): string[] {
    const notes: string[] = [];
    if (next.files.maxMb < 1 || next.files.maxMb > 2048) throw new Refusal(400, "invalid", "The largest file must be between 1 and 2048 MB.");
    if (next.signUp === "open" && h.settings.signUp !== "open") notes.push("New accounts are limited to 5 an hour from one address.");
    const was = h.settings.pushServer ?? { on: false, host: `push.${h.host}`, federated: false };
    const push = next.pushServer ? { ...next.pushServer, host: next.pushServer.host.toLowerCase() } : was;
    if (push.host === h.host) throw new Refusal(400, "invalid", `The push server address must differ from ${h.host}, e.g. push.${h.host}.`);
    if (push.on && ((next.groups.on && next.groups.host === push.host) || (next.files.on && next.files.host === push.host))) throw new Refusal(400, "invalid", `The push server and the ${next.groups.host === push.host ? "group chats" : "files"} need different addresses.`);
    if (push.on && (!was.on || was.host !== push.host)) notes.push(`The push server uses ${push.host}. Make sure that name points at this server (DNS) so other servers reach it.`);
    else if (was.on && !push.on) notes.push("The push server is off: devices registered with it stop getting wake-ups.");
    if (push.on && !/^\[push_gateway\]/m.test(w.config)) notes.push("The push server needs a gateway before it takes registrations: set [push_gateway] in the config file.");
    // Quark's own settings, left out (as Gluon does), stay as they were.
    const minPassword = { ...(h.settings.minPassword ?? { on: false, length: 8 }), ...next.minPassword };
    const lockout = { ...(h.settings.lockout ?? { on: false, tries: 10, minutes: 5 }), ...next.lockout };
    const whole = (n: number, lo: number, hi: number) => Number.isInteger(n) && n >= lo && n <= hi;
    if (!whole(minPassword.length, 1, 128)) throw new Refusal(400, "invalid", "The minimum password length must be between 1 and 128 characters.");
    if (!whole(lockout.tries, 1, 100)) throw new Refusal(400, "invalid", "The lockout starts after between 1 and 100 wrong passwords.");
    if (!whole(lockout.minutes, 1, 1440)) throw new Refusal(400, "invalid", "The longest lockout wait must be between 1 minute and a day.");
    const wasMin = h.settings.minPassword?.on ? h.settings.minPassword.length : null;
    const nowMin = minPassword.on ? minPassword.length : null;
    if (wasMin !== nowMin) notes.push(nowMin ? `New passwords need at least ${nowMin} characters. Passwords already set keep working.` : "New passwords have no minimum length.");
    const wasLock = h.settings.lockout;
    if (JSON.stringify(wasLock) !== JSON.stringify(lockout) && (wasLock?.on || lockout.on))
      notes.push(lockout.on ? `After ${lockout.tries} wrong passwords for one account, dashboard sign-ins to it wait, up to ${lockout.minutes} minutes.` : "Wrong passwords no longer make one account wait; the limits per address still apply.");
    next = { ...next, pushServer: push, minPassword, lockout };
    h.settings = next;
    h.groupsHost = next.groups.on ? next.groups.host : null;
    h.filesHost = next.files.on ? next.files.host : null;
    return notes;
  }

  function call(s: DashSessionRec, cmd: string, args: Record<string, unknown>): unknown {
    const forced = failNext.get(cmd);
    if (forced) {
      failNext.delete(cmd);
      throw new Refusal(500, forced, "Quark couldn't do that right now. Try again.");
    }
    const ownKeys = (cmd === "account.omemo" || cmd === "account.omemo.remove") && args.jid === s.jid;
    if (s.role !== "admin" && (cmd === "account.omemo" || cmd === "account.omemo.remove") && !ownKeys) throw new Refusal(403, "forbidden", "You can only manage your own account.");
    if (s.role !== "admin" && !ADMIN_ONLY_FOR_MEMBERS.has(cmd) && !ownKeys) throw new Refusal(403, "forbidden", "Only admins can do that.");
    const now = Date.now();
    const me = findAccount(s.jid);
    switch (cmd) {
      case "status":
        return { server: "quark", version: w.version, startedAt: w.startedAt, configFile: "/etc/quark/quark.toml", dataDir: "/var/lib/quark" };
      case "snapshot":
        return snapshot();
      case "settings.get":
        return hostOf(args.host).settings;
      case "settings.set": {
        const h = hostOf(args.host);
        return { applied: true, notes: applySettings(h, args.settings as Settings) };
      }
      case "account.create": {
        const h = hostOf(args.host);
        const user = str(args.user, "Name").toLowerCase();
        if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(user)) throw new Refusal(400, "invalid", "Use lowercase letters, digits, dots, dashes or underscores.");
        if (h.accounts.some((a) => a.user === user)) throw new Refusal(409, "exists", `There's already an account called ${user}@${h.host}.`);
        const password = str(args.password, "Password");
        checkPassword(h, password);
        h.accounts.push({ user, role: args.role === "admin" ? "admin" : "member", enabled: true, created: now, passwordChanged: null, lastActive: null, devices: [] });
        w.passwords.set(`${user}@${h.host}`, password);
        return true;
      }
      case "account.update": {
        const h = hostOf(args.host);
        const a = h.accounts.find((x) => x.user === args.user);
        if (!a) throw new Refusal(404, "not_found", "That account doesn't exist.");
        let closed = 0;
        if (typeof args.role === "string") a.role = args.role as Role;
        if (typeof args.enabled === "boolean") {
          a.enabled = args.enabled;
          if (!a.enabled) closed += a.devices.splice(0).length;
        }
        if (args.signOut === true) closed += a.devices.splice(0).length;
        else if (typeof args.signOut === "string") {
          const before = a.devices.length;
          a.devices = a.devices.filter((d) => d.resource !== args.signOut);
          closed += before - a.devices.length;
        }
        return { closed };
      }
      case "account.delete": {
        const h = hostOf(args.host);
        if (`${String(args.user)}@${h.host}` === s.jid) throw new Refusal(400, "invalid", "You can't delete the account you're signed in with.");
        h.accounts = h.accounts.filter((a) => a.user !== args.user);
        return true;
      }
      case "account.omemo": {
        const jid = str(args.jid, "Address").toLowerCase();
        if (!findAccount(jid)) throw new Refusal(404, "not_found", `${jid} doesn't exist.`);
        return { devices: w.omemo.get(jid) ?? [] };
      }
      case "account.omemo.remove": {
        const jid = str(args.jid, "Address").toLowerCase();
        const id = args.id;
        if (typeof id !== "number" || !Number.isInteger(id) || id < 1 || id > 0xffff_ffff) throw new Refusal(400, "invalid", "id is a device number from 1 to 4294967295.");
        if (!findAccount(jid)) throw new Refusal(404, "not_found", `${jid} doesn't exist.`);
        const list = w.omemo.get(jid) ?? [];
        if (!list.some((d) => d.id === id)) throw new Refusal(404, "not_found", `${jid} has no OMEMO device ${id}.`);
        w.omemo.set(jid, list.filter((d) => d.id !== id));
        return { removed: true };
      }
      case "invite.create": {
        const h = hostOf(args.host);
        const username = typeof args.username === "string" && args.username ? args.username.toLowerCase() : null;
        if (username && !args.reset && h.accounts.some((a) => a.user === username)) throw new Refusal(409, "exists", `There's already an account called ${username}@${h.host}.`);
        if (args.reset && (!username || !h.accounts.some((a) => a.user === username))) throw new Refusal(404, "not_found", "That account doesn't exist.");
        const inv: Invite = invite(h.host, now, { username, role: args.role === "admin" ? "admin" : "member", days: Number(args.days) || 7, reusable: Boolean(args.reusable), reset: Boolean(args.reset), inviter: null });
        if (!h.settings.web) inv.page = null;
        h.invites.unshift(inv);
        return inv;
      }
      case "invite.revoke": {
        const h = hostOf(args.host);
        h.invites = h.invites.filter((i) => i.token !== args.token);
        return true;
      }
      case "room.create": {
        const service = str(args.service, "Service");
        const room = str(args.room, "Address").toLowerCase();
        const h = w.hosts.find((x) => x.groupsHost === service);
        if (!h) throw new Refusal(400, "not_enabled", "Group chats are off.");
        if (!/^[a-z0-9][a-z0-9._-]{0,63}$/.test(room)) throw new Refusal(400, "invalid", "Use lowercase letters, digits, dots or dashes.");
        const jid = `${room}@${service}`;
        if (h.rooms.some((x) => x.jid === jid)) throw new Refusal(409, "exists", `There's already a group at ${jid}.`);
        h.rooms.unshift({ jid, name: (args.name as string) || null, description: (args.description as string) || null, public: Boolean(args.public), membersOnly: Boolean(args.membersOnly), persistent: true, occupants: 0 });
        return { jid };
      }
      case "room.destroy": {
        for (const h of w.hosts) h.rooms = h.rooms.filter((x) => x.jid !== args.jid);
        return true;
      }
      case "config.get":
        return { file: "/etc/quark/quark.toml", text: w.config };
      case "config.check":
        return checkConfig(str(args.text, "Text"));
      case "config.set": {
        const text = str(args.text, "Text");
        const c = checkConfig(text);
        if (!c.ok) throw new Refusal(400, "config", c.line ? `Line ${c.line}: ${c.message}` : c.message);
        w.config = text;
        const auto = /\[update\][^[]*?auto\s*=\s*"(\w+)"/.exec(text)?.[1];
        const channel = /\[update\][^[]*?channel\s*=\s*"(\w+)"/.exec(text)?.[1];
        if (auto === "off" || auto === "notify" || auto === "install") w.update.auto = auto;
        if (channel === "stable" || channel === "edge") w.update.channel = channel;
        return { ok: true };
      }
      case "reload":
        return { reloaded: true, certs: w.hosts.length };
      case "turn.set":
        return true;
      case "update.check":
        return {
          current: w.version,
          latest: w.latest,
          notes: w.latest ? "Faster group chat joins.\nFixes push for Siskin after a restart.\nThe dashboard shows certificate dates." : null,
          url: w.latest ? `https://github.com/slukedev/quark/releases/tag/v${w.latest}` : null,
          published: w.latest ? now - 2 * DAY : null,
          mode: "binary",
          canInstall: true,
          auto: w.update.auto,
          checkedAt: now,
        };
      case "update.install": {
        if (!w.latest) throw new Refusal(400, "invalid", "You're on the newest version.");
        w.update.installingUntil = now + 2500;
        w.update.restartUntil = now + 4500;
        setTimeout(() => {
          w.version = w.latest ?? w.version;
          w.latest = null;
          w.startedAt = Date.now();
        }, 4500);
        return { started: true };
      }
      case "me.get": {
        if (!me) throw new Refusal(404, "not_found", "Your account is gone.");
        return { jid: s.jid, role: s.role, created: me.a.created, passwordChanged: me.a.passwordChanged, lastActive: me.a.lastActive, devices: me.a.devices.map((d) => ({ resource: d.resource, client: d.client, ip: d.ip, since: d.since, current: false })), storageMb: 214.5, canInvite: s.role === "admin" || (me.h.settings.signUp !== "closed" && w.membersInvite), minPassword: me.h.settings.minPassword?.on ? me.h.settings.minPassword.length : null };
      }
      case "me.password": {
        if (w.passwords.get(s.jid) !== args.current) throw new Refusal(400, "invalid", "Your current password isn't right.");
        const next = str(args.next, "New password");
        if (me) checkPassword(me.h, next);
        w.passwords.set(s.jid, next);
        for (const [t, x] of w.sessions) if (x.jid === s.jid && x.token !== s.token) w.sessions.delete(t);
        return {};
      }
      case "me.signout": {
        if (!me || !me.a.devices.some((d) => d.resource === args.resource)) throw new Refusal(404, "not_found", "That device isn't connected any more.");
        me.a.devices = me.a.devices.filter((d) => d.resource !== args.resource);
        return {};
      }
      case "me.sessions":
        return [...w.sessions.values()].filter((x) => x.jid === s.jid).map((x) => ({ id: x.id, created: x.created, lastSeen: x.lastSeen, ua: x.ua, current: x.token === s.token }));
      case "me.sessions.revoke": {
        for (const [t, x] of w.sessions) if (x.jid === s.jid && x.id === args.id) w.sessions.delete(t);
        return {};
      }
      case "me.invite": {
        if (!me) throw new Refusal(404, "not_found", "Your account is gone.");
        if (s.role !== "admin" && (me.h.settings.signUp === "closed" || !w.membersInvite)) throw new Refusal(403, "forbidden", "Invites are only for admins here.");
        const inv = invite(me.h.host, now, { days: 7, inviter: s.jid });
        me.h.invites.unshift(inv);
        return inv;
      }
      default:
        throw new Refusal(400, "invalid", `Unknown command ${cmd}.`);
    }
  }

  async function control(path: string, req: IncomingMessage, res: ServerResponse) {
    const body = await readJson(req);
    if (path === "/__mock/reset") {
      w = createWorld((body.scenario as Scenario) ?? "default");
      latency = 0;
      failNext.clear();
      if (body.membersInvite === false) w.membersInvite = false;
    } else if (path === "/__mock/expire") {
      w.sessions.clear();
    } else if (path === "/__mock/latency") {
      latency = Number(body.ms) || 0;
    } else if (path === "/__mock/fail") {
      failNext.set(String(body.cmd), String(body.code ?? "internal"));
    } else if (path === "/__mock/cert") {
      for (const h of w.hosts) if (h.tls) h.tls.notAfter = Date.now() + Number(body.days) * DAY;
    }
    send(res, 200, { ok: true });
  }

  return {
    world: () => w,
    async handle(req, res) {
      const url = new URL(req.url ?? "/", "http://x");
      const path = url.pathname;
      if (path.startsWith("/__mock/") && req.method === "POST") {
        await control(path, req, res);
        return true;
      }
      if (!path.startsWith("/dashboard/api/")) return false;
      if (req.method === "OPTIONS") {
        res.writeHead(405);
        res.end();
        return true;
      }
      if (latency) await new Promise((r) => setTimeout(r, latency));
      const route = path.slice("/dashboard/api".length);
      try {
        if (Date.now() < w.update.restartUntil && Date.now() > w.update.installingUntil) throw new Refusal(503, "internal", "Quark is restarting.");
        if (route === "/meta" && req.method === "GET") {
          return send(res, 200, { ok: true, value: { server: "quark", version: w.version, hosts: w.hosts.map((x) => x.host), dashboard: true } }), true;
        }
        if (route === "/session") {
          if (req.method === "POST") {
            if (req.headers["x-quark-dashboard"] !== "1") throw new Refusal(403, "forbidden", "This request is missing the dashboard header.");
            const rec = signIn(req, await readJson(req));
            const [, host] = rec.jid.split("@");
            return send(res, 200, { ok: true, value: { expires: rec.expires, user: { jid: rec.jid, host, role: rec.role } } }, { "set-cookie": `quark_dash=${rec.token}; HttpOnly; SameSite=Strict; Path=/dashboard` }), true;
          }
          if (req.method === "GET") {
            const s = session(req, false);
            return send(res, 200, { ok: true, value: { jid: s.jid, host: s.jid.split("@")[1], role: s.role, expires: s.expires } }), true;
          }
          if (req.method === "DELETE") {
            try {
              const s = session(req, true);
              w.sessions.delete(s.token);
            } catch {
              /* already gone */
            }
            return send(res, 200, { ok: true, value: {} }, { "set-cookie": "quark_dash=; HttpOnly; SameSite=Strict; Path=/dashboard; Max-Age=0" }), true;
          }
        }
        if (route === "/call" && req.method === "POST") {
          const s = session(req, true);
          const body = await readJson(req);
          const value = call(s, str(body.cmd, "Command"), (body.args as Record<string, unknown>) ?? {});
          return send(res, 200, { ok: true, value }), true;
        }
        throw new Refusal(404, "not_found", "No such endpoint.");
      } catch (e) {
        if (e instanceof Refusal) {
          // Admin command refusals travel as HTTP 200 envelopes; only auth, permission and rate limits use the status.
          const status = route === "/call" && ![401, 403, 429, 503].includes(e.status) ? 200 : e.status;
          send(res, status, { ok: false, code: e.code, error: e.message }, e.retryAfter ? { "retry-after": String(e.retryAfter) } : {});
        } else {
          send(res, 500, { ok: false, code: "internal", error: "Something went wrong inside Quark." });
        }
        return true;
      }
    },
  };
}

function checkConfig(text: string) {
  const lines = text.split("\n");
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i]!.trim();
    if (!l || l.startsWith("#")) continue;
    if (/^\[\[?[a-z0-9_.-]+\]\]?$/i.test(l)) continue;
    if (/^[a-z0-9_.-]+\s*=\s*.+$/i.test(l)) {
      const v = l.split("=").slice(1).join("=").trim();
      const quotes = (v.match(/"/g) ?? []).length;
      if (quotes % 2) return { ok: false, line: i + 1, message: "This value has an unclosed quote." };
      if (v.startsWith("[") && !v.includes("]")) return { ok: false, line: i + 1, message: "This list isn't closed with ]." };
      continue;
    }
    return { ok: false, line: i + 1, message: "Expected a key = value line or a [table] header." };
  }
  return { ok: true, line: null, message: "Looks good." };
}
