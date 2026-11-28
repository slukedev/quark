import { describe, expect, it } from "vitest";
import { readPrefs, setAuto, setChannel } from "./config-edit";
import { readKey, writeKey } from "./toml";

const FILE = `# Quark
[server]
data_dir = "/var/lib/quark"

[[host]]
domain = "chat.example.com"
admins = ["luke@chat.example.com"]

[dashboard]   # web UI
enabled = true
session_hours = 12 # idle

[update]
auto = "notify"    # off | notify | install

[[host]]
domain = "family.example.org"
`;

describe("quark.toml edits", () => {
  it("changes one value and keeps comments and every other byte", () => {
    const next = setAuto("install")(FILE)!;
    expect(next).toBe(FILE.replace('auto = "notify"    # off', 'auto = "install"    # off'));
  });

  it("adds a missing key at the end of its table, before the next table", () => {
    const next = setChannel("edge")(FILE)!;
    expect(next).toContain('auto = "notify"    # off | notify | install\nchannel = "edge"\n\n[[host]]\ndomain = "family.example.org"');
    expect(readPrefs(next)).toMatchObject({ auto: "notify", channel: "edge" });
  });

  it("appends a missing table at the end", () => {
    const next = writeKey("[server]\nlog = \"info\"\n\n\n", "update", "auto", '"off"')!;
    expect(next).toBe('[server]\nlog = "info"\n\n[update]\nauto = "off"\n');
  });

  it("keeps a trailing comment when the value has a # inside its quotes", () => {
    const text = '[update]\nchannel = "st#able" # pick one\n';
    expect(setChannel("edge")(text)).toBe('[update]\nchannel = "edge" # pick one\n');
  });

  it("refuses shapes it can't edit safely instead of guessing", () => {
    expect(setAuto("off")('update.auto = "notify"\n')).toBeNull();
    expect(setAuto("off")('[update]\n[update]\nauto = "x"\n')).toBeNull();
    expect(readKey('[host]\nadmins = [\n  "a@b.example",\n]\n', "host", "admins")).toEqual({ unsupported: true });
    expect(readPrefs('[update]\nchannel = """edge"""\n').locked.updates).toBe(true);
    expect(readPrefs('[update]\nauto = "sometimes"\n').locked.updates).toBe(true);
  });

  it("doesn't mistake a key in another table for the one it wants", () => {
    const text = '[turn]\nauto = "yes"\n\n[update]\nchannel = "stable"\n';
    expect(readPrefs(text).auto).toBe("notify");
    expect(setAuto("off")(text)).toBe('[turn]\nauto = "yes"\n\n[update]\nchannel = "stable"\nauto = "off"\n');
  });
});
