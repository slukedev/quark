import type { Account, Device, HostSnapshot, Invite, OmemoDevice, Role, Room, Settings, Snapshot } from "../src/lib/types.ts";
import { createUpdate, type UpdateWorld } from "./update.ts";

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
  update: { auto: "off" | "notify" | "install"; channel: "stable" | "edge" };
  updater: UpdateWorld;
  stats: { base: number; t0: number };
  membersInvite: boolean;
  /** OMEMO devices by bare JID, newest first. */
  omemo: Map<string, OmemoDevice[]>;
  pushNodes: Map<string, number>;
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
    pushServer: { on: false, host: `push.${host}`, federated: false },
    minPassword: { on: false, length: 8 },
    lockout: { on: false, tries: 10, minutes: 5 },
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

const LABELS = ["Pixel 8", "iPhone", "Work laptop", "Gajim on the desktop", "Dino", "Monal on the iPad", "Conversations", "Cheogram", "Old phone", null, null];
const LONG_LABELS = [
  "Margaret's iPad in the kitchen, the old one with the cracked screen",
  "Conversations on the Samsung that Peter set up for the trip to Lisbon",
  "Grandpa's reading tablet (do not update, it forgets the big font)",
];

function hex(r: () => number, n: number): string {
  let out = "";
  while (out.length < n) out += Math.floor(r() * 16).toString(16);
  return out;
}

function omemoDevice(r: () => number, now: number, o: Partial<OmemoDevice> & { ageDays?: number } = {}): OmemoDevice {
  const { ageDays, ...over } = o;
  const age = (ageDays ?? r() * 200) * DAY;
  return {
    id: Math.floor(r() * 2 ** 31) + 1,
    label: LABELS[Math.floor(r() * LABELS.length)] ?? null,
    versions: r() > 0.25 ? ["legacy", "v2"] : ["legacy"],
    fingerprint: hex(r, 64),
    updated: new Date(now - age).toISOString(),
    ...over,
  };
}

const newest = (list: OmemoDevice[]) => list.toSorted((a, b) => (b.updated ? Date.parse(b.updated) : 0) - (a.updated ? Date.parse(a.updated) : 0));

/**
 * Seeded so every case is on hand: luke and sam have a few devices, among them one that never published keys and
 * one on the old protocol only; alex has none, jo has one, the long-named account has about 40 with long labels.
 */
function seedOmemo(r: () => number, now: number, hosts: HostSnapshot[]): Map<string, OmemoDevice[]> {
  const out = new Map<string, OmemoDevice[]>();
  for (const h of hosts) {
    for (const a of h.accounts) {
      const jid = `${a.user}@${h.host}`;
      let list: OmemoDevice[];
      if (a.user === "luke") {
        list = [
          omemoDevice(r, now, { label: "Pixel 8", versions: ["legacy", "v2"], ageDays: 0.2 }),
          omemoDevice(r, now, { label: "Gajim on the desktop", versions: ["v2"], ageDays: 3 }),
          omemoDevice(r, now, { label: null, versions: ["legacy"], ageDays: 41 }),
          omemoDevice(r, now, { label: "Old phone", versions: ["legacy"], fingerprint: null, updated: null }),
        ];
      } else if (a.user === "sam") {
        list = [
          omemoDevice(r, now, { label: "Conversations", versions: ["legacy", "v2"], ageDays: 0.01 }),
          omemoDevice(r, now, { label: "Monal on the iPad", versions: ["legacy"], ageDays: 12 }),
          omemoDevice(r, now, { label: null, versions: ["legacy"], fingerprint: null, updated: new Date(now - 230 * DAY).toISOString() }),
        ];
      } else if (a.user === "alex") {
        list = [];
      } else if (a.user === "jo") {
        list = [omemoDevice(r, now, { label: "Dino", versions: ["v2"], ageDays: 6 })];
      } else if (a.user.startsWith("grandma")) {
        list = Array.from({ length: 41 }, (_, i) =>
          omemoDevice(r, now, {
            ...(i % 7 === 3 ? { label: null } : i % 5 === 0 ? { label: LONG_LABELS[i % LONG_LABELS.length]! } : {}),
            ...(i % 9 === 4 ? { fingerprint: null, updated: null } : {}),
            ageDays: i * 9 + r() * 5,
          }),
        );
      } else {
        list = Array.from({ length: Math.floor(r() * 3) }, () => omemoDevice(r, now));
      }
      out.set(jid, newest(list));
    }
  }
  return out;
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
    pushHost: null,
    pushDevices: null,
    pushGateway: false,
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
session_hours = 12

[update]
auto = "notify"
channel = "stable"
`;

const GATEWAY = `
[push_gateway]
url = "https://push.example.net/api/xmpp"
key_id = "chat.example.com"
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
      hosts.push(host(second, [account(r, now, "luke", "admin", 0), account(r, now, "nan", "member", 1)], [], rooms(r, `rooms.${second}`, 1), { selfSigned: false, notAfter: now + 70 * DAY, issuer: "Let's Encrypt E6" }, { federation: false, pushServer: { on: true, host: `push.${second}`, federated: true } }));
    }
    if (scenario === "many") hosts[0]!.settings.pushServer = { on: true, host: `push.${main}`, federated: true };
  }

  for (const h of hosts) for (const a of h.accounts) if (!passwords.has(`${a.user}@${h.host}`)) passwords.set(`${a.user}@${h.host}`, "password");

  const omemo = seedOmemo(rand(7), now, hosts);
  const startedAt = now - (scenario === "first-run" ? 4 * 60_000 : 12 * DAY - 5 * 3600_000);

  return {
    scenario,
    version: "0.2.4",
    latest,
    startedAt,
    hosts,
    passwords,
    sessions: new Map(),
    failures: new Map(),
    turn: { builtIn: true, port: 3478, relayMin: 49160, relayMax: 49200, running: scenario !== "multi" },
    config: CONFIG(hosts.map((h) => h.host)) + (scenario === "many" || scenario === "multi" ? GATEWAY : ""),
    update: { auto: "notify", channel: "stable" },
    updater: createUpdate(latest ? "stable" : "current", now, startedAt),
    stats: { base: scenario === "first-run" ? 40 : 2_400_000, t0: now },
    membersInvite: true,
    omemo,
    pushNodes: new Map(scenario === "many" ? [[main, 1284]] : scenario === "multi" ? [["family.example.org", 1]] : []),
  };
}
