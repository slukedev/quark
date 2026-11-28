import type { Account, Device, HostSnapshot, Invite, Role, Room, Settings, Snapshot } from "../src/lib/types.ts";

export type Scenario = "default" | "first-run" | "many" | "multi";

const DAY = 86_400_000;
const NAMES = [
  "sam", "alex", "jo", "mira", "nadia", "omar", "pia", "quinn", "rosa", "teo", "uma", "vik", "wen", "yara", "zane",
  "ada", "ben", "cleo", "dev", "eli", "fern", "gus", "hana", "ivo", "jun", "kai", "lena", "milo", "nico", "otto",
];
const CLIENTS = ["Conversations 2.17", "Monal 6.4", "Gajim 2.1", "Dino 0.5", "Siskin 7.2", "Cheogram 2.15", "Movim 0.29", "Converse.js 11"];

export interface MockUser {
  host: string;
  user: string;
  password: string;
}

export interface DashSessionRec {
  token: string;
  id: string;
  jid: string;
  role: Role;
  created: number;
  lastSeen: number;
  expires: number;
  ua: string | null;
}

export interface World {
  scenario: Scenario;
  version: string;
  latest: string | null;
  startedAt: number;
  hosts: HostSnapshot[];
  passwords: Map<string, string>;
  sessions: Map<string, DashSessionRec>;
  failures: Map<string, { count: number; until: number }>;
  turn: Snapshot["turn"];
  config: string;
  update: { auto: "off" | "notify" | "install"; channel: "stable" | "edge"; installingUntil: number; restartUntil: number };
  stats: { base: number; t0: number };
  membersInvite: boolean;
}

function rand(seed: number) {
  let s = seed >>> 0;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 2 ** 32;
  };
}

function settings(host: string, over: Partial<Settings> = {}): Settings {
  return {
    signUp: "invite",
    history: "3m",
    groups: { on: true, host: `rooms.${host}`, whoCreates: "everyone" },
    files: { on: true, host: `upload.${host}`, maxMb: 100, keepDays: 30 },
    push: true,
    federation: true,
    web: true,
    calls: { on: true, host: `turn.${host}` },
    welcome: "Welcome to the family chat. Say hi in the lobby.",
    contact: `luke@${host}`,
    ...over,
  };
}

function device(r: () => number, now: number, i: number): Device {
  const client = CLIENTS[Math.floor(r() * CLIENTS.length)] ?? null;
  return {
    resource: `${(client ?? "app").split(" ")[0]?.toLowerCase()}.${Math.floor(r() * 1e6).toString(36)}${i}`,
    client,
    ip: `203.0.113.${Math.floor(r() * 250) + 1}`,
    secure: true,
    since: now - Math.floor(r() * 9 * 3600_000),
    resumable: r() > 0.4,
    inactive: r() > 0.7,
  };
}

function account(r: () => number, now: number, user: string, role: Role, devices: number, over: Partial<Account> = {}): Account {
  return {
    user,
    role,
    enabled: true,
    created: now - Math.floor(r() * 400 * DAY) - DAY,
    passwordChanged: r() > 0.5 ? now - Math.floor(r() * 90 * DAY) : null,
    lastActive: devices > 0 ? now - Math.floor(r() * 60_000) : now - Math.floor(r() * 30 * DAY),
    devices: Array.from({ length: devices }, (_, i) => device(r, now, i)),
    ...over,
  };
}

export function invite(host: string, now: number, o: { username?: string | null; role?: Role; days?: number; reusable?: boolean; reset?: boolean; inviter?: string | null; token?: string; created?: number }): Invite {
  const token = o.token ?? Math.random().toString(36).slice(2, 12) + Math.random().toString(36).slice(2, 12);
  const created = o.created ?? now;
  const user = o.username ?? null;
  return {
    token,
    username: user,
    role: o.role ?? "member",
    created,
    expires: created + (o.days ?? 7) * DAY,
    uri: user ? `xmpp:${user}@${host}?register;preauth=${token}` : `xmpp:${host}?register;preauth=${token}`,
    page: `https://${host}/invite/${token}`,
    reusable: o.reusable ?? false,
    reset: o.reset ?? false,
    inviter: o.inviter ?? null,
    uses: 0,
  };
}

const MODULES = "tls saslauth carbons pep bookmarks smacks csi_simple mam muc muc_mam http_file_share cloud_notify s2s bosh websocket invites invites_register server_contact_info turn_external external_services blocklist vcard4 vcard_legacy register ping time version uptime lastactivity offline roster disco private account_activity welcome".split(" ");

function host(name: string, accounts: Account[], invites: Invite[], rooms: Room[], tls: HostSnapshot["tls"], over: Partial<Settings> = {}): HostSnapshot {
  const s = settings(name, over);
  return {
    host: name,
    settings: s,
    admins: [`luke@${name}`],
    accounts,
    invites,
    rooms,
    groupsHost: s.groups.on ? s.groups.host : null,
    filesHost: s.files.on ? s.files.host : null,
    modules: MODULES,
    requireEncryption: true,
    tls,
  };
}

