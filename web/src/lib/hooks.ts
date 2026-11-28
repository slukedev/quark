import { useEffect, useState, useSyncExternalStore } from "react";

function subscribeOnline(fn: () => void) {
  window.addEventListener("online", fn);
  window.addEventListener("offline", fn);
  return () => {
    window.removeEventListener("online", fn);
    window.removeEventListener("offline", fn);
  };
}

export function useOnline(): boolean {
  return useSyncExternalStore(subscribeOnline, () => navigator.onLine, () => true);
}

/** A clock for relative times; ticks slowly, and only while the page is visible. */
export function useNow(everyMs = 30_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    let id: ReturnType<typeof setInterval> | undefined;
    const start = () => {
      setNow(Date.now());
      clearInterval(id);
      id = setInterval(() => setNow(Date.now()), everyMs);
    };
    const onVis = () => (document.hidden ? clearInterval(id) : start());
    start();
    document.addEventListener("visibilitychange", onVis);
    return () => {
      clearInterval(id);
      document.removeEventListener("visibilitychange", onVis);
    };
  }, [everyMs]);
  return now;
}

function subscribeSeconds(fn: () => void) {
  const id = setInterval(fn, 250);
  return () => clearInterval(id);
}
const noSubscribe = () => () => {};
const wholeSecond = () => Math.floor(Date.now() / 1000);

/** Seconds left until a deadline (ms epoch); 0 once it has passed. Ticks only while there is a deadline. */
export function useCountdown(deadline: number | null): number {
  const sec = useSyncExternalStore(deadline === null ? noSubscribe : subscribeSeconds, wholeSecond, wholeSecond);
  return deadline === null ? 0 : Math.max(0, Math.ceil((deadline - sec * 1000) / 1000) - 1);
}

export function useMediaQuery(q: string): boolean {
  return useSyncExternalStore(
    (fn) => {
      const m = window.matchMedia(q);
      m.addEventListener("change", fn);
      return () => m.removeEventListener("change", fn);
    },
    () => window.matchMedia(q).matches,
    () => false,
  );
}
