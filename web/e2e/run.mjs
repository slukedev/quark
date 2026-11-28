import assert from "node:assert/strict";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { WEB, build, control, mockServer, playwright, preview, stopAll } from "./lib.mjs";

const EMBED = "http://localhost:4174";
const APP = `${EMBED}/dashboard`;
const HOSTED_PORT = 4175;
const HOSTED = `http://localhost:${HOSTED_PORT}`;
const API = "http://127.0.0.1:5281";
const API_CLOSED = "http://127.0.0.1:5282";
const OPEN = "http://localhost:4176";
const REPORT = path.join(WEB, "e2e", "report");

rmSync(REPORT, { recursive: true, force: true });
mkdirSync(REPORT, { recursive: true });

process.stdout.write("building embedded and hosted dashboards\n");
build({ QUARK_DASHBOARD_MODE: "embedded", VITE_QUARK_URL: "" }, "dist");
build({ VITE_QUARK_URL: API }, "dist-e2e-hosted");
build({ QUARK_DASHBOARD_MODE: "hosted", VITE_QUARK_URL: "" }, "dist-e2e-open");
await Promise.all([
  preview({ port: 4174, env: { QUARK_MOCK: "1", VITE_QUARK_URL: "" } }),
  preview({ port: HOSTED_PORT, outDir: "dist-e2e-hosted", env: { QUARK_MOCK: "0", VITE_QUARK_URL: API } }),
  preview({ port: 4176, outDir: "dist-e2e-open", env: { QUARK_MOCK: "0", QUARK_DASHBOARD_MODE: "hosted", VITE_QUARK_URL: "" } }),
  mockServer({ port: 5281, origins: [HOSTED, OPEN] }),
  mockServer({ port: 5282, origins: [] }),
]);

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
    if (/ERR_FAILED|ERR_CONNECTION_REFUSED|Access-Control|CORS/.test(t) && page.__allowCors) return;
    errors.push(t);
  });
  page.on("pageerror", (e) => errors.push(`pageerror: ${e.message}`));
  return errors;
}

async function test(name, fn, { width = 1280 } = {}) {
  const ctx = await browser.newContext({ viewport: { width, height: 900 } });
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

await test("hosted: signs in to another server with a bearer token", async (page) => {
  await page.goto(`${HOSTED}/`);
  await page.waitForURL(/\/sign-in$/);
  await page.getByText("127.0.0.1:5281").waitFor();
  await page.getByLabel("Chat address").fill("luke");
  await page.getByLabel("Password", { exact: true }).fill("correct horse");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { level: 1, name: /need you|working/ }).waitFor();
  const token = await page.evaluate(() => sessionStorage.getItem("quark.token"));
  assert.match(token, /^[\w-]{40,}$/);
  const csp = await page.locator('meta[http-equiv="Content-Security-Policy"]').getAttribute("content");
  assert.match(csp, /connect-src 'self' http:\/\/127\.0\.0\.1:5281;/);
  await page.getByRole("button", { name: "Sign out" }).click();
  await page.waitForURL(/\/sign-in$/);
  assert.equal(await page.evaluate(() => sessionStorage.getItem("quark.token")), null);
});

await test("hosted: asks for the server, explains a refused origin and an unreachable one", async (page) => {
  page.__allowCors = true;
  await page.goto(`${OPEN}/`);
  await page.waitForURL(/\/sign-in$/);
  const field = page.getByLabel("Server");
  await field.fill("not a server");
  await page.getByRole("button", { name: "Continue" }).click();
  await page.getByText(/doesn't look like an address/).waitFor();
  await field.fill(API_CLOSED);
  await page.getByRole("button", { name: "Continue" }).click();
  await page.getByText("127.0.0.1:5282 doesn't allow this site yet. Add this to its quark.toml, then try again.").waitFor();
  assert.equal(await page.getByLabel("Config to add").textContent(), `[dashboard]\norigins = ["${OPEN}"]`);
  await page.getByRole("button", { name: "Change" }).click();
  await page.getByLabel("Server").fill("http://127.0.0.1:5299");
  await page.getByRole("button", { name: "Continue" }).click();
  await page.getByText("Couldn't reach 127.0.0.1:5299. Check the address and that the server is online.").waitFor();
  await page.getByRole("button", { name: "Change" }).click();
  await page.getByLabel("Server").fill(API);
  await page.getByRole("button", { name: "Continue" }).click();
  await page.getByLabel("Chat address").fill("luke");
  await page.getByLabel("Password", { exact: true }).fill("correct horse");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { level: 1, name: /need you|working/ }).waitFor();
  assert.equal(await page.evaluate(() => localStorage.getItem("quark.server")), API);
});

await browser.close();
stopAll();
for (const d of ["dist-e2e-hosted", "dist-e2e-open"]) rmSync(path.join(WEB, d), { recursive: true, force: true });

const failed = results.filter((r) => !r.ok);
writeFileSync(path.join(REPORT, "results.json"), JSON.stringify(results, null, 2));
process.stdout.write(`\n${results.length - failed.length} passed, ${failed.length} failed. Report: e2e/report/results.json\n`);
process.exit(failed.length ? 1 : 0);
