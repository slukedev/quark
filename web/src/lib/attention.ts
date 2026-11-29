import { daysLeft } from "./format";
import type { Snapshot, UpdateInfo } from "./types";
import { hasUpdate, updateLabel } from "./updater";

export type Severity = "fault" | "attention";

export type Finding =
  | { id: string; kind: "cert-expired"; severity: "fault"; host: string }
  | { id: string; kind: "cert-expiring"; severity: "attention"; host: string; days: number }
  | { id: string; kind: "cert-self-signed"; severity: "attention"; host: string }
  | { id: string; kind: "dns-record"; severity: "attention"; host: string; message: string; zone: string }
  | { id: string; kind: "relay-down"; severity: "fault" }
  | { id: string; kind: "update"; severity: "attention"; latest: string };

const CERT_WARN_DAYS = 14;

/** Everything that needs a person, worst first. Each item is said once, here, and nowhere else on the page. */
export function findings(snap: Snapshot, update: UpdateInfo | null | undefined, now: number): Finding[] {
  const out: Finding[] = [];
  for (const h of snap.hosts) {
    const tls = h.tls;
    if (!tls) continue;
    if (tls.selfSigned) out.push({ id: `self-${h.host}`, kind: "cert-self-signed", severity: "attention", host: h.host });
    else if (tls.notAfter !== null) {
      const days = daysLeft(tls.notAfter, now);
      if (tls.notAfter <= now) out.push({ id: `expired-${h.host}`, kind: "cert-expired", severity: "fault", host: h.host });
      else if (days < CERT_WARN_DAYS) out.push({ id: `expiring-${h.host}`, kind: "cert-expiring", severity: "attention", host: h.host, days });
    }
  }
  for (const h of snap.hosts) {
    for (const p of h.dns?.problems ?? []) {
      if (p.severity === "warning") out.push({ id: `dns-${h.host}-${p.service}`, kind: "dns-record", severity: "attention", host: h.host, message: p.message, zone: p.zone });
    }
  }
  const callsOn = snap.hosts.some((h) => h.settings.calls.on);
  if (callsOn && snap.turn.builtIn && !snap.turn.running) out.push({ id: "relay", kind: "relay-down", severity: "fault" });
  if (update && hasUpdate(update)) out.push({ id: `update-${update.latest}-${update.latestBuild?.commit ?? ""}`, kind: "update", severity: "attention", latest: updateLabel(update) });
  return out.toSorted((a, b) => (a.severity === b.severity ? 0 : a.severity === "fault" ? -1 : 1));
}

export function devicesOnline(snap: Snapshot): number {
  let n = 0;
  for (const h of snap.hosts) for (const a of h.accounts) n += a.devices.length;
  return n;
}
