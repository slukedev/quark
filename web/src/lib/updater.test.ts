import { describe, expect, it } from "vitest";
import * as mock from "../../mock/update";
import type { BuildView, UpdateStatus } from "./types";
import { busy, buildLabel, fraction, hasUpdate, IDLE, nextPoll, reduce, sameBuild, type UpdaterEvent, type UpdaterState } from "./updater";

const old: BuildView = { version: "0.3.0", commit: "a".repeat(40), time: 1, channel: "edge" };
const next: BuildView = { version: "0.3.0", commit: "b".repeat(40), time: 2, channel: "edge" };

const status = (over: Partial<UpdateStatus>): UpdateStatus => ({ phase: "idle", received: 0, total: null, target: null, error: null, startedAt: 100, build: old, ...over });

function run(events: UpdaterEvent[], from: UpdaterState = IDLE): UpdaterState {
  return events.reduce(reduce, from);
}

describe("the updater", () => {
  const started = run([{ type: "start", startedAt: 100, build: old, target: next }]);

  it("follows the download, the check and the restart, then lands on the new build", () => {
    let s = reduce(started, { type: "status", status: status({ phase: "downloading", received: 50, total: 200, target: next }) });
    expect([s.phase, fraction(s)]).toEqual(["downloading", 0.25]);
    s = reduce(s, { type: "status", status: status({ phase: "verifying" }) });
    expect(s.phase).toBe("verifying");
    s = reduce(s, { type: "unreachable" });
    expect(s.phase).toBe("restarting");
    expect(nextPoll(s, 0)).toBe(500);
    expect(nextPoll(s, 20)).toBe(3000);
    s = reduce(s, { type: "unreachable" });
    expect(s.error).toBeNull();
    s = reduce(s, { type: "status", status: status({ startedAt: 200, build: next }) });
    expect([s.phase, s.landed]).toEqual(["done", next]);
    expect(busy(s)).toBe(false);
  });

  it("says so when the new build didn't start and Quark went back", () => {
    const s = run([{ type: "unreachable" }, { type: "status", status: status({ phase: "installing" }) }, { type: "unreachable" }, { type: "status", status: status({ startedAt: 300, build: old }) }], started);
    expect(s.phase).toBe("failed");
    expect(s.error).toBe("The new build didn't start, so Quark went back to edge aaaaaaa.");
  });

  it("isn't thrown by a refused start, a failed download or a server that never comes back", () => {
    expect(reduce(started, { type: "refused", message: "Quark is up to date." })).toMatchObject({ phase: "failed", error: "Quark is up to date." });
    expect(reduce(started, { type: "status", status: status({ phase: "failed", error: "The download doesn't match its checksum; nothing was changed." }) }).error).toMatch(/checksum/);
    expect(reduce(started, { type: "unreachable" }).phase).toBe("starting");
    expect(reduce(reduce(started, { type: "status", status: status({ phase: "restarting" }) }), { type: "timeout" }).phase).toBe("failed");
    expect(reduce(IDLE, { type: "status", status: status({ startedAt: 999 }) })).toBe(IDLE);
  });

  it("names builds and tells a newer one from the same", () => {
    expect(buildLabel(next)).toBe("edge bbbbbbb");
    expect(buildLabel({ ...next, channel: "stable" })).toBe("0.3.0");
    expect(sameBuild(next, { ...next, time: 9 })).toBe(true);
    expect(sameBuild(old, next)).toBe(false);
    expect(sameBuild({ ...next, channel: "stable" }, { version: "0.3.0", commit: null, time: null, channel: "stable" })).toBe(true);
    const info = { current: "0.3.0", latest: "0.3.0", notes: null, url: null, published: null, mode: "volume" as const, canInstall: true, auto: "notify" as const, checkedAt: 0 };
    expect(hasUpdate({ ...info, build: old, latestBuild: next })).toBe(true);
    expect(hasUpdate({ ...info, build: old, latestBuild: old })).toBe(false);
    expect(hasUpdate({ ...info, latest: "0.3.1" })).toBe(true);
    expect(hasUpdate({ ...info, latest: null })).toBe(false);
  });
});

describe("the dev mock's updater", () => {
  it("plays an edge install through to a new process on the new build", () => {
    const w = mock.createUpdate("stable", 0, 0);
    const info = mock.check(w, "edge", "notify", 0);
    expect(info.latestBuild?.channel).toBe("edge");
    expect(info.commits).toHaveLength(6);
    expect(mock.start(w, "edge", 1000)).toBeNull();
    expect(mock.start(w, "edge", 1001)).toBe("An update is already being installed.");
    let s = reduce(IDLE, { type: "start", startedAt: 0, build: w.build, target: info.latestBuild ?? null });
    const phases = new Set<string>();
    for (let t = 1000; t < 1000 + mock.TIMELINE.down + 1000; t += 250) {
      s = mock.advance(w, t) ? reduce(s, { type: "unreachable" }) : reduce(s, { type: "status", status: mock.status(w, t) });
      phases.add(s.phase);
    }
    expect([...phases]).toEqual(["starting", "downloading", "verifying", "installing", "restarting", "done"]);
    expect(mock.check(w, "edge", "notify", 9000).latestBuild).toBeNull();
  });

  it("fails a tampered download, keeps blocked installs out and rolls back", () => {
    const failing = mock.createUpdate("failing", 0, 0);
    mock.start(failing, "stable", 0);
    expect(mock.status(failing, 2000)).toMatchObject({ phase: "failed" });
    expect(mock.start(mock.createUpdate("container", 0, 0), "stable", 0)).toBe("This container is updated with its image.");
    expect(mock.check(mock.createUpdate("current", 0, 0), "stable", "off", 0).latest).toBeNull();
    const rb = mock.createUpdate("rollback", 0, 0);
    mock.start(rb, "stable", 0);
    mock.advance(rb, mock.TIMELINE.down + 1);
    expect([rb.build.version, rb.startedAt]).toEqual(["0.2.4", mock.TIMELINE.down]);
  });
});
