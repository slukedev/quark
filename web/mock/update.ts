import type { BuildView, UpdateCommit, UpdateInfo, UpdateStatus } from "../src/lib/types.ts";

/**
 * The updater as `npm run dev` and e2e see it: what `update.check` and `update.status` answer, and an install that
 * plays out over a few seconds (download, check, swap, a restart during which nothing answers, then a new process).
 * Synthetic: versions, commits and timings are made up.
 */
export type UpdateScenario = "stable" | "edge" | "current" | "failing" | "rollback" | "container" | "readonly";

export interface UpdateWorld {
  scenario: UpdateScenario;
  mode: UpdateInfo["mode"];
  blocked: string | null;
  build: BuildView;
  stable: { version: string; notes: string; published: number } | null;
  edge: { build: BuildView; commits: UpdateCommit[]; total: number } | null;
  install: { t0: number; target: BuildView; failedAt: number | null } | null;
  startedAt: number;
}

const DAY = 86_400_000;
const REPO = "https://github.com/slukedev/quark";
const SIZE = 14_200_000;

/** When each step ends, from the moment the install starts. */
export const TIMELINE = { checking: 300, downloading: 2300, verifying: 2900, installing: 3200, down: 5200 };

const sha = (seed: string) => {
  let h = 2166136261;
  let out = "";
  while (out.length < 40) {
    for (const c of seed + out.length) h = Math.imul(h ^ c.charCodeAt(0), 16777619) >>> 0;
    out += h.toString(16).padStart(8, "0");
  }
  return out.slice(0, 40);
};

const TITLES = [
  "Group chats: joins answer before history loads",
  "Push: Siskin gets notifications again after a restart",
  "Dashboard: show when a certificate was issued",
  "Uploads: take chunked bodies from proxies",
  "OMEMO: keep bundles a device is about to use",
  "Streams: bound what one stanza can cost in memory",
];

function commits(n: number): UpdateCommit[] {
  return TITLES.slice(0, n).map((title, i) => {
    const c = sha(`c${i}`);
    return { sha: c, title, url: `${REPO}/commit/${c}` };
  });
}

export function createUpdate(scenario: UpdateScenario, now: number, startedAt: number): UpdateWorld {
  const edgeBuild = (seed: string, ago: number): BuildView => ({ version: "0.3.0", commit: sha(seed), time: now - ago, channel: "edge" });
  const onEdge = scenario === "edge";
  const w: UpdateWorld = {
    scenario,
    mode: scenario === "container" ? "container" : "volume",
    blocked: scenario === "container" ? "This container is updated with its image." : scenario === "readonly" ? "/var/lib/quark is read-only, so updates come with the image." : null,
    build: onEdge ? edgeBuild("running", 3 * DAY) : { version: "0.2.4", commit: sha("v0.2.4"), time: now - 40 * DAY, channel: "stable" },
    stable: scenario === "current" ? null : { version: "0.3.0", notes: "## What's new\n- Faster group chat joins.\n- Push works for Siskin after a restart.\n- The dashboard shows certificate dates.\n- Self-updates for the official image.", published: now - 2 * DAY },
    edge: scenario === "current" ? null : { build: edgeBuild("newest", 5 * 3600_000), commits: commits(6), total: 6 },
    install: null,
    startedAt,
  };
  return w;
}

function target(w: UpdateWorld, channel: "stable" | "edge"): BuildView | null {
  if (channel === "edge" && w.edge && w.edge.build.commit !== w.build.commit) return w.edge.build;
  if (w.stable && w.stable.version !== w.build.version && w.build.channel !== "edge") return { version: w.stable.version, commit: null, time: null, channel: "stable" };
  return null;
}

/** Moves an install along to `now`; true while the server is down for its restart. */
export function advance(w: UpdateWorld, now: number): boolean {
  const i = w.install;
  if (!i || i.failedAt) return false;
  const t = now - i.t0;
  if (t < TIMELINE.installing) return false;
  if (t < TIMELINE.down) return true;
  if (w.scenario !== "rollback") {
    w.build = i.target.commit ? i.target : { ...i.target, commit: sha(`v${i.target.version}`), time: now - 3 * DAY };
    if (w.build.channel === "edge") w.edge = { ...w.edge!, commits: [], total: 0 };
    else w.stable = null;
  }
  w.startedAt = i.t0 + TIMELINE.down;
  w.install = null;
  return false;
}

export function check(w: UpdateWorld, channel: "stable" | "edge", auto: UpdateInfo["auto"], now: number): UpdateInfo {
  const t = target(w, channel);
  const edge = t?.channel === "edge";
  return {
    current: w.build.version,
    build: w.build,
    channel,
    latest: t?.version ?? null,
    latestBuild: t,
    notes: t && !edge ? (w.stable?.notes ?? null) : null,
    url: t ? (edge ? `${REPO}/releases/tag/edge` : `${REPO}/releases/tag/v${t.version}`) : null,
    published: t && !edge ? (w.stable?.published ?? null) : (t?.time ?? null),
    commits: edge && w.build.commit ? (w.edge?.commits ?? null) : null,
    totalCommits: edge ? (w.edge?.total ?? null) : null,
    compareUrl: edge ? `${REPO}/compare/${w.build.commit}...${t?.commit}` : null,
    repoUrl: REPO,
    mode: w.mode,
    canInstall: !!t && !w.blocked,
    installBlocked: w.blocked,
    auto,
    checkedAt: now,
  };
}

export function start(w: UpdateWorld, channel: "stable" | "edge", now: number): string | null {
  if (w.blocked) return w.blocked;
  if (w.install && !w.install.failedAt) return "An update is already being installed.";
  const t = target(w, channel);
  if (!t) return "Quark is up to date.";
  w.install = { t0: now, target: t, failedAt: w.scenario === "failing" ? now + 1400 : null };
  return null;
}

export function status(w: UpdateWorld, now: number): UpdateStatus {
  const base = { startedAt: w.startedAt, build: w.build, received: 0, total: null, target: null, error: null };
  const i = w.install;
  if (!i) return { ...base, phase: "idle" };
  const t = now - i.t0;
  if (i.failedAt && now >= i.failedAt) return { ...base, phase: "failed", target: i.target, error: "The download doesn't match its checksum; nothing was changed." };
  if (t < TIMELINE.checking) return { ...base, phase: "checking", target: i.target };
  if (t < TIMELINE.downloading) {
    const f = (t - TIMELINE.checking) / (TIMELINE.downloading - TIMELINE.checking);
    return { ...base, phase: "downloading", target: i.target, received: Math.round(SIZE * f), total: SIZE };
  }
  if (t < TIMELINE.verifying) return { ...base, phase: "verifying", target: i.target, received: SIZE, total: SIZE };
  return { ...base, phase: "installing", target: i.target, received: SIZE, total: SIZE };
}
