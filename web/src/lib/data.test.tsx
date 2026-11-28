import { act, cleanup, render, waitFor } from "@testing-library/react";
import { useEffect } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { clearCache, refreshSnapshot, saveSettings, useOmemo, useSnapshot } from "./data";
import type { OmemoDevice, Settings, Snapshot } from "./types";

const base: Settings = { signUp: "invite", history: "3m", groups: { on: true, host: "rooms.a", whoCreates: "everyone" }, files: { on: true, host: "up.a", maxMb: 100, keepDays: 30 }, push: true, federation: true, web: true, calls: { on: true, host: "turn.a" }, welcome: null, contact: null };

function makeServer(initial: Settings = base, devices = 0) {
  let settings = structuredClone(initial);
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
    hosts: [
      {
        host: "a",
        settings: structuredClone(settings),
        admins: [],
        accounts: [],
        invites: [],
        rooms: [],
        groupsHost: null,
        filesHost: null,
        ...(settings.pushServer && { pushHost: settings.pushServer.on ? settings.pushServer.host : null, pushDevices: settings.pushServer.on ? devices : null }),
        modules: [],
        requireEncryption: true,
        tls: null,
      },
    ],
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
      settings = { pushServer: settings.pushServer, ...args.settings };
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
    expect(server.sets[0], "a server that never sent pushServer isn't sent one").not.toHaveProperty("pushServer");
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

describe("the push server", () => {
  it("shows its address at once, keeps the device count Quark last gave, sends the whole object and rolls back on failure", async () => {
    cleanup();
    await act(() => clearCache());
    const server = makeServer({ ...base, pushServer: { on: true, host: "push.a", federated: false } }, 3);
    vi.stubGlobal("fetch", server.fetch);
    render(<Probe />);
    await act(() => refreshSnapshot());
    const host = () => seen.current?.hosts[0];
    await waitFor(() => expect(host()).toMatchObject({ pushHost: "push.a", pushDevices: 3 }));

    let off!: Promise<unknown>;
    act(() => {
      off = saveSettings("a", (s) => ({ ...s, pushServer: { ...s.pushServer!, on: false } }));
    });
    await waitFor(() => expect(host()).toMatchObject({ pushHost: null, pushDevices: null }));
    await act(async () => {
      server.release();
      await off;
    });
    await waitFor(() => expect(server.sets).toHaveLength(1));
    expect(server.sets[0]!.pushServer).toEqual({ on: false, host: "push.a", federated: false });

    let on!: Promise<unknown>;
    act(() => {
      on = saveSettings("a", (s) => ({ ...s, pushServer: { ...s.pushServer!, on: true, federated: true } }));
    });
    await waitFor(() => expect(host()).toMatchObject({ pushHost: "push.a", pushDevices: null }));
    server.failOnce();
    await waitFor(() => expect(server.sets).toHaveLength(2));
    await act(async () => {
      server.release();
      await on.catch(() => {});
    });
    await expect(on).rejects.toThrow("Nope.");
    await waitFor(() => expect(host()).toMatchObject({ pushHost: null, pushDevices: null, settings: { pushServer: { on: false, federated: false } } }));
    cleanup();
  });
});

describe("passwords and sign-in", () => {
  it("sends the minimum length and the lockout whole, and rolls a refused change back to off", async () => {
    cleanup();
    await act(() => clearCache());
    const server = makeServer({ ...base, minPassword: { on: false, length: 8 }, lockout: { on: false, tries: 10, minutes: 5 } });
    vi.stubGlobal("fetch", server.fetch);
    render(<Probe />);
    await act(() => refreshSnapshot());
    const settings = () => seen.current?.hosts[0]?.settings;
    await waitFor(() => expect(settings()?.minPassword).toEqual({ on: false, length: 8 }));

    let on!: Promise<unknown>;
    act(() => {
      on = saveSettings("a", (s) => ({ ...s, minPassword: { ...s.minPassword!, on: true } }));
    });
    await waitFor(() => expect(settings()?.minPassword).toEqual({ on: true, length: 8 }));
    await act(async () => {
      server.release();
      await on;
    });
    expect(server.sets[0]).toMatchObject({ minPassword: { on: true, length: 8 }, lockout: { on: false, tries: 10, minutes: 5 } });

    let lock!: Promise<unknown>;
    act(() => {
      lock = saveSettings("a", (s) => ({ ...s, lockout: { ...s.lockout!, on: true, tries: 3 } }));
    });
    await waitFor(() => expect(settings()?.lockout).toEqual({ on: true, tries: 3, minutes: 5 }));
    server.failOnce();
    await waitFor(() => expect(server.sets).toHaveLength(2));
    await act(async () => {
      server.release();
      await lock.catch(() => {});
    });
    await expect(lock).rejects.toThrow("Nope.");
    await waitFor(() => expect(settings()?.lockout).toEqual({ on: false, tries: 10, minutes: 5 }));
    expect(settings()?.minPassword, "the earlier change stays").toEqual({ on: true, length: 8 });
    cleanup();
  });
});

describe("encryption keys", () => {
  const dev = (id: number): OmemoDevice => ({ id, label: null, versions: ["legacy"], fingerprint: "a".repeat(64), updated: "2026-11-01T00:00:00Z" });

  function keyServer() {
    let devices = [dev(1), dev(2), dev(3)];
    const gates: ((answer: "ok" | "fail" | "gone") => void)[] = [];
    const fetch = vi.fn(async (_url: string, init: RequestInit) => {
      const { cmd, args } = JSON.parse(init.body as string);
      expect(args.jid).toBe("sam@a");
      if (cmd === "account.omemo") return Response.json({ ok: true, value: { devices } });
      if (cmd === "account.omemo.remove") {
        const answer = await new Promise<"ok" | "fail" | "gone">((r) => gates.push(r));
        if (answer === "fail") return Response.json({ ok: false, code: "internal", error: "Quark couldn't do that right now. Try again." });
        devices = devices.filter((d) => d.id !== args.id);
        if (answer === "gone") return Response.json({ ok: false, code: "not_found", error: "That device isn't there any more." });
        return Response.json({ ok: true, value: { removed: true } });
      }
      throw new Error(cmd);
    });
    return { fetch, answer: (a: "ok" | "fail" | "gone") => gates.shift()?.(a), waiting: () => gates.length };
  }

  const seenKeys: { current: ReturnType<typeof useOmemo> | undefined } = { current: undefined };
  function Keys() {
    const keys = useOmemo("sam@a");
    useEffect(() => {
      seenKeys.current = keys;
    });
    return null;
  }
  const hook = { remove: (id: number) => seenKeys.current!.remove(id) };
  const ids = () => seenKeys.current?.devices?.map((d) => d.id);

  it("hides a device at once, keeps it gone when the server agrees or already lost it, and brings it back when it refuses", async () => {
    const server = keyServer();
    vi.stubGlobal("fetch", server.fetch);
    render(<Keys />);
    await waitFor(() => expect(ids()).toEqual([1, 2, 3]));

    let first!: Promise<void>;
    let second!: Promise<void>;
    act(() => {
      first = hook.remove(2);
      second = hook.remove(3);
    });
    expect(ids()).toEqual([1]);
    await waitFor(() => expect(server.waiting()).toBe(2));

    await act(async () => {
      server.answer("fail");
      await first.catch(() => {});
    });
    await expect(first).rejects.toThrow("Try again.");
    expect(ids()).toEqual([1, 2]);

    await act(async () => {
      server.answer("gone");
      await second;
    });
    await waitFor(() => expect(ids()).toEqual([1, 2]));

    let third!: Promise<void>;
    act(() => {
      third = hook.remove(1);
    });
    expect(ids()).toEqual([2]);
    await waitFor(() => expect(server.waiting()).toBe(1));
    await act(async () => {
      server.answer("ok");
      await third;
    });
    await waitFor(() => expect(ids()).toEqual([2]));
  });
});
