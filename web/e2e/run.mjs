import assert from "node:assert/strict";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { WEB, build, control, playwright, preview, stopAll } from "./lib.mjs";

const EMBED = "http://localhost:4174";
const APP = `${EMBED}/dashboard`;
const REPORT = path.join(WEB, "e2e", "report");

rmSync(REPORT, { recursive: true, force: true });
mkdirSync(REPORT, { recursive: true });

process.stdout.write("building the dashboard\n");
build({}, "dist");
await preview({ port: 4174, env: { QUARK_MOCK: "1" } });

const { chromium } = playwright();
const browser = await chromium.launch();
const results = [];

/** Console errors the app is responsible for; a 401 on the signed-out session check is the API working as designed. */
function watch(page) {
  const errors = [];
  page.on("console", (m) => {
    if (m.type() !== "error") return;
    const t = m.text();
    if (/status of 401/.test(t)) return;
    if (/status of 429/.test(t)) return;
    if (/status of 403/.test(t) && page.__allow403) return;
    // A restarting server answers 503 (or nothing) by design.
    if (/status of 503/.test(t) && page.__allow503) return;
    errors.push(t);
  });
  page.on("pageerror", (e) => errors.push(`pageerror: ${e.message}`));
  return errors;
}

async function test(name, fn, { width = 1280, permissions = [] } = {}) {
  const ctx = await browser.newContext({ viewport: { width, height: 900 }, permissions });
  const page = await ctx.newPage();
  const errors = watch(page);
  const t0 = Date.now();
  try {
    await control(EMBED, "reset");
    await fn(page, ctx);
    assert.deepEqual(errors, [], "console errors");
    results.push({ name, ok: true, ms: Date.now() - t0 });
    process.stdout.write(`  ok    ${name}\n`);
  } catch (e) {
    const shot = path.join(REPORT, `${name.replace(/\W+/g, "-")}.png`);
    await page.screenshot({ path: shot, fullPage: true }).catch(() => {});
    results.push({ name, ok: false, ms: Date.now() - t0, error: String(e?.stack ?? e), shot });
    process.stdout.write(`  FAIL  ${name}\n${String(e?.message ?? e)}\n`);
  } finally {
    await ctx.close();
  }
}

async function signIn(page, jid, password, base = APP) {
  await page.goto(`${base}/sign-in`);
  await page.getByLabel("Chat address").fill(jid);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Sign in" }).click();
}

await test("admin signs in and sees what needs them", async (page) => {
  await page.goto(`${APP}/`);
  await page.waitForURL(/\/sign-in$/);
  await signIn(page, "luke", "correct horse");
  await page.getByRole("heading", { level: 1, name: "2 things need you." }).waitFor();
  await page.getByText("Quark 0.3.0 is out.").waitFor();
  await page.getByText(/certificate for chat\.example\.com runs out in \d+ days/).waitFor();
  assert.equal(await page.getByRole("link", { name: /Overview/ }).getAttribute("aria-current"), "page");
  assert.match(await page.getByRole("group", { name: /devices online/ }).getAttribute("aria-label"), /^\d+ devices online, \d+ links to other servers$/);
  // A second poll gives the traffic chart its first rate.
  await page.getByText("per second").waitFor({ timeout: 12_000 });
});

await test("wrong password, then too many tries with a countdown", async (page) => {
  await signIn(page, "luke@chat.example.com", "nope");
  await page.getByText("That name and password don't match.").waitFor();
  for (let i = 0; i < 5; i++) {
    const answered = page.waitForResponse((r) => r.url().endsWith("/api/session") && r.request().method() === "POST");
    await page.getByRole("button", { name: "Sign in" }).click();
    await answered;
  }
  const notice = page.getByText(/Too many tries\. Try again in \d:\d\d\./);
  await notice.waitFor();
  assert.equal(await page.getByRole("button", { name: "Sign in" }).isDisabled(), true);
  const first = await notice.textContent();
  await page.waitForTimeout(2200);
  assert.notEqual(await notice.textContent(), first, "the countdown moves");
});

await test("a setting applies live and survives a reload", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.getByRole("link", { name: "Settings" }).first().click();
  const push = page.getByRole("switch", { name: "Notifications when the app is closed" });
  await push.waitFor();
  assert.equal(await push.getAttribute("aria-checked"), "true");
  await push.click();
  assert.equal(await push.getAttribute("aria-checked"), "false", "flips at once");
  await page.waitForTimeout(400);
  await page.reload();
  await push.waitFor();
  assert.equal(await page.getByRole("switch", { name: "Notifications when the app is closed" }).getAttribute("aria-checked"), "false");
});

