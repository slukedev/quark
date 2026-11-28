import type { BuildView, UpdateInfo, UpdateStatus } from "./types";

/**
 * Following one install from the dashboard: the server downloads, checks and swaps in the build while it still
 * answers, then restarts (nothing answers for a few seconds), then a new process answers. A new `startedAt` is
 * what says the restart happened; the build it reports says whether it landed on the target or went back.
 */
export type UpdaterPhase = "idle" | "starting" | "downloading" | "verifying" | "installing" | "restarting" | "done" | "failed";

export interface UpdaterState {
  phase: UpdaterPhase;
  received: number;
  total: number | null;
  target: BuildView | null;
  /** The process that started the install. */
  from: { startedAt: number; build: BuildView } | null;
  /** The build running after the restart. */
  landed: BuildView | null;
  error: string | null;
}

export type UpdaterEvent =
  | { type: "start"; startedAt: number; build: BuildView; target: BuildView | null }
  | { type: "refused"; message: string }
  | { type: "status"; status: UpdateStatus }
  | { type: "unreachable" }
  | { type: "timeout" }
  | { type: "reset" };

export const IDLE: UpdaterState = { phase: "idle", received: 0, total: null, target: null, from: null, landed: null, error: null };

const ACTIVE: UpdaterPhase[] = ["starting", "downloading", "verifying", "installing", "restarting"];

export function busy(s: UpdaterState): boolean {
  return ACTIVE.includes(s.phase);
}

export function sameBuild(a: BuildView | null | undefined, b: BuildView | null | undefined): boolean {
  if (!a || !b) return false;
  return a.version === b.version && (!b.commit || a.commit === b.commit);
}

export function short(commit: string | null | undefined): string | null {
  return commit ? commit.slice(0, 7) : null;
}

/** "0.3.1", or "edge 4f5e6a7" for an edge build. */
export function buildLabel(b: BuildView | null | undefined): string {
  if (!b) return "";
  return b.channel === "edge" && b.commit ? `edge ${short(b.commit)}` : b.version;
}

export function reduce(s: UpdaterState, e: UpdaterEvent): UpdaterState {
  switch (e.type) {
    case "reset":
      return IDLE;
    case "start":
      return { ...IDLE, phase: "starting", target: e.target, from: { startedAt: e.startedAt, build: e.build } };
    case "refused":
      return { ...s, phase: "failed", error: e.message };
    case "timeout":
      return busy(s) ? { ...s, phase: "failed", error: "Quark hasn't come back after three minutes. Check its log; the build before is kept." } : s;
    case "unreachable":
      // The old process is gone: that is the restart, not a failure.
      return busy(s) && s.phase !== "starting" ? { ...s, phase: "restarting" } : s;
    case "status": {
      if (!busy(s) || !s.from) return s;
      const st = e.status;
      if (st.startedAt !== s.from.startedAt) {
        if (s.target ? sameBuild(st.build, s.target) : st.build.version !== s.from.build.version || st.build.commit !== s.from.build.commit) {
          return { ...s, phase: "done", landed: st.build };
        }
        return { ...s, phase: "failed", landed: st.build, error: `The new build didn't start, so Quark went back to ${buildLabel(st.build)}.` };
      }
      switch (st.phase) {
        case "failed":
          return { ...s, phase: "failed", error: st.error ?? "The update failed. Nothing was changed." };
        case "checking":
          return { ...s, phase: "starting" };
        case "downloading":
        case "verifying":
        case "installing":
        case "restarting":
          return { ...s, phase: st.phase, received: st.received, total: st.total, target: st.target ?? s.target };
        default:
          return s;
      }
    }
  }
}

/** Download progress from 0 to 1, or null when the size isn't known. */
export function fraction(s: UpdaterState): number | null {
  if (s.phase !== "downloading") return ["verifying", "installing", "restarting", "done"].includes(s.phase) ? 1 : null;
  if (!s.total) return null;
  return Math.min(1, s.received / s.total);
}

/** The newer build as a person reads it: "0.3.1", or "edge 4f5e6a7". */
export function updateLabel(info: UpdateInfo): string {
  return info.latestBuild ? buildLabel(info.latestBuild) : (info.latest ?? "");
}

/** Whether the update check says a newer build is out. */
export function hasUpdate(info: UpdateInfo | null | undefined): boolean {
  if (!info?.latest) return false;
  if (info.latest !== info.current) return true;
  return !!info.latestBuild?.commit && info.latestBuild.commit !== (info.build?.commit ?? null);
}

/** How long to wait before asking again: quick while it answers, backing off while it restarts. */
export function nextPoll(s: UpdaterState, misses: number): number {
  if (s.phase !== "restarting") return 600;
  return Math.min(3000, Math.round(500 * 1.5 ** misses));
}
