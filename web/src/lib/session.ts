import { useSyncExternalStore } from "react";
import { ApiError, auth, onUnauthorized, type Transport } from "./api";
import { KEYS, local, tab } from "./storage";
import type { SessionUser } from "./types";

export const HOSTED: boolean = __QUARK_HOSTED__;
export const FIXED_SERVER: string | null = __QUARK_SERVER__;

export type SessionState =
  | { status: "loading" }
  | { status: "out"; reason: "expired" | "signed-out" | null }
  | { status: "in"; user: SessionUser };

export function server(): string | null {
  return HOSTED ? (FIXED_SERVER ?? local.get(KEYS.server)) : null;
}

export function setServer(origin: string | null) {
  if (!FIXED_SERVER) local.set(KEYS.server, origin);
}

export function transport(): Transport {
  if (!HOSTED) return { base: `${import.meta.env.BASE_URL}api`, token: null, hosted: false };
  return { base: `${server() ?? ""}/dashboard/api`, token: tab.get(KEYS.token), hosted: true };
}

let state: SessionState = { status: "loading" };
const listeners = new Set<() => void>();
let expiryTimer: ReturnType<typeof setTimeout> | undefined;
const channel = typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel("quark-dashboard");

function set(next: SessionState) {
  state = next;
  clearTimeout(expiryTimer);
  if (next.status === "in") {
    // setTimeout caps at about 24.8 days; sessions are capped at 7.
    const wait = Math.min(Math.max(next.user.expires - Date.now() + 1000, 1000), 2 ** 31 - 1);
    expiryTimer = setTimeout(() => void refresh(), wait);
  }
  for (const fn of listeners) fn();
}

function subscribe(fn: () => void) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

export function getSession(): SessionState {
  return state;
}

export function useSession(): SessionState {
  return useSyncExternalStore(subscribe, getSession, getSession);
}

/** Checks the session with the server. A network failure keeps the current state; only a 401 ends it. */
export async function refresh(): Promise<void> {
  const t = transport();
  if (HOSTED && (!t.token || !server())) return set({ status: "out", reason: state.status === "in" ? "expired" : null });
  try {
    const user = await auth.current(t);
    set({ status: "in", user });
  } catch (e) {
    if (e instanceof ApiError && e.status === 401) {
      tab.set(KEYS.token, null);
      set({ status: "out", reason: state.status === "in" ? "expired" : null });
    } else if (state.status === "loading") {
      set({ status: "out", reason: null });
      throw e;
    }
  }
}

export async function signIn(jid: string, password: string): Promise<SessionUser> {
  const r = await auth.signIn(transport(), jid, password);
  if (HOSTED) tab.set(KEYS.token, r.token);
  const user: SessionUser = { ...r.user, expires: r.expires };
  set({ status: "in", user });
  channel?.postMessage({ type: "signed-in" });
  return user;
}

export async function signOut(): Promise<void> {
  const t = transport();
  tab.set(KEYS.token, null);
  set({ status: "out", reason: "signed-out" });
  channel?.postMessage({ type: "signed-out" });
  try {
    await auth.signOut(t);
  } catch {
    /* the token is already forgotten here; the server drops it when it expires */
  }
}

function expire() {
  if (state.status !== "in") return;
  tab.set(KEYS.token, null);
  set({ status: "out", reason: "expired" });
}

onUnauthorized(expire);

if (channel) {
  channel.onmessage = (e: MessageEvent<{ type: string }>) => {
    // Cookie sessions are shared by every tab; hosted tabs each hold their own token.
    if (HOSTED) return;
    if (e.data.type === "signed-out" && state.status === "in") set({ status: "out", reason: "signed-out" });
    if (e.data.type === "signed-in" && state.status !== "in") void refresh().catch(() => {});
  };
}
