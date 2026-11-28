import { afterEach, describe, expect, it, vi } from "vitest";
import { originsLine, parseServer, probe } from "./server-url";

afterEach(() => vi.unstubAllGlobals());

describe("server address", () => {
  it("accepts what people type and keeps only the origin", () => {
    expect(parseServer(" chat.example.com ", "https:")).toEqual({ ok: true, origin: "https://chat.example.com" });
    expect(parseServer("https://Chat.Example.com:8443/dashboard/", "https:")).toEqual({ ok: true, origin: "https://chat.example.com:8443" });
    expect(parseServer("http://localhost:5281", "http:")).toEqual({ ok: true, origin: "http://localhost:5281" });
  });

  it("refuses what a browser would block or can't be a server", () => {
    expect(parseServer("http://chat.example.com", "https:").ok).toBe(false);
    expect(parseServer("ftp://chat.example.com", "https:").ok).toBe(false);
    expect(parseServer("https://user:pw@chat.example.com", "https:").ok).toBe(false);
    expect(parseServer("chat", "https:").ok).toBe(false);
    expect(parseServer("", "https:").ok).toBe(false);
  });

  it("builds the config lines to copy, without duplicates", () => {
    expect(originsLine("https://q.vercel.app", ["https://q.vercel.app"])).toBe('[dashboard]\norigins = ["https://q.vercel.app"]');
  });
});

describe("probe", () => {
  const meta = { ok: true, value: { server: "quark", version: "0.2.4", hosts: ["chat.example.com"], dashboard: true } };
  it("reports a reachable Quark", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify(meta))));
    expect(await probe("https://chat.example.com")).toMatchObject({ kind: "ok", meta: { version: "0.2.4" } });
  });

  it("tells a refused origin from a server that's down", async () => {
    const blocked = vi.fn(async (_u: string, init?: RequestInit) => {
      if (init?.mode === "no-cors") return new Response(null, { status: 200 });
      throw new TypeError("Failed to fetch");
    });
    vi.stubGlobal("fetch", blocked);
    expect(await probe("https://chat.example.com")).toEqual({ kind: "blocked" });
    vi.stubGlobal("fetch", vi.fn(async () => Promise.reject(new TypeError("Failed to fetch"))));
    expect(await probe("https://chat.example.com")).toEqual({ kind: "unreachable" });
  });

  it("recognises another kind of server and a dashboard that's off", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("<html></html>", { status: 200 })));
    expect(await probe("https://example.com")).toEqual({ kind: "not_quark" });
    vi.stubGlobal("fetch", vi.fn(async () => new Response("", { status: 404 })));
    expect(await probe("https://example.com")).toEqual({ kind: "off" });
    vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ ok: true, value: { ...meta.value, dashboard: false } }))));
    expect(await probe("https://example.com")).toEqual({ kind: "off" });
  });
});
