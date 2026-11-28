import { describe, expect, it } from "vitest";
import { hostedCsp, normalizeServer, resolveMode } from "./mode";

describe("build mode", () => {
  it("embeds by default and hosts on Vercel or with a server set", () => {
    expect(resolveMode({})).toEqual({ hosted: false, base: "/dashboard/", server: null });
    expect(resolveMode({ VERCEL: "1" })).toEqual({ hosted: true, base: "/", server: null });
    expect(resolveMode({ VITE_QUARK_URL: "chat.example.com/" })).toEqual({ hosted: true, base: "/", server: "https://chat.example.com" });
    expect(resolveMode({ VERCEL: "1", QUARK_DASHBOARD_MODE: "embedded" }).hosted).toBe(false);
  });

  it("fails the build on a bad server address", () => {
    expect(() => normalizeServer("ftp://x.example")).toThrow();
    expect(() => normalizeServer("https://u:p@x.example")).toThrow();
    expect(() => resolveMode({ QUARK_DASHBOARD_MODE: "both" })).toThrow();
    expect(() => resolveMode({ QUARK_DASHBOARD_MODE: "embedded", VITE_QUARK_URL: "x.example" })).toThrow();
  });

  it("limits connections to the configured server", () => {
    expect(hostedCsp("https://chat.example.com")).toContain("connect-src 'self' https://chat.example.com;");
    expect(hostedCsp(null)).toContain("connect-src 'self' https: http://localhost:* http://127.0.0.1:*;");
    expect(hostedCsp(null)).not.toContain("unsafe");
  });
});
