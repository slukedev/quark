import { useSyncExternalStore } from "react";
import { ApiError, auth, onUnauthorized, type Transport } from "./api";
import type { SessionUser } from "./types";

export type SessionState =
  | { status: "loading" }
  | { status: "out"; reason: "expired" | "signed-out" | null }
  | { status: "in"; user: SessionUser };

export function transport(): Transport {
  return { base: `${import.meta.env.BASE_URL}api` };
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
  try {
    const user = await auth.current(transport());
    set({ status: "in", user });
  } catch (e) {
    if (e instanceof ApiError && e.status === 401) {
      set({ status: "out", reason: state.status === "in" ? "expired" : null });
    } else if (state.status === "loading") {
      set({ status: "out", reason: null });
      throw e;
    }
  }
}

export async function signIn(jid: string, password: string): Promise<SessionUser> {
  const r = await auth.signIn(transport(), jid, password);
  const user: SessionUser = { ...r.user, expires: r.expires };
  set({ status: "in", user });
  channel?.postMessage({ type: "signed-in" });
  return user;
}

export async function signOut(): Promise<void> {
  set({ status: "out", reason: "signed-out" });
  channel?.postMessage({ type: "signed-out" });
  try {
    await auth.signOut(transport());
  } catch {
    /* the server drops the session when it expires */
  }
}

function expire() {
  if (state.status === "in") set({ status: "out", reason: "expired" });
}

onUnauthorized(expire);

if (channel) {
  // The cookie is shared by every tab, so they sign in and out together.
  channel.onmessage = (e: MessageEvent<{ type: string }>) => {
    if (e.data.type === "signed-out" && state.status === "in") set({ status: "out", reason: "signed-out" });
    if (e.data.type === "signed-in" && state.status !== "in") void refresh().catch(() => {});
  };
}
