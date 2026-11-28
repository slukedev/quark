import { describe, expect, it } from "vitest";
import { TrafficHistory } from "./traffic";
import type { Snapshot } from "./types";

const T0 = Date.UTC(2026, 0, 31, 23, 58);
function snap(total: number, startedAt = 1, c2s = 3): Snapshot {
  return { server: "quark", version: "1", startedAt, configFile: "", certDir: "", hosts: [], turn: { builtIn: true, port: 1, relayMin: 1, relayMax: 2, running: true }, stats: { c2s, s2sIn: 1, s2sOut: 2, stanzasIn: total / 2, stanzasOut: total / 2 } };
}

describe("traffic history", () => {
  it("works out per-second rates from running counters", () => {
    const h = new TrafficHistory();
    h.add(snap(1000), T0);
    h.add(snap(1050), T0 + 5000);
    h.add(snap(1150), T0 + 10_000);
    expect(h.list().map((s) => s.rate)).toEqual([null, 10, 20]);
    expect(h.latestRate()).toBe(20);
    expect(h.peak()).toBe(20);
  });

  it("breaks the line after a hidden-tab pause and after a restart", () => {
    const h = new TrafficHistory();
    h.add(snap(1000), T0);
    h.add(snap(1100), T0 + 60_000);
    h.add(snap(1200), T0 + 65_000);
    h.add(snap(50, 2), T0 + 70_000);
    h.add(snap(150, 2), T0 + 75_000);
    expect(h.list().map((s) => s.rate)).toEqual([null, null, 20, null, 20]);
  });

  it("ignores duplicate polls and keeps only the last ten minutes", () => {
    const h = new TrafficHistory();
    expect(h.add(snap(0), T0)).toBe(true);
    expect(h.add(snap(0), T0 + 300)).toBe(false);
    for (let i = 1; i <= 200; i++) h.add(snap(i * 10), T0 + i * 5000);
    const list = h.list();
    expect(list.at(-1)!.at - list[0]!.at).toBeLessThanOrEqual(10 * 60_000);
    expect(list.length).toBe(121);
    expect(h.typicalRate()).toBe(2);
  });
});
