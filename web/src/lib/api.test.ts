import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, call, onUnauthorized, request, type Transport } from "./api";

const embedded: Transport = { base: "/dashboard/api" };

function respond(status: number, body: unknown, headers: Record<string, string> = {}) {
  const text = typeof body === "string" ? body : JSON.stringify(body);
  return vi.fn(async () => new Response(text, { status, headers }));
}

afterEach(() => vi.unstubAllGlobals());

const nope = (): never => {
  throw new Error("expected a failure");
};
const asError = (e: unknown) => e as ApiError;

describe("request", () => {
  it("sends the CSRF header and the same-origin cookie on every request, and never an authorization header", async () => {
    const f = respond(200, { ok: true, value: 1 });
    vi.stubGlobal("fetch", f);
    await request(embedded, "GET", "/meta");
    await call(embedded, "status", {});
    for (const [url, init] of f.mock.calls as unknown as [string, RequestInit][]) {
      const headers = init.headers as Record<string, string>;
      expect(headers["x-quark-dashboard"]).toBe("1");
      expect(headers.authorization).toBeUndefined();
      expect(init.credentials).toBe("same-origin");
      expect(init.redirect).toBe("error");
      expect(url.startsWith("/dashboard/api/")).toBe(true);
    }
    const [, b] = f.mock.calls[1] as unknown as [string, RequestInit];
    expect(JSON.parse(b.body as string)).toEqual({ cmd: "status", args: {} });
  });

  it("turns a refusal inside a 200 envelope into an error with the server's sentence", async () => {
    vi.stubGlobal("fetch", respond(200, { ok: false, code: "exists", error: "There's already an account called sam@chat.example.com." }));
    const e = await call(embedded, "account.create", { host: "chat.example.com", user: "sam", password: "xxxxxxxx", role: "member" }).then(nope, asError);
    expect(e).toBeInstanceOf(ApiError);
    expect(e.code).toBe("exists");
    expect(e.message).toBe("There's already an account called sam@chat.example.com.");
  });

  it("reads Retry-After as seconds or as an HTTP date", async () => {
    vi.stubGlobal("fetch", respond(429, { ok: false, code: "rate_limited", error: "Too many tries." }, { "retry-after": "42" }));
    expect((await request(embedded, "POST", "/session", {}).then(nope, asError)).retryAfter).toBe(42);
    const at = new Date(Date.now() + 90_000).toUTCString();
    vi.stubGlobal("fetch", respond(429, "", { "retry-after": at }));
    const e = await request(embedded, "POST", "/session", {}).then(nope, asError);
    expect(e.code).toBe("rate_limited");
    expect(e.retryAfter).toBeGreaterThanOrEqual(88);
    expect(e.retryAfter).toBeLessThanOrEqual(90);
  });

  it("reports a 401 to the session once, except for sign-in requests that opt out", async () => {
    const seen = vi.fn();
    const off = onUnauthorized(seen);
    vi.stubGlobal("fetch", respond(401, { ok: false, code: "unauthorized", error: "Your session ended. Sign in again." }));
    await call(embedded, "snapshot", {}).catch(() => {});
    await request(embedded, "POST", "/session", {}, { auth: false }).catch(() => {});
    off();
    await call(embedded, "snapshot", {}).catch(() => {});
    expect(seen).toHaveBeenCalledTimes(1);
  });

  it("gives a plain message when a proxy answers with HTML", async () => {
    vi.stubGlobal("fetch", respond(502, "<html>Bad gateway</html>"));
    const e = await call(embedded, "snapshot", {}).then(nope, asError);
    expect(e.status).toBe(502);
    expect(e.code).toBe("internal");
    expect(e.message).toMatch(/isn't answering/);
  });

  it("tells offline apart from an unreachable server", async () => {
    vi.stubGlobal("fetch", vi.fn(async () => Promise.reject(new TypeError("Failed to fetch"))));
    const online = vi.spyOn(navigator, "onLine", "get");
    online.mockReturnValue(true);
    expect((await call(embedded, "snapshot", {}).then(nope, asError)).code).toBe("network");
    online.mockReturnValue(false);
    expect((await call(embedded, "snapshot", {}).then(nope, asError)).code).toBe("offline");
    online.mockRestore();
  });

  it("passes a caller's abort through instead of reporting a network error", async () => {
    vi.stubGlobal("fetch", vi.fn((_u: string, init: RequestInit) => new Promise((_r, reject) => init.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError"))))));
    const ctl = new AbortController();
    const p = call(embedded, "snapshot", {}, ctl.signal);
    ctl.abort();
    const e = await p.then(nope, asError);
    expect(e).not.toBeInstanceOf(ApiError);
    expect(e.name).toBe("AbortError");
  });
});
