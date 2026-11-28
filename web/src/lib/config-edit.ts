import { parseString, readKey, tomlString, writeKey } from "./toml";
import type { UpdateAuto, UpdateChannel } from "./types";

export interface ConfigPrefs {
  auto: UpdateAuto;
  channel: UpdateChannel;
  /** True when this screen can't edit the keys without risking the file's layout; they're changed in the config editor instead. */
  locked: { updates: boolean };
}

const AUTOS: UpdateAuto[] = ["off", "notify", "install"];
const CHANNELS: UpdateChannel[] = ["stable", "edge"];

export function readPrefs(text: string): ConfigPrefs {
  const a = readKey(text, "update", "auto");
  const c = readKey(text, "update", "channel");
  const auto = "found" in a && a.found ? parseString(a.raw) : "notify";
  const channel = "found" in c && c.found ? parseString(c.raw) : "stable";
  const updatesLocked = "unsupported" in a || "unsupported" in c || !AUTOS.includes(auto as UpdateAuto) || !CHANNELS.includes(channel as UpdateChannel);
  return {
    auto: AUTOS.includes(auto as UpdateAuto) ? (auto as UpdateAuto) : "notify",
    channel: CHANNELS.includes(channel as UpdateChannel) ? (channel as UpdateChannel) : "stable",
    locked: { updates: updatesLocked },
  };
}

export type Edit = (text: string) => string | null;

export const setAuto = (v: UpdateAuto): Edit => (t) => writeKey(t, "update", "auto", tomlString(v));
export const setChannel = (v: UpdateChannel): Edit => (t) => writeKey(t, "update", "channel", tomlString(v));