await test("a refused setting rolls back and says why", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/settings#federation`);
  const fed = page.getByRole("switch", { name: "Chat with other servers" });
  await fed.waitFor();
  await control(EMBED, "fail", { cmd: "settings.set", code: "internal" });
  await fed.click();
  await page.getByText("Couldn't change chat with other servers").first().waitFor();
  await page.waitForFunction(() => document.querySelector('[aria-label="Chat with other servers"]')?.getAttribute("aria-checked") === "true");
});

await test("the push server turns on at once, names its gateway gap, and rolls back a refused change", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/settings#push`);
  const section = page.locator("#push");
  const on = section.getByRole("switch", { name: "Push server" });
  await on.waitFor();
  assert.equal(await on.getAttribute("aria-checked"), "false");
  assert.equal(await section.getByLabel("Address").count(), 0, "no options while it is off");

  await control(EMBED, "latency", { ms: 500 });
  await on.click();
  assert.equal(await on.getAttribute("aria-checked"), "true", "flips at once");
  assert.equal(await section.getByLabel("Address").inputValue(), "push.chat.example.com");
  await section.getByText("No push gateway set in the config file.").waitFor({ timeout: 400 });
  await control(EMBED, "latency", { ms: 0 });
  await page.getByText(/set \[push_gateway\] in the config file/).first().waitFor();

  const any = section.getByRole("radio", { name: "Any server" });
  const saved = page.waitForResponse((r) => r.url().endsWith("/api/call") && r.request().postData()?.includes("settings.set"));
  await any.click();
  await saved;
  await control(EMBED, "fail", { cmd: "settings.set", code: "internal" });
  await section.getByRole("radio", { name: "This server" }).click();
  await page.getByText("Couldn't change who can register").first().waitFor();
  await page.waitForFunction(() => document.querySelector('#push [role="radio"][aria-checked="true"]')?.textContent === "Any server");

  const kept = await page.evaluate(async () => {
    const call = async (cmd, args) => (await (await fetch("/dashboard/api/call", { method: "POST", headers: { "content-type": "application/json", "x-quark-dashboard": "1" }, body: JSON.stringify({ cmd, args }) })).json()).value;
    const gluon = await call("settings.get", { host: "chat.example.com" });
    delete gluon.pushServer;
    await call("settings.set", { host: "chat.example.com", settings: { ...gluon, web: false } });
    return (await call("snapshot", {})).hosts[0];
  });
  assert.deepEqual(kept.settings.pushServer, { on: true, host: "push.chat.example.com", federated: true }, "settings without pushServer keep it");
  assert.equal(kept.pushHost, "push.chat.example.com");

  await page.getByRole("link", { name: "Overview" }).first().click();
  const fact = page.locator("dt", { hasText: "Push server" }).locator("xpath=following-sibling::dd");
  assert.equal(await fact.innerText(), "No push gateway set");
  await page.evaluate(async () => {
    const call = (cmd, args) => fetch("/dashboard/api/call", { method: "POST", headers: { "content-type": "application/json", "x-quark-dashboard": "1" }, body: JSON.stringify({ cmd, args }) }).then((r) => r.json());
    const { value } = await call("config.get", {});
    await call("config.set", { text: value.text + '\n[push_gateway]\nurl = "https://gw.example.net/xmpp"\nkey_id = "chat"\n' });
  });
  await page.waitForFunction(() => [...document.querySelectorAll("dt")].find((d) => d.textContent === "Push server")?.nextElementSibling?.textContent === "No devices yet", null, { timeout: 12_000 });
});

await test("push devices read the same in settings and on the overview, for each domain", async (page) => {
  await control(EMBED, "reset", { scenario: "many" });
  await signIn(page, "luke", "correct horse");
  const fact = page.locator("dt", { hasText: "Push server" }).locator("xpath=following-sibling::dd");
  await fact.waitFor();
  assert.equal(await fact.innerText(), "1,284 devices registered");
  await page.goto(`${APP}/settings#push`);
  await page.locator("#push").getByText("1,284 devices registered").waitFor();
  assert.equal(await page.getByText(/set \[push_gateway\]/).count(), 0);

  await control(EMBED, "reset", { scenario: "multi" });
  await signIn(page, "luke@chat.example.com", "correct horse");
  await page.getByRole("heading", { level: 1 }).waitFor();
  assert.equal(await fact.innerText(), "Off");
  await page.goto(`${APP}/settings#push`);
  await page.getByLabel("Domain").first().selectOption("family.example.org");
  await page.getByRole("heading", { level: 1, name: "Settings for family.example.org" }).waitFor();
  const section = page.locator("#push");
  await section.getByText("1 device registered").waitFor();
  await section.getByText("Other servers are off, so only devices here can register.").waitFor();
});

