import type { ConfigCheck, DashSession, Invite, Me, Meta, Role, SessionUser, Settings, Snapshot, UpdateInfo } from "./types";

export type ErrorCode =
  | "unauthorized"
  | "forbidden"
  | "rate_limited"
  | "invalid"
  | "not_found"
  | "exists"
  | "not_enabled"
  | "config"
  | "internal"
  | "network"
  | "offline"
  | "timeout"
  | "bad_response"
  | "unavailable";

export class ApiError extends Error {
  readonly status: number;
  readonly code: ErrorCode | (string & {});
  /** Seconds, from Retry-After on a 429. */
  readonly retryAfter: number | null;
  constructor(status: number, code: string, message: string, retryAfter: number | null = null) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.retryAfter = retryAfter;
  }
}

export interface Transport {
  /** Absolute base for /dashboard/api, without a trailing slash. */
  base: string;
  /** Bearer token for a hosted dashboard; null in the embedded (cookie) mode. */
  token: string | null;
  hosted: boolean;
}

export interface Commands {
  status: [Record<string, never>, { server: "quark"; version: string; startedAt: number }];
  snapshot: [Record<string, never>, Snapshot];
  "settings.get": [{ host: string }, Settings];
  "settings.set": [{ host: string; settings: Settings }, { applied: true; notes: string[] }];
  "account.create": [{ host: string; user: string; password: string; role: Role }, true];
  "account.update": [{ host: string; user: string; password?: string; role?: Role; enabled?: boolean; signOut?: true | string }, { closed: number }];
  "account.delete": [{ host: string; user: string }, true];
  "invite.create": [{ host: string; username: string | null; role: Role; days: number; reusable: boolean; reset?: boolean }, Invite];
  "invite.revoke": [{ host: string; token: string }, true];
  "room.create": [{ service: string; room: string; name: string; description: string; public: boolean; membersOnly: boolean; owner: string | null }, { jid: string }];
  "room.destroy": [{ jid: string; reason: string | null }, true];
  "config.get": [Record<string, never>, { file: string; text: string }];
  "config.check": [{ text: string }, ConfigCheck];
  "config.set": [{ text: string }, { ok: true }];
  "turn.set": [{ secret: string | null; host: string | null; port: number | null }, true];
  "update.check": [Record<string, never>, UpdateInfo];
  "update.install": [Record<string, never>, { started: true }];
  "me.get": [Record<string, never>, Me];
  "me.password": [{ current: string; next: string }, Record<string, never>];
  "me.signout": [{ resource: string }, Record<string, never>];
  "me.sessions": [Record<string, never>, DashSession[]];
  "me.sessions.revoke": [{ id: string }, Record<string, never>];
  "me.invite": [Record<string, never>, Invite];
}

export type Cmd = keyof Commands;

const TIMEOUT_MS = 15_000;

type Listener = (e: ApiError) => void;
const unauthorized = new Set<Listener>();

/** Fires for a 401 on any authenticated request, so the app can end the session in one place. */
export function onUnauthorized(fn: Listener): () => void {
  unauthorized.add(fn);
  return () => unauthorized.delete(fn);
}

function parseRetryAfter(v: string | null): number | null {
  if (!v) return null;
  const n = Number(v);
  if (Number.isFinite(n) && n >= 0) return Math.ceil(n);
  const at = Date.parse(v);
  return Number.isFinite(at) ? Math.max(0, Math.ceil((at - Date.now()) / 1000)) : null;
}

export async function request<T>(t: Transport, method: "GET" | "POST" | "DELETE", path: string, body?: unknown, opts: { signal?: AbortSignal; auth?: boolean } = {}): Promise<T> {
  const headers: Record<string, string> = { accept: "application/json" };
  if (body !== undefined) headers["content-type"] = "application/json";
  // Every request carries it: it forces a CORS preflight, which is the server's CSRF guard (sign-in included).
  headers["x-quark-dashboard"] = "1";
  if (t.token) headers.authorization = `Bearer ${t.token}`;
  const timeout = AbortSignal.timeout(TIMEOUT_MS);
  const signal = opts.signal ? AbortSignal.any([opts.signal, timeout]) : timeout;

  let res: Response;
  try {
    res = await fetch(`${t.base}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      credentials: t.hosted ? "omit" : "same-origin",
      cache: "no-store",
      redirect: "error",
      referrerPolicy: "no-referrer",
      signal,
    });
  } catch (e) {
    if (opts.signal?.aborted) throw e;
    if (timeout.aborted) throw new ApiError(0, "timeout", "Quark took too long to answer. Try again.");
    const offline = typeof navigator !== "undefined" && navigator.onLine === false;
    throw offline ? new ApiError(0, "offline", "You're offline.") : new ApiError(0, "network", "Couldn't reach Quark.");
  }

  let json: unknown;
  try {
    json = await res.json();
  } catch {
    json = null;
  }
  const env = json as { ok?: boolean; value?: unknown; code?: string; error?: string } | null;
  if (res.ok && env && env.ok === true) return env.value as T;

  const retryAfter = parseRetryAfter(res.headers.get("retry-after"));
  const err = env && env.ok === false && typeof env.error === "string"
    ? new ApiError(res.status, env.code ?? codeForStatus(res.status), env.error, retryAfter)
    : new ApiError(res.status, codeForStatus(res.status), fallbackMessage(res.status), retryAfter);
  if (err.status === 401 && opts.auth !== false) for (const fn of unauthorized) fn(err);
  throw err;
}

function codeForStatus(status: number): ErrorCode {
  if (status === 401) return "unauthorized";
  if (status === 403) return "forbidden";
  if (status === 429) return "rate_limited";
  if (status === 404) return "not_found";
  if (status >= 500) return "internal";
  return status >= 400 ? "invalid" : "bad_response";
}

function fallbackMessage(status: number): string {
  if (status === 401) return "Your session ended. Sign in again.";
  if (status === 403) return "Only admins can do that.";
  if (status === 429) return "Too many tries.";
  if (status === 502 || status === 503 || status === 504) return "Quark isn't answering right now. Try again in a moment.";
  if (status >= 500) return "Something went wrong inside Quark. Try again.";
  return "That didn't work. Try again.";
}

export function call<K extends Cmd>(t: Transport, cmd: K, args: Commands[K][0], signal?: AbortSignal): Promise<Commands[K][1]> {
  return request<Commands[K][1]>(t, "POST", "/call", { cmd, args }, signal ? { signal } : {});
}

export interface SignInResult {
  token: string;
  expires: number;
  user: { jid: string; host: string; role: Role };
}

export const auth = {
  meta: (t: Transport, signal?: AbortSignal) => request<Meta>(t, "GET", "/meta", undefined, { auth: false, ...(signal ? { signal } : {}) }),
  signIn: (t: Transport, jid: string, password: string) => request<SignInResult>(t, "POST", "/session", { jid, password }, { auth: false }),
  current: (t: Transport) => request<SessionUser>(t, "GET", "/session", undefined, { auth: false }),
  signOut: (t: Transport) => request<Record<string, never>>(t, "DELETE", "/session", undefined, { auth: false }),
};
