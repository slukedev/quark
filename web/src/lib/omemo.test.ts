import { describe, expect, it } from "vitest";
import { byAttention, deviceLabel, fingerprintGroups, formatFingerprint, legacyOnly, updatedAt } from "./omemo";

const FP = "05f3a2c1d4e5b6a7980123456789abcdeffedcba9876543210a1b2c3d4e5f607";

describe("fingerprints", () => {
  it("splits 64 hex characters into the 8 groups of 8 chat apps show", () => {
    expect(fingerprintGroups(FP)).toEqual(["05f3a2c1", "d4e5b6a7", "98012345", "6789abcd", "effedcba", "98765432", "10a1b2c3", "d4e5f607"]);
    expect(formatFingerprint(FP)).toBe("05f3a2c1 d4e5b6a7 98012345 6789abcd effedcba 98765432 10a1b2c3 d4e5f607");
  });

  it("reads the same fingerprint written in capitals, with colons or already grouped", () => {
    const grouped = formatFingerprint(FP);
    expect(formatFingerprint(FP.toUpperCase())).toBe(grouped);
    expect(formatFingerprint(FP.match(/../g)!.join(":"))).toBe(grouped);
    expect(formatFingerprint(grouped)).toBe(grouped);
  });

  it("refuses anything that isn't exactly one whole fingerprint rather than showing part of one", () => {
    for (const bad of [null, undefined, "", FP.slice(1), `${FP}0`, `${FP.slice(0, 63)}g`, `0x${FP.slice(2)}`, `${FP.slice(0, 32)}\u200b${FP.slice(32)}`]) {
      expect(fingerprintGroups(bad)).toBeNull();
      expect(formatFingerprint(bad)).toBeNull();
    }
  });
});

describe("devices", () => {
  it("names a device by its label only when it has one", () => {
    expect(deviceLabel({ label: "  Pixel 8 " })).toBe("Pixel 8");
    expect(deviceLabel({ label: "   " })).toBeNull();
    expect(deviceLabel({ label: null })).toBeNull();
  });

  it("reads RFC 3339 times with offsets and ignores unreadable ones", () => {
    expect(updatedAt({ updated: "2026-11-28T09:00:00+01:00" })).toBe(Date.UTC(2026, 10, 28, 8));
    expect(updatedAt({ updated: "yesterday-ish" })).toBeNull();
    expect(updatedAt({ updated: null })).toBeNull();
  });

  it("calls a device legacy-only only when every version it has is the old one", () => {
    expect(legacyOnly({ versions: ["legacy"] })).toBe(true);
    expect(legacyOnly({ versions: ["legacy", "v2"] })).toBe(false);
    expect(legacyOnly({ versions: ["v2"] })).toBe(false);
    expect(legacyOnly({ versions: [] })).toBe(false);
  });

  it("puts devices without keys first and otherwise keeps the server's order", () => {
    const list = [
      { id: 1, fingerprint: FP },
      { id: 2, fingerprint: null },
      { id: 3, fingerprint: FP },
      { id: 4, fingerprint: "broken" },
    ];
    expect(byAttention(list).map((d) => d.id)).toEqual([2, 4, 1, 3]);
    expect(list.map((d) => d.id)).toEqual([1, 2, 3, 4]);
  });
});
