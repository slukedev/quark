import { useCallback, useMemo, useState, useSyncExternalStore } from "react";
import useSWR, { mutate as globalMutate, type SWRConfiguration } from "swr";
import { ApiError, call, type Cmd, type Commands } from "./api";
import { transport } from "./session";
import { KEYS, local } from "./storage";
import { TrafficHistory } from "./traffic";
import type { HostSnapshot, OmemoDevice, Settings, Snapshot } from "./types";

export const POLL_MS = 5000;

const fetcher = <K extends Cmd>([cmd, args]: readonly [K, Commands[K][0]]) => call(transport(), cmd, args);

export const swrConfig: SWRConfiguration = {
  revalidateOnFocus: true,
  refreshWhenHidden: false,
  refreshWhenOffline: false,
  dedupingInterval: 2000,
  shouldRetryOnError: true,
  onErrorRetry(err, _key, _config, revalidate, { retryCount }) {
    // Only failures that can pass by themselves are worth retrying: the network, a timeout, a restarting server.
    if (err instanceof ApiError && !(err.status === 0 || err.status >= 500 || err.code === "internal" || err.code === "unavailable")) return;
    if (retryCount >= 4) return;
    setTimeout(() => void revalidate({ retryCount }), Math.min(30_000, 1000 * 2 ** retryCount));
  },
};

export function useCmd<K extends Cmd>(cmd: K | null, args: Commands[K][0], config?: SWRConfiguration<Commands[K][1], ApiError>) {
  return useSWR<Commands[K][1], ApiError>(cmd ? ([cmd, args] as const) : null, fetcher as never, config);
}

export const SNAPSHOT_KEY = ["snapshot", {}] as const;
export const traffic = new TrafficHistory();
const trafficListeners = new Set<() => void>();

/** The snapshot as the screen shows it, optimistic changes included, readable outside React. */
let latest: Snapshot | undefined;

function recordTraffic(snap: Snapshot) {
  latest = snap;
  if (traffic.add(snap, Date.now())) for (const fn of trafficListeners) fn();
}

export function useTraffic(): number {
  return useSyncExternalStore(
    (fn) => {
      trafficListeners.add(fn);
      return () => trafficListeners.delete(fn);
    },
    () => traffic.rev,
  );
}

/** Settings changes still on their way to the server stay on screen even if a poll lands first. */
const overlay = new Map<string, Settings>();

async function fetchSnapshot(): Promise<Snapshot> {
  let s = await call(transport(), "snapshot", {});
  for (const [host, settings] of overlay) s = withSettings(s, host, settings);
  return s;
}

export function useSnapshot(enabled = true) {
  return useSWR<Snapshot, ApiError>(enabled ? SNAPSHOT_KEY : null, fetchSnapshot, {
    refreshInterval: POLL_MS,
    keepPreviousData: true,
    onSuccess: recordTraffic,
  });
}

export function refreshSnapshot() {
  return globalMutate(SNAPSHOT_KEY);
}

export function clearCache() {
  latest = undefined;
  return globalMutate(() => true, undefined, { revalidate: false });
}

const hostListeners = new Set<() => void>();
export function useHostName(): [string | null, (h: string) => void] {
  const value = useSyncExternalStore(
    (fn) => {
      hostListeners.add(fn);
      return () => hostListeners.delete(fn);
    },
    () => local.get(KEYS.host),
  );
  const set = useCallback((h: string) => {
    local.set(KEYS.host, h);
    for (const fn of hostListeners) fn();
  }, []);
  return [value, set];
}

/** The host the admin is looking at: the remembered one if this server still serves it, else the first. */
export function pickHost(snap: Snapshot | undefined, remembered: string | null): HostSnapshot | null {
  if (!snap || !snap.hosts.length) return null;
  return snap.hosts.find((h) => h.host === remembered) ?? snap.hosts[0]!;
}

export function useHost() {
  const snap = useSnapshot();
  const [name, setName] = useHostName();
  return { ...snap, host: pickHost(snap.data, name), setHost: setName };
}

