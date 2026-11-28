const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;

const num = new Intl.NumberFormat("en");
const one = new Intl.NumberFormat("en", { maximumFractionDigits: 1 });

export function count(n: number): string {
  return num.format(n);
}

export function plural(n: number, word: string, many = `${word}s`): string {
  return `${count(n)} ${n === 1 ? word : many}`;
}

export function pushDevices(n: number): string {
  return n ? `${plural(n, "device")} registered` : "No devices yet";
}

/** "just now", "4 min ago", "3 h ago", "yesterday", "12 days ago", and the same forward in time. */
export function relative(at: number | null | undefined, now: number): string {
  if (at === null || at === undefined) return "never";
  const d = at - now;
  const a = Math.abs(d);
  const future = d > 0;
  if (a < 45_000) return future ? "in a moment" : "just now";
  if (a < HOUR) {
    const m = Math.round(a / MIN);
    return future ? `in ${m} min` : `${m} min ago`;
  }
  if (a < DAY) {
    const h = Math.round(a / HOUR);
    return future ? `in ${h} h` : `${h} h ago`;
  }
  const days = Math.round(a / DAY);
  if (days === 1) return future ? "tomorrow" : "yesterday";
  if (days < 60) return future ? `in ${days} days` : `${days} days ago`;
  const months = Math.round(days / 30.4);
  if (days < 365) return future ? `in ${months} months` : `${months} months ago`;
  const years = Math.round(days / 365);
  return future ? `in ${plural(years, "year")}` : `${plural(years, "year")} ago`;
}

/** Uptime and other spans: "4 min", "5 h", "12 days". */
export function span(ms: number): string {
  if (ms < HOUR) return `${Math.max(1, Math.round(ms / MIN))} min`;
  if (ms < DAY) return `${Math.floor(ms / HOUR)} h`;
  return plural(Math.floor(ms / DAY), "day");
}

export function daysLeft(at: number, now: number): number {
  return Math.floor((at - now) / DAY);
}

export function rate(perSecond: number): string {
  if (perSecond < 10) return one.format(perSecond);
  return count(Math.round(perSecond));
}

export function date(at: number): string {
  return new Date(at).toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
}

export function clock(seconds: number): string {
  const s = Math.max(0, Math.ceil(seconds));
  const m = Math.floor(s / 60);
  return `${m}:${String(s % 60).padStart(2, "0")}`;
}

export function initials(name: string): string {
  return (name.match(/[a-z0-9]/i)?.[0] ?? "?").toUpperCase();
}
