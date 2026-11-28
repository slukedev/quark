import type { OmemoDevice } from "./types";

const HEX = /^[0-9a-f]{64}$/;
const SEPARATORS = /[\s:]/g;

/** The fingerprint as chat apps show it: 8 groups of 8 hex characters. Anything that isn't a whole fingerprint gives null. */
export function fingerprintGroups(fp: string | null | undefined): string[] | null {
  if (!fp) return null;
  const hex = fp.replace(SEPARATORS, "").toLowerCase();
  if (!HEX.test(hex)) return null;
  return hex.match(/.{8}/g);
}

export function formatFingerprint(fp: string | null | undefined): string | null {
  return fingerprintGroups(fp)?.join(" ") ?? null;
}

export function deviceLabel(d: Pick<OmemoDevice, "label">): string | null {
  const label = d.label?.trim();
  return label ? label : null;
}

/** Ms since the epoch, or null for a missing or unreadable time. */
export function updatedAt(d: Pick<OmemoDevice, "updated">): number | null {
  if (!d.updated) return null;
  const t = Date.parse(d.updated);
  return Number.isFinite(t) ? t : null;
}

export function hasKeys(d: Pick<OmemoDevice, "fingerprint">): boolean {
  return fingerprintGroups(d.fingerprint) !== null;
}

export function legacyOnly(d: Pick<OmemoDevice, "versions">): boolean {
  return d.versions.length > 0 && d.versions.every((v) => v === "legacy");
}

/** Devices without keys first, since those are the ones to clean up; otherwise the server's newest-first order. */
export function byAttention<T extends Pick<OmemoDevice, "fingerprint">>(list: readonly T[]): T[] {
  return list.toSorted((a, b) => Number(hasKeys(a)) - Number(hasKeys(b)));
}