function withHostSettings(h: HostSnapshot, settings: Settings): HostSnapshot {
  const next = { ...h, settings, groupsHost: settings.groups.on ? settings.groups.host : null, filesHost: settings.files.on ? settings.files.host : null };
  const push = settings.pushServer;
  if (!push) return next;
  return { ...next, pushHost: push.on ? push.host : null, pushDevices: push.on ? (h.pushDevices ?? null) : null };
}

export function withSettings(snap: Snapshot, host: string, settings: Settings): Snapshot {
  return { ...snap, hosts: snap.hosts.map((h) => (h.host === host ? withHostSettings(h, settings) : h)) };
}

type Patch = (s: Settings) => Settings;
const queues = new Map<string, Promise<unknown>>();
const pending = new Map<string, number>();

function cachedHost(host: string) {
  return latest?.hosts.find((x) => x.host === host);
}

function putSettings(host: string, settings: Settings) {
  if (!latest) return Promise.resolve(undefined);
  latest = withSettings(latest, host, settings);
  if (pending.get(host)) overlay.set(host, settings);
  return globalMutate<Snapshot>(SNAPSHOT_KEY, latest, { revalidate: false });
}

/**
 * Applies a settings change at once and sends it in order behind any earlier change for the same host, so two quick
 * toggles can't overwrite each other. Patches set values (they are safe to apply twice), and each send carries the
 * whole settings object built from the latest cache. When the last pending change fails, the screen goes back to
 * what it showed before it, then reloads from the server.
 */
export function saveSettings(host: string, patch: Patch): Promise<{ notes: string[] }> {
  const before = cachedHost(host)?.settings;
  if (!before) return Promise.reject(new ApiError(0, "not_found", "That domain is gone. Reload the page."));
  pending.set(host, (pending.get(host) ?? 0) + 1);
  void putSettings(host, patch(before));

  const prev = queues.get(host) ?? Promise.resolve();
  const p = prev
    .catch(() => {})
    .then(async () => {
      const h = cachedHost(host);
      if (!h) throw new ApiError(0, "not_found", "That domain is gone. Reload the page.");
      const r = await call(transport(), "settings.set", { host, settings: patch(h.settings) });
      return { notes: r.notes };
    });
  queues.set(host, p);

  const settle = () => {
    const left = (pending.get(host) ?? 1) - 1;
    if (left) pending.set(host, left);
    else {
      pending.delete(host);
      queues.delete(host);
      overlay.delete(host);
    }
    return left;
  };
  return p.then(
    (r) => {
      if (!settle()) void globalMutate(SNAPSHOT_KEY);
      return r;
    },
    async (e: unknown) => {
      if (!settle()) {
        await putSettings(host, before);
        overlay.delete(host);
        void globalMutate(SNAPSHOT_KEY);
      }
      throw e;
    },
  );
}

const NONE: ReadonlySet<number> = new Set();

/**
 * One account's encryption keys. `remove` takes the device off the screen at once and puts it back if the server
 * refuses; a device that is already gone counts as removed.
 */
export function useOmemo(jid: string) {
  const q = useCmd("account.omemo", { jid }, { keepPreviousData: false });
  const [gone, setGone] = useState(NONE);
  const { mutate } = q;
  const devices = useMemo<OmemoDevice[] | undefined>(() => (gone.size ? q.data?.devices.filter((d) => !gone.has(d.id)) : q.data?.devices), [q.data, gone]);

  const remove = useCallback(
    async (id: number) => {
      setGone((g) => new Set(g).add(id));
      try {
        await call(transport(), "account.omemo.remove", { jid, id }).catch((e: unknown) => {
          if (!(e instanceof ApiError && e.code === "not_found")) throw e;
        });
        await mutate((cur) => cur && { devices: cur.devices.filter((d) => d.id !== id) }, { revalidate: true });
      } finally {
        setGone((g) => {
          const next = new Set(g);
          next.delete(id);
          return next.size ? next : NONE;
        });
      }
    },
    [jid, mutate],
  );

  return { devices, error: q.error, retry: () => void mutate(), remove };
}
