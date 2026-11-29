import { describe, expect, it } from "vitest";
import { findings } from "./attention";
import type { HostSnapshot, Snapshot, UpdateInfo } from "./types";

const NOW = Date.UTC(2026, 5, 15, 12);
const DAY = 86_400_000;

function host(name: string, tls: HostSnapshot["tls"], calls = true): HostSnapshot {
  return {
    host: name,
    tls,
    settings: { signUp: "invite", history: "3m", groups: { on: true, host: "", whoCreates: "everyone" }, files: { on: true, host: "", maxMb: 1, keepDays: 1 }, push: true, federation: true, web: true, calls: { on: calls, host: "" }, welcome: null, contact: null },
    admins: [],
    accounts: [],
    invites: [],
    rooms: [],
    groupsHost: null,
    filesHost: null,
    modules: [],
    requireEncryption: true,
  };
}

function snap(hosts: HostSnapshot[], running = true): Snapshot {
  return { server: "quark", version: "0.2.4", startedAt: 0, configFile: "", certDir: "", hosts, turn: { builtIn: true, port: 3478, relayMin: 1, relayMax: 2, running }, stats: { c2s: 0, s2sIn: 0, s2sOut: 0, stanzasIn: 0, stanzasOut: 0 } };
}

const update = (latest: string | null): UpdateInfo => ({ current: "0.2.4", latest, notes: null, url: null, published: null, mode: "binary", canInstall: true, auto: "notify", checkedAt: NOW });

describe("findings", () => {
  it("is empty when all is well, including a certificate two weeks out", () => {
    expect(findings(snap([host("a", { selfSigned: false, notAfter: NOW + 14 * DAY + 1, issuer: "R11" })]), update(null), NOW)).toEqual([]);
    expect(findings(snap([host("a", null)]), update("0.2.4"), NOW)).toEqual([]);
  });

  it("puts faults first and names every host that needs a certificate", () => {
    const list = findings(
      snap([host("a", { selfSigned: false, notAfter: NOW + 3 * DAY, issuer: null }), host("b", { selfSigned: false, notAfter: NOW - 1, issuer: null }), host("c", { selfSigned: true, notAfter: null, issuer: null })], false),
      update("0.3.0"),
      NOW,
    );
    expect(list.map((f) => f.kind)).toEqual(["cert-expired", "relay-down", "cert-expiring", "cert-self-signed", "update"]);
    expect(list.find((f) => f.kind === "cert-expiring")).toMatchObject({ host: "a", days: 3 });
  });

  it("lists each DNS record to fix, but not the merely informational ones", () => {
    const problem = (service: string, severity: "warning" | "info") => ({ service, kind: "missing" as const, severity, message: `${service} needs a record.`, found: [], record: { name: `${service}.a`, priority: 0, weight: 5, port: 5322, target: "a" }, zone: `${service}.a. 3600 IN SRV 0 5 5322 a.` });
    const h: HostSnapshot = { ...host("a", null), dns: { status: "warning", checkedAt: NOW, problems: [problem("_xmpp-client._tcp", "warning"), problem("_xmpps-client._tcp", "info")], unchecked: [], ports: { c2s: 5322, c2sTls: 5323, s2s: null, s2sTls: null } } };
    const list = findings(snap([h]), null, NOW);
    expect(list).toEqual([{ id: "dns-a-_xmpp-client._tcp", kind: "dns-record", severity: "attention", host: "a", message: "_xmpp-client._tcp needs a record.", zone: "_xmpp-client._tcp.a. 3600 IN SRV 0 5 5322 a." }]);
  });

  it("doesn't call a stopped relay a problem when calls are off", () => {
    expect(findings(snap([host("a", null, false)], false), null, NOW)).toEqual([]);
  });
});