await test("passwords have no minimum length until one is set, and the dashboard checks it", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/people`);
  const addAccount = async (name, password) => {
    await page.getByRole("button", { name: "Add account" }).first().click();
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("Name").fill(name);
    await dialog.getByLabel("Password", { exact: true }).fill(password);
    assert.equal(await dialog.getByRole("button", { name: "Copy password" }).count(), 1, "a password can be copied whatever its length");
    await dialog.getByRole("button", { name: "Add account" }).click();
    return dialog;
  };
  await addAccount("kit", "k");
  await page.getByText("Added kit@chat.example.com").waitFor();

  await page.goto(`${APP}/settings#sign-in`);
  const section = page.locator("#sign-in");
  const min = section.getByRole("switch", { name: "Minimum password length" });
  assert.equal(await min.getAttribute("aria-checked"), "false", "off by default");
  assert.equal(await section.getByLabel("Characters").count(), 0, "no options while it is off");
  await min.click();
  assert.equal(await section.getByLabel("Characters").inputValue(), "8", "8 when turned on");
  await page.getByText("New passwords need at least 8 characters. Passwords already set keep working.").first().waitFor();
  await section.getByLabel("Characters").fill("200");
  await section.getByLabel("Characters").press("Enter");
  await section.getByText("Between 1 and 128 characters.").waitFor();
  await section.getByLabel("Characters").fill("10");
  await section.getByLabel("Characters").press("Enter");
  await section.getByText("Saved", { exact: true }).waitFor();

  await page.goto(`${APP}/people`);
  const dialog = await addAccount("max", "too short");
  await dialog.getByText("Use at least 10 characters.").waitFor();
  await dialog.getByLabel("Password", { exact: true }).fill("long enough");
  await dialog.getByRole("button", { name: "Add account" }).click();
  await page.getByText("Added max@chat.example.com").waitFor();
});

await test("the account lockout is off until turned on, then makes one account wait", async (page) => {
  /** Signs in outside the browser, so the admin's own session stays. */
  const attempt = (jid, password) =>
    fetch(`${EMBED}/dashboard/api/session`, { method: "POST", headers: { "content-type": "application/json", "x-quark-dashboard": "1" }, body: JSON.stringify({ jid, password }) }).then((r) => r.status);
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/settings#sign-in`);
  const section = page.locator("#sign-in");
  const lockout = section.getByRole("switch", { name: "Account lockout" });
  assert.equal(await lockout.getAttribute("aria-checked"), "false", "off by default");
  assert.equal(await section.getByLabel("Tries allowed").count(), 0, "no options while it is off");
  for (let i = 0; i < 2; i++) assert.equal(await attempt("sam", "wrong"), 401);
  assert.equal(await attempt("sam", "sam password"), 200, "no wait for the account while it is off");

  await lockout.click();
  assert.equal(await section.getByLabel("Tries allowed").inputValue(), "10");
  assert.equal(await section.getByLabel("Longest wait").inputValue(), "5");
  await section.getByLabel("Tries allowed").fill("0");
  await section.getByLabel("Tries allowed").press("Enter");
  await section.getByText("Between 1 and 100 tries.").waitFor();
  const saved = page.waitForResponse((r) => r.url().endsWith("/api/call") && r.request().postData()?.includes('"tries":1'));
  await section.getByLabel("Tries allowed").fill("1");
  await section.getByLabel("Tries allowed").press("Enter");
  await saved;
  for (let i = 0; i < 2; i++) assert.equal(await attempt("sam", "wrong"), 401);
  assert.equal(await attempt("sam", "sam password"), 429, "sam waits, even with the right password");
  assert.equal(await attempt("luke", "correct horse"), 200, "other accounts and the address don't");

  await lockout.click();
  await page.getByText("Wrong passwords no longer make one account wait; the limits per address still apply.").first().waitFor();
  assert.equal(await attempt("sam", "sam password"), 200, "turning it off lifts the wait");
});