function rooms(r: () => number, service: string, n: number): Room[] {
  const base = ["lobby", "family", "football", "book-club", "garden", "recipes", "holiday-2026", "school-run", "music", "games"];
  return Array.from({ length: n }, (_, i) => {
    const local = i < base.length ? base[i]! : `room-${i}`;
    return {
      jid: `${local}@${service}`,
      name: i < base.length ? local.replace(/-/g, " ").replace(/^./, (c) => c.toUpperCase()) : null,
      description: i % 3 === 0 ? "Plans, photos and the odd meme" : null,
      public: i % 4 !== 1,
      membersOnly: i % 4 === 1,
      persistent: true,
      occupants: Math.floor(r() * 9),
    };
  });
}

const CONFIG = (hosts: string[]) => `# Quark configuration. See docs/config.md.
[server]
data_dir = "/var/lib/quark"
log = "info"

${hosts.map((h) => `[[host]]\ndomain = "${h}"\nadmins = ["luke@${h}"]\n`).join("\n")}
[tls]
cert_dir = "/etc/quark/certs"

[dashboard]
enabled = true
origins = []
session_hours = 12

[update]
auto = "notify"
channel = "stable"
`;

export function createWorld(scenario: Scenario = "default", now = Date.now()): World {
  const r = rand(42);
  const main = "chat.example.com";
  const passwords = new Map<string, string>([
    [`luke@${main}`, "correct horse"],
    [`sam@${main}`, "sam password"],
  ]);
  let hosts: HostSnapshot[];
  let latest: string | null = "0.3.0";

  if (scenario === "first-run") {
    hosts = [host(main, [account(r, now, "luke", "admin", 1)], [], [], { selfSigned: true, notAfter: now + 365 * DAY, issuer: null }, { signUp: "closed", welcome: null, contact: null })];
    hosts[0]!.accounts[0]!.created = now - 3 * 60_000;
    latest = null;
  } else {
    const count = scenario === "many" ? 1200 : 14;
    const accts: Account[] = [account(r, now, "luke", "admin", 2), account(r, now, "sam", "member", 1)];
    for (let i = 1; accts.length < count; i++) {
      const base = NAMES[i % NAMES.length]!;
      const user = i < NAMES.length ? base : `${base}${Math.floor(i / NAMES.length)}`;
      if (user === "sam") continue;
      const online = r() > 0.55 ? Math.floor(r() * 3) + 1 : 0;
      accts.push(account(r, now, user, r() > 0.93 ? "admin" : "member", online, { enabled: r() > 0.05 }));
    }
    if (scenario !== "many") {
      accts.push(account(r, now, "grandma.margaret.thompson-whitfield", "member", 1));
    }
    const inv: Invite[] = scenario === "many"
      ? Array.from({ length: 40 }, (_, i) => invite(main, now, { username: i % 2 ? null : `guest${i}`, days: (i % 7) + 1, created: now - i * 3600_000, token: `tok${i}abcdefgh` }))
      : [
          invite(main, now, { username: "dana", days: 7, created: now - 2 * DAY, token: "dana8f2kq1x" }),
          invite(main, now, { username: null, days: 30, reusable: true, created: now - 5 * DAY, token: "family7h2m4p" }),
          invite(main, now, { username: "omar", reset: true, days: 1, created: now - 3600_000, token: "omarreset91" }),
        ];
    hosts = [host(main, accts, inv, rooms(r, `rooms.${main}`, scenario === "many" ? 300 : 6), { selfSigned: false, notAfter: now + 12 * DAY, issuer: "Let's Encrypt R11" })];
    if (scenario === "multi") {
      const second = "family.example.org";
      passwords.set(`luke@${second}`, "correct horse");
      hosts.push(host(second, [account(r, now, "luke", "admin", 0), account(r, now, "nan", "member", 1)], [], rooms(r, `rooms.${second}`, 1), { selfSigned: false, notAfter: now + 70 * DAY, issuer: "Let's Encrypt E6" }, { federation: false }));
    }
  }

  for (const h of hosts) for (const a of h.accounts) if (!passwords.has(`${a.user}@${h.host}`)) passwords.set(`${a.user}@${h.host}`, "password");

  return {
    scenario,
    version: "0.2.4",
    latest,
    startedAt: now - (scenario === "first-run" ? 4 * 60_000 : 12 * DAY - 5 * 3600_000),
    hosts,
    passwords,
    sessions: new Map(),
    failures: new Map(),
    turn: { builtIn: true, port: 3478, relayMin: 49160, relayMax: 49200, running: scenario !== "multi" },
    config: CONFIG(hosts.map((h) => h.host)),
    update: { auto: "notify", channel: "stable", installingUntil: 0, restartUntil: 0 },
    stats: { base: scenario === "first-run" ? 40 : 2_400_000, t0: now },
    membersInvite: true,
  };
}
