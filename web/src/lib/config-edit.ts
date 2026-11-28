import { parseString, parseStringArray, readKey, stringArray, tomlString, writeKey } from "./toml";
import type { UpdateAuto, UpdateChannel } from "./types";

export interface ConfigPrefs {
  auto: UpdateAuto;
  channel: UpdateChannel;
  origins: string[];
  /** Keys this screen can't edit without risking the file's layout; they're changed in the config editor instead. */
  locked: { updates: boolean; origins: boolean };
}

const AUTOS: UpdateAuto[] = ["off", "notify", "install"];
const CHANNELS: UpdateChannel[] = ["stable", "edge"];

export function readPrefs(text: string): ConfigPrefs {
  const a = readKey(text, "update", "auto");
  const c = readKey(text, "update", "channel");
  const o = readKey(text, "dashboard", "origins");
  const auto = "found" in a && a.found ? parseString(a.raw) : "notify";
  const channel = "found" in c && c.found ? parseString(c.raw) : "stable";
  const origins = "found" in o && o.found ? parseStringArray(o.raw) : [];
  const updatesLocked = "unsupported" in a || "unsupported" in c || !AUTOS.includes(auto as UpdateAuto) || !CHANNELS.includes(channel as UpdateChannel);
  return {
    auto: AUTOS.includes(auto as UpdateAuto) ? (auto as UpdateAuto) : "notify",
    channel: CHANNELS.includes(channel as UpdateChannel) ? (channel as UpdateChannel) : "stable",
    origins: origins ?? [],
    locked: { updates: updatesLocked, origins: "unsupported" in o || origins === null },
  };
}

export type Edit = (text: string) => string | null;

export const setAuto = (v: UpdateAuto): Edit => (t) => writeKey(t, "update", "auto", tomlString(v));
export const setChannel = (v: UpdateChannel): Edit => (t) => writeKey(t, "update", "channel", tomlString(v));
export const setOrigins = (list: string[]): Edit => (t) => writeKey(t, "dashboard", "origins", stringArray(list));

export function addOrigin(list: string[], origin: string): string[] {
  return list.includes(origin) ? list : [...list, origin];
}

/** An origin people may add: scheme, host and optional port, nothing else. */
export function parseOrigin(input: string): { ok: true; origin: string } | { ok: false; error: string } {
  const raw = input.trim();
  if (!raw) return { ok: false, error: "Enter a site address." };
  let url: URL;
  try {
    url = new URL(/^[a-z]+:\/\//i.test(raw) ? raw : `https://${raw}`);
  } catch {
    return { ok: false, error: "Use an address like https://quark.vercel.app." };
  }
  if (url.protocol !== "https:" && !(url.protocol === "http:" && (url.hostname === "localhost" || url.hostname === "127.0.0.1"))) return { ok: false, error: "Use an https address." };
  if (url.pathname !== "/" || url.search || url.hash || url.username) return { ok: false, error: "Just the site, without a path." };
  return { ok: true, origin: url.origin };
}
