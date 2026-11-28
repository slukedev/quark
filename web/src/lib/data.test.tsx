import { act, render, waitFor } from "@testing-library/react";
import { useEffect } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { saveSettings, useSnapshot } from "./data";
import type { Settings, Snapshot } from "./types";

const base: Settings = { signUp: "invite", history: "3m", groups: { on: true, host: "rooms.a", whoCreates: "everyone" }, files: { on: true, host: "up.a", maxMb: 100, keepDays: 30 }, push: true, federation: true, web: true, calls: { on: true, host: "turn.a" }, welcome: null, contact: null };

function makeServer() {
  let settings = structuredClone(base);
  const sets: Settings[] = [];
  const gates: (() => void)[] = [];
  let failNext = false;
  const snapshot = (): Snapshot => ({
    server: "quark",
    version: "1",
    startedAt: 1,
    configFile: "",
    certDir: "",
    turn: { builtIn: true, port: 1, relayMin: 1, relayMax: 2, running: true },
    stats: { c2s: 0, s2sIn: 0, s2sOut: 0, stanzasIn: 0, stanzasOut: 0 },
    hosts: [{ host: "a", settings: structuredClone(settings), admins: [], accounts: [], invites: [], rooms: [], groupsHost: null, filesHost: null, modules: [], requireEncryption: true, tls: null }],
  });
  const fetch = vi.fn(async (_url: string, init: RequestInit) => {
    const { cmd, args } = JSON.parse(init.body as string);
    if (cmd === "snapshot") return Response.json({ ok: true, value: snapshot() });
    if (cmd === "settings.set") {
      sets.push(args.settings);
      await new Promise<void>((r) => gates.push(r));
      if (failNext) {
        failNext = false;
        return Response.json({ ok: false, code: "invalid", error: "Nope." });
      }
      settings = args.settings;
      return Response.json({ ok: true, value: { applied: true, notes: [] } });
    }
    throw new Error(cmd);
  });
  return { fetch, sets, release: () => gates.shift()?.(), failOnce: () => (failNext = true), get settings() { return settings; } };
}

const seen: { current: Snapshot | undefined } = { current: undefined };
function Probe() {
  const data = useSnapshot().data;
  useEffect(() => {
    seen.current = data;
  }, [data]);
  return null;
}

afterEach(() => vi.unstubAllGlobals());

describe("live settings", () => {
  it("shows changes at once, sends them in order with both applied, and rolls back the last one on failure", async () => {
    const server = makeServer();
    vi.stubGlobal("fetch", server.fetch);
    render(<Probe />);
    await waitFor(() => expect(seen.current?.hosts[0]?.settings.push).toBe(true));

    let a!: Promise<unknown>;
    let b!: Promise<unknown>;
    act(() => {
      a = saveSettings("a", (s) => ({ ...s, push: false }));
      b = saveSettings("a", (s) => ({ ...s, federation: false }));
    });
    await waitFor(() => expect(seen.current?.hosts[0]?.settings).toMatchObject({ push: false, federation: false }));

    // Only one request is in flight; the second waits for the first.
    await waitFor(() => expect(server.sets).toHaveLength(1));
    expect(server.sets[0]).toMatchObject({ push: false, federation: false });
    await act(async () => {
      server.release();
      await a;
    });
    await waitFor(() => expect(server.sets).toHaveLength(2));
    server.failOnce();
    await act(async () => {
      server.release();
      await b.catch(() => {});
    });
    await expect(b).rejects.toThrow("Nope.");
    // The failed send carried the same values the first one already saved, so the server's truth is shown.
    await waitFor(() => expect(seen.current?.hosts[0]?.settings).toMatchObject({ push: false, federation: false }));
    expect(server.settings).toMatchObject({ push: false, federation: false });

    let c!: Promise<unknown>;
    act(() => {
      c = saveSettings("a", (s) => ({ ...s, signUp: "open" }));
    });
    await waitFor(() => expect(seen.current?.hosts[0]?.settings.signUp).toBe("open"));
    server.failOnce();
    await waitFor(() => expect(server.sets).toHaveLength(3));
    await act(async () => {
      server.release();
      await c.catch(() => {});
    });
    await waitFor(() => expect(seen.current?.hosts[0]?.settings.signUp).toBe("invite"));
  });
});
