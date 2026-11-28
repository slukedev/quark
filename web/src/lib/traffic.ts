import type { Snapshot } from "./types";

export interface Sample {
  at: number;
  /** Stanzas per second, both directions, since the previous sample; null marks a gap or a restart. */
  rate: number | null;
  c2s: number;
  s2s: number;
}

const WINDOW_MS = 10 * 60_000;
const GAP_MS = 20_000;

/**
 * Keeps the last ten minutes of traffic, worked out from the snapshot's running counters. A hidden tab stops polling,
 * so a long pause becomes a gap rather than a straight line drawn across it; counters going backwards mean Quark
 * restarted and also break the line.
 */
export class TrafficHistory {
  private samples: Sample[] = [];
  private last: { at: number; total: number; startedAt: number } | null = null;
  private version = 0;

  add(snap: Snapshot, at: number): boolean {
    const total = snap.stats.stanzasIn + snap.stats.stanzasOut;
    const prev = this.last;
    if (prev && at - prev.at < 1000) return false;
    let r: number | null = null;
    if (prev && prev.startedAt === snap.startedAt && total >= prev.total && at - prev.at <= GAP_MS) {
      r = (total - prev.total) / ((at - prev.at) / 1000);
    }
    this.last = { at, total, startedAt: snap.startedAt };
    this.samples.push({ at, rate: r, c2s: snap.stats.c2s, s2s: snap.stats.s2sIn + snap.stats.s2sOut });
    const cutoff = at - WINDOW_MS;
    let drop = 0;
    while (drop < this.samples.length && this.samples[drop]!.at < cutoff) drop++;
    if (drop) this.samples.splice(0, drop);
    this.version++;
    return true;
  }

  list(): readonly Sample[] {
    return this.samples;
  }

  get rev(): number {
    return this.version;
  }

  latestRate(): number | null {
    for (let i = this.samples.length - 1; i >= 0; i--) {
      const r = this.samples[i]!.rate;
      if (r !== null) return r;
    }
    return null;
  }

  /** The median of the window, for the "usually" context line. */
  typicalRate(): number | null {
    const rates = this.samples.map((s) => s.rate).filter((r): r is number => r !== null).toSorted((a, b) => a - b);
    if (rates.length < 6) return null;
    return rates[Math.floor(rates.length / 2)]!;
  }

  peak(): number {
    let max = 0;
    for (const s of this.samples) if (s.rate !== null && s.rate > max) max = s.rate;
    return max;
  }
}

export const WINDOW = WINDOW_MS;
