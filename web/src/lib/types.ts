export type Role = "admin" | "member";
export type SignUp = "closed" | "invite" | "open";
export type HistoryKeep = "off" | "1w" | "1m" | "3m" | "1y" | "never";

export interface Settings {
  signUp: SignUp;
  history: HistoryKeep;
  groups: { on: boolean; host: string; whoCreates: "everyone" | "admins" };
  files: { on: boolean; host: string; maxMb: number; keepDays: number };
  push: boolean;
  federation: boolean;
  web: boolean;
  calls: { on: boolean; host: string };
  /** Quark's own, not Gluon's: left out, `settings.set` keeps it as it was. */
  pushServer?: PushServer;
  /** Quark's own, like `pushServer`: a minimum length for new passwords, off by default. */
  minPassword?: MinPassword;
  /** Quark's own, like `pushServer`: dashboard sign-ins for one account wait after wrong passwords, off by default. */
  lockout?: Lockout;
  welcome: string | null;
  contact: string | null;
}

export interface PushServer {
  on: boolean;
  host: string;
  federated: boolean;
}

export interface MinPassword {
  on: boolean;
  /** Characters, 1 to 128. */
  length: number;
}

export interface Lockout {
  on: boolean;
  /** Wrong passwords before waits start, 1 to 100. */
  tries: number;
  /** The longest wait, 1 to 1440. */
  minutes: number;
}

export interface Invite {
  token: string;
  username: string | null;
  role: Role;
  created: number;
  expires: number;
  uri: string;
  page: string | null;
  reusable: boolean;
  reset: boolean;
  inviter?: string | null;
  uses?: number;
}

export interface Device {
  resource: string;
  client: string | null;
  ip: string | null;
  secure: boolean;
  since: number | null;
  resumable: boolean;
  inactive: boolean;
}

export interface Account {
  user: string;
  role: Role;
  enabled: boolean;
  created: number | null;
  passwordChanged: number | null;
  lastActive: number | null;
  devices: Device[];
}

export interface Room {
  jid: string;
  name: string | null;
  description: string | null;
  public: boolean;
  membersOnly: boolean;
  persistent: boolean;
  occupants: number;
}

export interface Tls {
  selfSigned: boolean;
  notAfter: number | null;
  issuer: string | null;
}

/** An SRV record to create (RFC 6120 §3.2, XEP-0368). */
export interface DnsRecord {
  name: string;
  priority: number;
  weight: number;
  port: number;
  target: string;
}

export interface DnsProblem {
  service: string;
  kind: "missing" | "wrong-port" | "not-offered";
  severity: "warning" | "info";
  message: string;
  found: number[];
  record: DnsRecord;
  zone: string;
}

/** The SRV self-check: the domain's records against the ports Quark is reached at. */
export interface Dns {
  status: "ok" | "warning" | "unchecked" | "skipped";
  checkedAt: number | null;
  problems: DnsProblem[];
  unchecked: { service: string; reason: string }[];
  ports: { c2s: number | null; c2sTls: number | null; s2s: number | null; s2sTls: number | null };
}

export interface HostSnapshot {
  host: string;
  settings: Settings;
  admins: string[];
  accounts: Account[];
  invites: Invite[];
  rooms: Room[];
  groupsHost: string | null;
  filesHost: string | null;
  pushHost?: string | null;
  pushDevices?: number | null;
  pushGateway?: boolean;
  modules: string[];
  requireEncryption: boolean;
  tls: Tls | null;
  dns?: Dns;
}

export interface Snapshot {
  server: "quark";
  version: string;
  startedAt: number;
  configFile: string;
  certDir: string;
  hosts: HostSnapshot[];
  turn: { builtIn: boolean; port: number; relayMin: number; relayMax: number; running: boolean };
  stats: { c2s: number; s2sIn: number; s2sOut: number; stanzasIn: number; stanzasOut: number };
}

export interface Meta {
  server: "quark";
  version: string;
  hosts: string[];
  dashboard: boolean;
}

export interface SessionUser {
  jid: string;
  host: string;
  role: Role;
  expires: number;
}

export interface MyDevice {
  resource: string;
  client: string | null;
  ip?: string | null;
  since: number | null;
  current?: boolean;
}

export interface Me {
  jid: string;
  role: Role;
  created: number | null;
  passwordChanged?: number | null;
  lastActive?: number | null;
  devices: MyDevice[];
  storageMb?: number;
  canInvite?: boolean;
  /** Characters a new password needs; null or missing: any password that isn't empty. */
  minPassword?: number | null;
}

export type OmemoVersion = "legacy" | "v2";

export interface OmemoDevice {
  /** The device id the chat app picked: a u32. */
  id: number;
  label: string | null;
  versions: OmemoVersion[];
  /** 64 lowercase hex characters, or null while the device has no keys published. */
  fingerprint: string | null;
  /** RFC 3339. */
  updated: string | null;
}

export interface DashSession {
  id: string;
  created: number;
  lastSeen: number;
  ua?: string | null;
  current: boolean;
}

export type UpdateAuto = "off" | "notify" | "install";
export type UpdateChannel = "stable" | "edge";

export interface BuildView {
  version: string;
  /** 40 lowercase hex characters, or null for a local build. */
  commit: string | null;
  /** The commit's time. */
  time: number | null;
  channel: "stable" | "edge" | "dev";
}

export interface UpdateCommit {
  sha: string;
  title: string;
  url: string | null;
}

export interface UpdateInfo {
  current: string;
  latest: string | null;
  notes: string | null;
  url: string | null;
  published: number | null;
  mode: "binary" | "container" | "volume";
  canInstall: boolean;
  auto: UpdateAuto;
  checkedAt: number;
  build?: BuildView;
  channel?: UpdateChannel;
  latestBuild?: BuildView | null;
  commits?: UpdateCommit[] | null;
  totalCommits?: number | null;
  compareUrl?: string | null;
  repoUrl?: string | null;
  /** Why this install can't update itself, as one sentence. */
  installBlocked?: string | null;
}

export type UpdatePhase = "idle" | "checking" | "downloading" | "verifying" | "installing" | "restarting" | "failed";

export interface UpdateStatus {
  phase: UpdatePhase;
  received: number;
  total: number | null;
  target: BuildView | null;
  error: string | null;
  startedAt: number;
  build: BuildView;
}

export interface ConfigCheck {
  ok: boolean;
  line: number | null;
  message: string;
}
