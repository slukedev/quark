import { describe, expect, it } from "vitest";
import { addOrigin, parseOrigin, readPrefs, setAuto, setChannel, setOrigins } from "./config-edit";
import { parseStringArray, readKey, writeKey } from "./toml";

const FILE = `# Quark
[server]
data_dir = "/var/lib/quark"

[[host]]
domain = "chat.example.com"
admins = ["luke@chat.example.com"]

[dashboard]   # web UI
enabled = true
origins = ["https://a.example"] # who may sign in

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

  it("reads arrays with comments and commas inside strings", () => {
    expect(readPrefs(FILE).origins).toEqual(["https://a.example"]);
    expect(parseStringArray('["a,b", \'c#d\' ,"e\\"f"]')).toEqual(["a,b", "c#d", 'e"f']);
    expect(parseStringArray("[1, 2]")).toBeNull();
    const next = setOrigins(addOrigin(["https://a.example"], "https://b.example"))(FILE)!;
    expect(next).toContain('origins = ["https://a.example", "https://b.example"] # who may sign in');
  });

  it("refuses shapes it can't edit safely instead of guessing", () => {
    expect(setAuto("off")('update.auto = "notify"\n')).toBeNull();
    expect(setAuto("off")('[update]\n[update]\nauto = "x"\n')).toBeNull();
    expect(readKey('[dashboard]\norigins = [\n  "https://a.example",\n]\n', "dashboard", "origins")).toEqual({ unsupported: true });
    expect(readPrefs('[dashboard]\norigins = [\n "x",\n]\n').locked.origins).toBe(true);
    expect(readPrefs('[update]\nauto = "sometimes"\n').locked.updates).toBe(true);
  });

  it("doesn't mistake a key in another table for the one it wants", () => {
    const text = '[turn]\nauto = "yes"\n\n[update]\nchannel = "stable"\n';
    expect(readPrefs(text).auto).toBe("notify");
    expect(setAuto("off")(text)).toBe('[turn]\nauto = "yes"\n\n[update]\nchannel = "stable"\nauto = "off"\n');
  });

  it("accepts only bare https origins", () => {
    expect(parseOrigin("quark.vercel.app")).toEqual({ ok: true, origin: "https://quark.vercel.app" });
    expect(parseOrigin("https://Quark.Vercel.app/")).toEqual({ ok: true, origin: "https://quark.vercel.app" });
    expect(parseOrigin("http://localhost:5174")).toEqual({ ok: true, origin: "http://localhost:5174" });
    expect(parseOrigin("http://quark.example").ok).toBe(false);
    expect(parseOrigin("https://quark.example/dashboard").ok).toBe(false);
    expect(parseOrigin("").ok).toBe(false);
  });
});
