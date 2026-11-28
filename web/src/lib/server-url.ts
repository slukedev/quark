import { ApiError, auth } from "./api";
import type { Meta } from "./types";

export type ParsedServer = { ok: true; origin: string } | { ok: false; error: string };

/** Turns what someone typed ("chat.example.com", "https://chat.example.com/dashboard") into an origin. */
export function parseServer(input: string, pageProtocol: string): ParsedServer {
  const raw = input.trim();
  if (!raw) return { ok: false, error: "Enter your server's address." };
  let url: URL;
  try {
    url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(raw) ? raw : `https://${raw}`);
  } catch {
    return { ok: false, error: "That doesn't look like an address. Try chat.example.com." };
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") return { ok: false, error: "Use an https address." };
  if (url.username || url.password) return { ok: false, error: "Leave the name and password out of the address." };
  if (!url.hostname.includes(".") && url.hostname !== "localhost" && !url.hostname.startsWith("[")) return { ok: false, error: "That doesn't look like an address. Try chat.example.com." };
  if (url.protocol === "http:" && pageProtocol === "https:") return { ok: false, error: "Use an https address. Browsers block plain http from here." };
  return { ok: true, origin: url.origin };
}

export type Probe =
  | { kind: "ok"; meta: Meta }
  | { kind: "blocked" }
  | { kind: "unreachable" }
  | { kind: "not_quark" }
  | { kind: "off" };

/**
 * A browser can't tell "server down" from "server refused this origin" through a failed CORS request, so a refused
 * request is retried as an opaque no-cors GET: if that one completes, the server is up and only the origin is missing.
 */
export async function probe(origin: string, signal?: AbortSignal): Promise<Probe> {
  const t = { base: `${origin}/dashboard/api`, token: null, hosted: true };
  try {
    const meta = await auth.meta(t, signal);
    if (!meta || meta.server !== "quark") return { kind: "not_quark" };
    return meta.dashboard ? { kind: "ok", meta } : { kind: "off" };
  } catch (e) {
    if (signal?.aborted) throw e;
    if (e instanceof ApiError && e.status === 404) return { kind: "off" };
    if (e instanceof ApiError && e.status > 0) return { kind: "not_quark" };
    try {
      await fetch(`${origin}/dashboard/api/meta`, { mode: "no-cors", credentials: "omit", cache: "no-store", referrerPolicy: "no-referrer", ...(signal ? { signal } : {}) });
      return { kind: "blocked" };
    } catch {
      return { kind: "unreachable" };
    }
  }
}

/** The quark.toml lines that let this site's origin talk to the server. */
export function originsLine(origin: string, existing: string[] = []): string {
  const all = [...new Set([...existing, origin])];
  return `[dashboard]\norigins = [${all.map((o) => JSON.stringify(o)).join(", ")}]`;
}
