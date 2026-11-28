/** Storage can throw (private mode, blocked site data, quota), so every read and write is guarded. */
function wrap(get: () => Storage) {
  return {
    get(key: string): string | null {
      try {
        return get().getItem(key);
      } catch {
        return null;
      }
    },
    set(key: string, value: string | null) {
      try {
        if (value === null) get().removeItem(key);
        else get().setItem(key, value);
      } catch {
        /* the value simply isn't remembered */
      }
    },
  };
}

export const local = wrap(() => window.localStorage);
export const tab = wrap(() => window.sessionStorage);

export const KEYS = {
  server: "quark.server",
  token: "quark.token",
  host: "quark.host",
} as const;