await test("a text setting checks itself before saving", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/settings#files`);
  const size = page.getByLabel("Largest file");
  await size.fill("5000");
  await size.press("Enter");
  await page.getByText("Between 1 and 2048 MB.").waitFor();
  await size.fill("250");
  await size.press("Enter");
  await page.getByText("Saved", { exact: true }).waitFor();
  await page.reload();
  assert.equal(await page.getByLabel("Largest file").inputValue(), "250");
});

await test("an invite is made with a QR code and shows in the list", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.getByRole("link", { name: "People" }).first().click();
  await page.getByRole("link", { name: /Invites/ }).click();
  await page.waitForURL(/\/people\/invites$/);
  await page.getByRole("button", { name: "New invite" }).first().click();
  await page.getByLabel("Name").fill("zoe");
  await page.getByRole("button", { name: "Make invite" }).click();
  await page.getByRole("img", { name: "QR code for the invite link" }).waitFor();
  const link = await page.locator("code").filter({ hasText: "/invite/" }).textContent();
  assert.match(link, /^https:\/\/chat\.example\.com\/invite\/\w+$/);
  await page.getByRole("button", { name: "Done" }).click();
  await page.getByRole("button", { name: /^zoe/ }).waitFor();
  await page.getByRole("heading", { level: 1, name: "4 invites" }).waitFor();
});

await test("an account is deleted only by holding the button", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/people`);
  await page.getByRole("button", { name: "Actions for wen" }).click();
  await page.getByRole("menuitem", { name: "Delete account" }).click();
  const hold = page.getByRole("button", { name: "Hold to delete" });
  await hold.click();
  await page.waitForTimeout(300);
  assert.equal(await page.getByRole("dialog").count(), 1, "a click alone doesn't delete");
  const box = await hold.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.waitForTimeout(1700);
  await page.mouse.up();
  await page.getByText("Deleted wen").waitFor();
  await page.waitForFunction(() => !document.body.innerText.includes("wen@chat.example.com"));
});

await test("a member sees only their own account", async (page) => {
  page.__allow403 = true;
  await signIn(page, "sam", "sam password");
  await page.waitForURL(/\/account$/);
  await page.getByRole("heading", { level: 1, name: "sam@chat.example.com" }).waitFor();
  const nav = page.getByRole("navigation", { name: "Main" });
  assert.deepEqual(await nav.getByRole("link").allTextContents(), ["My account"]);
  for (const p of ["/", "/people", "/settings", "/groups"]) {
    await page.goto(`${APP}${p}`);
    await page.waitForURL(/\/account$/);
  }
  const status = await page.evaluate(async () => (await fetch("/dashboard/api/call", { method: "POST", headers: { "content-type": "application/json", "x-quark-dashboard": "1" }, body: JSON.stringify({ cmd: "snapshot", args: {} }) })).status);
  assert.equal(status, 403);
  await page.getByRole("button", { name: "Make invite link" }).click();
  await page.getByRole("img", { name: "QR code for the invite link" }).waitFor();
});

const FINGERPRINT = /^([0-9a-f]{8} ){7}[0-9a-f]{8}$/;

await test("a member sees their encryption keys and copies a fingerprint", async (page) => {
  page.__allow403 = true;
  await signIn(page, "sam", "sam password");
  const keys = page.getByRole("region", { name: /^Encryption keys/ });
  await keys.getByRole("heading", { name: "Encryption keys 3" }).waitFor();
  await keys.getByText("1 device without keys").waitFor();
  const rows = keys.getByRole("listitem");
  assert.equal(await rows.count(), 3);
  assert.match(await rows.first().innerText(), /No keys/, "the device without keys comes first");
  await keys.getByText("Old protocol").waitFor();
  const code = keys.getByLabel("Fingerprint of Conversations", { exact: true });
  assert.match(await code.innerText(), FINGERPRINT);

  const copy = keys.getByRole("button", { name: "Copy fingerprint of Conversations" });
  await copy.click();
  await keys.getByRole("button", { name: "Copied" }).waitFor();
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), await code.innerText());
  await copy.waitFor({ timeout: 4000 });

  const theirs = await page.evaluate(async () => (await fetch("/dashboard/api/call", { method: "POST", headers: { "content-type": "application/json", "x-quark-dashboard": "1" }, body: JSON.stringify({ cmd: "account.omemo", args: { jid: "luke@chat.example.com" } }) })).status);
  assert.equal(theirs, 403, "a member can't read someone else's keys");
}, { permissions: ["clipboard-read", "clipboard-write"] });

await test("removing a key is immediate, rolls back when Quark refuses and moves focus on", async (page) => {
  await signIn(page, "sam", "sam password");
  const keys = page.getByRole("region", { name: /^Encryption keys/ });
  const rows = keys.getByRole("listitem");
  await rows.nth(2).waitFor();

  await control(EMBED, "latency", { ms: 700 });
  await control(EMBED, "fail", { cmd: "account.omemo.remove", code: "internal" });
  await keys.getByRole("button", { name: "Remove Monal on the iPad" }).click();
  const dialog = page.getByRole("dialog", { name: "Remove Monal on the iPad?" });
  await dialog.getByRole("button", { name: "Remove" }).click();
  const t0 = Date.now();
  await page.waitForFunction(() => document.querySelectorAll("li[data-id]").length === 2, null, { timeout: 600 });
  assert.ok(Date.now() - t0 < 600, "gone before Quark answers");
  await page.getByText("Couldn't remove Monal on the iPad").first().waitFor();
  await keys.getByRole("button", { name: "Remove Monal on the iPad" }).waitFor();
  assert.equal(await rows.count(), 3);
  await control(EMBED, "latency", { ms: 0 });

  const stale = keys.getByRole("button", { name: /^Remove device \d+$/ });
  await stale.focus();
  await page.keyboard.press("Enter");
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await page.waitForFunction(() => document.activeElement?.getAttribute("aria-label") === "Remove Conversations");
  await keys.getByText("1 device without keys").waitFor({ state: "detached" });
  await page.waitForFunction(() => document.querySelectorAll("li[data-id]").length === 2);
  await page.reload();
  await keys.getByRole("heading", { name: "Encryption keys 2" }).waitFor();
});

await test("an admin reviews and removes a person's keys", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.getByRole("heading", { level: 1 }).waitFor();
  await page.goto(`${APP}/people`);
  await page.getByRole("button", { name: /^grandma/ }).click();
  const many = page.getByRole("region", { name: /^Encryption keys/ });
  await many.getByRole("heading", { name: "Encryption keys 41" }).waitFor();
  const last = many.getByRole("listitem").last();
  await last.scrollIntoViewIfNeeded();
  await last.getByRole("button", { name: /^Remove / }).waitFor();
  await page.getByRole("button", { name: /^grandma/ }).click();

  await page.getByRole("button", { name: /^jo@/ }).click();
  const keys = page.getByRole("region", { name: /^Encryption keys/ });
  await keys.getByRole("button", { name: "Remove Dino" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Remove" }).click();
  await keys.getByText("No encryption keys").waitFor();
  await page.waitForFunction(() => document.activeElement?.tagName === "H2" && document.activeElement.textContent === "Encryption keys");
});

await test("phone: encryption keys fit a 320px screen", async (page) => {
  await signIn(page, "sam", "sam password");
  const code = page.getByLabel("Fingerprint of Conversations", { exact: true });
  await code.waitFor();
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  assert.equal(overflow, 0);
  const lines = await code.evaluate((el) => Math.round(el.getBoundingClientRect().height / parseFloat(getComputedStyle(el).lineHeight)));
  assert.ok(lines === 2 || lines === 4, `the fingerprint wraps by whole groups (${lines} lines)`);
}, { width: 320 });

await test("an expired session goes to sign-in and comes back", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.getByRole("link", { name: "Groups" }).first().click();
  await page.getByRole("heading", { level: 1, name: "6 groups" }).waitFor();
  await control(EMBED, "expire");
  await page.waitForURL(/\/sign-in\?next=%2Fgroups&expired=1$/, { timeout: 12_000 });
  await page.getByText("Your session ended. Sign in again.").waitFor();
  await page.getByLabel("Chat address").fill("luke");
  await page.getByLabel("Password", { exact: true }).fill("correct horse");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.waitForURL(/\/groups$/);
});

await test("an edge update installs, rides out the restart and lands without a reload", async (page) => {
  page.__allow503 = true;
  await control(EMBED, "update", { scenario: "edge" });
  await signIn(page, "luke", "correct horse");
  await page.getByRole("heading", { level: 1 }).first().waitFor();
  await page.getByRole("link", { name: "Install update" }).click();
  await page.getByRole("heading", { level: 1, name: /^Edge [0-9a-f]{7} is ready\.$/ }).waitFor();
  await page.getByRole("button", { name: "6 commits" }).click();
  await page.getByText("Group chats: joins answer before history loads").waitFor();
  await page.evaluate(() => (window.__noReload = true));
  await page.getByRole("button", { name: "Update now" }).click();
  await page.getByText(/^Downloading, \d+%$/).waitFor();
  await page.getByText(/^Restarting/).waitFor({ timeout: 8000 });
  assert.equal(await page.getByRole("alert").count(), 0, "no error while it restarts");
  await page.getByText(/^Back online on edge [0-9a-f]{7}\.$/).waitFor({ timeout: 15_000 });
  await page.getByRole("heading", { level: 1, name: /^Quark edge [0-9a-f]{7} is running\.$/ }).waitFor();
  assert.equal(await page.evaluate(() => window.__noReload), true, "the page wasn't reloaded");
});

await test("a failed update says why and offers a retry; a container can't install", async (page) => {
  await control(EMBED, "update", { scenario: "failing" });
  await signIn(page, "luke", "correct horse");
  await page.getByRole("heading", { level: 1 }).first().waitFor();
  await page.goto(`${APP}/settings/update`);
  await page.getByRole("button", { name: "Update now" }).click();
  await page.getByRole("alert").getByText("The download doesn't match its checksum; nothing was changed.").waitFor({ timeout: 8000 });
  await page.getByRole("button", { name: "Retry" }).waitFor();
  await control(EMBED, "update", { scenario: "container" });
  await page.reload();
  await page.getByText("This container is updated with its image.").waitFor();
  assert.equal(await page.getByRole("button", { name: "Update now" }).count(), 0);
  assert.equal(await page.getByRole("radio", { name: "Install" }).isDisabled(), true);
});

await test("switching tracks applies live and rolls back when refused", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.getByRole("heading", { level: 1 }).first().waitFor();
  await page.goto(`${APP}/settings/update`);
  const edge = page.getByRole("radio", { name: /^Edge/ });
  await edge.click();
  assert.equal(await edge.getAttribute("aria-checked"), "true", "flips at once");
  await page.getByRole("heading", { level: 1, name: /^Edge [0-9a-f]{7} is ready\.$/ }).waitFor();
  await control(EMBED, "fail", { cmd: "config.set", code: "internal" });
  await page.getByRole("radio", { name: "Stable" }).click();
  await page.getByText("Couldn't change the track").first().waitFor();
  await page.waitForFunction(() => document.querySelector('[role="radio"][aria-checked="true"]')?.textContent?.startsWith("Edge"));
});

await test("members can't open the updater", async (page) => {
  await signIn(page, "sam", "sam password");
  await page.getByRole("heading", { level: 1 }).waitFor();
  await page.goto(`${APP}/settings/update`);
  await page.waitForURL(/\/account$/);
});

await test("signing out in one tab signs out the other", async (page, ctx) => {
  await signIn(page, "luke", "correct horse");
  await page.getByRole("heading", { level: 1 }).waitFor();
  const other = await ctx.newPage();
  await other.goto(`${APP}/people`);
  await other.getByRole("heading", { level: 1, name: "15 people" }).waitFor();
  await page.getByRole("button", { name: "Sign out" }).click();
  await other.waitForURL(/\/sign-in/);
});

await test("phone: the menu opens, navigates and closes", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.getByRole("button", { name: "Menu" }).click();
  await page.getByRole("dialog", { name: "Menu" }).getByRole("link", { name: "Groups" }).click();
  await page.getByRole("heading", { level: 1, name: "6 groups" }).waitFor();
  await page.waitForFunction(() => !document.querySelector('[role="dialog"]'));
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  assert.equal(overflow, 0);
}, { width: 320 });

await test("the session lives in an HttpOnly cookie and never reaches page scripts", async (page) => {
  const answer = page.waitForResponse((r) => r.url().endsWith("/dashboard/api/session") && r.request().method() === "POST");
  await signIn(page, "luke", "correct horse");
  const body = await (await answer).json();
  assert.equal(body.ok, true);
  assert.equal("token" in body.value, false);
  const seen = await page.evaluate(() => ({ cookie: document.cookie, local: Object.keys(localStorage), tab: Object.keys(sessionStorage) }));
  assert.doesNotMatch(seen.cookie, /quark_dash/);
  assert.deepEqual(seen.tab, []);
  assert.ok(seen.local.every((k) => !/token/i.test(k)), seen.local.join(", "));
});

await browser.close();
stopAll();

const failed = results.filter((r) => !r.ok);
writeFileSync(path.join(REPORT, "results.json"), JSON.stringify(results, null, 2));
process.stdout.write(`\n${results.length - failed.length} passed, ${failed.length} failed. Report: e2e/report/results.json\n`);
process.exit(failed.length ? 1 : 0);
