import assert from "node:assert/strict";
import { rmSync } from "node:fs";
import path from "node:path";
import { WEB, build, playwright, preview, stopAll } from "./lib.mjs";

/**
 * The same flows against a real Quark built with this dashboard inside (QUARK_WEB_DIST=web/dist):
 *   QUARK_URL=http://localhost:15280 node e2e/real.mjs
 * The server needs admin luke / "correct horse", member sam / "sam password", and
 * http://localhost:4175 in dashboard.origins for the hosted check.
 */
const SERVER = process.env.QUARK_URL ?? "http://localhost:15280";
const APP = `${SERVER}/dashboard`;
const HOSTED = "http://localhost:4175";

build({ VITE_QUARK_URL: SERVER.replace("localhost", "127.0.0.1") }, "dist-e2e-real");
await preview({ port: 4175, outDir: "dist-e2e-real", env: { QUARK_MOCK: "0", VITE_QUARK_URL: SERVER } });

const { chromium } = playwright();
const browser = await chromium.launch();
let failed = 0;
let passed = 0;

async function test(name, fn) {
  const ctx = await browser.newContext({ viewport: { width: 1280, height: 900 } });
  const page = await ctx.newPage();
  const errors = [];
  page.on("console", (m) => m.type() === "error" && !/status of 40[13]|status of 429/.test(m.text()) && errors.push(m.text()));
  page.on("pageerror", (e) => errors.push(e.message));
  await page.addInitScript(() => document.addEventListener("securitypolicyviolation", (e) => console.error(`CSP ${e.violatedDirective} ${e.blockedURI}`)));
  try {
    await fn(page);
    assert.deepEqual(errors, []);
    passed++;
    process.stdout.write(`  ok    ${name}\n`);
  } catch (e) {
    failed++;
    await page.screenshot({ path: path.join(WEB, "e2e", "report", `real-${name.replace(/\W+/g, "-")}.png`), fullPage: true }).catch(() => {});
    process.stdout.write(`  FAIL  ${name}\n${e.message}\n`);
  } finally {
    await ctx.close();
  }
}

async function signIn(page, jid, password, base = APP) {
  await page.goto(`${base}/sign-in`);
  await page.getByLabel("Chat address").fill(jid);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.waitForURL((u) => !u.pathname.endsWith("/sign-in"));
  await page.getByRole("heading", { level: 1 }).first().waitFor();
}

await test("admin overview loads under the server's CSP", async (page) => {
  await page.goto(`${APP}/groups`);
  await page.waitForURL(/sign-in\?next=%2Fgroups/);
  await page.getByLabel("Chat address").fill("luke");
  await page.getByLabel("Password", { exact: true }).fill("correct horse");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.waitForURL(/\/groups$/);
  await page.goto(`${APP}/`);
  await page.getByRole("heading", { level: 1, name: /need|working/ }).waitFor();
  await page.getByText("per second").waitFor({ timeout: 15_000 });
});

await test("wrong password gets the generic answer", async (page) => {
  await page.goto(`${APP}/sign-in`);
  await page.getByLabel("Chat address").fill("luke");
  await page.getByLabel("Password", { exact: true }).fill("nope");
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByText("That name and password don't match.").waitFor();
});

await test("a setting applies live and survives a reload", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/settings#push`);
  const push = page.getByRole("switch", { name: "Notifications when the app is closed" });
  await push.waitFor();
  const before = await push.getAttribute("aria-checked");
  await push.click();
  await page.waitForTimeout(600);
  await page.reload();
  await push.waitFor();
  assert.notEqual(await push.getAttribute("aria-checked"), before);
  await push.click();
  await page.waitForTimeout(600);
});

await test("invite made, shown and revoked", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/people/invites`);
  await page.getByRole("button", { name: "New invite" }).first().click();
  await page.getByRole("button", { name: "Make invite" }).click();
  await page.getByRole("img", { name: "QR code for the invite link" }).waitFor();
  await page.getByRole("button", { name: "Done" }).click();
  const revoke = page.getByRole("button", { name: "Revoke invite" }).first();
  await revoke.click();
  await page.getByRole("dialog").getByRole("button", { name: "Revoke invite" }).click();
  await page.getByText("Invite revoked").first().waitFor();
});

await test("account added and deleted by holding", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/people`);
  await page.getByRole("button", { name: "Add account" }).first().click();
  await page.getByLabel("Name").fill("tmpuser");
  await page.getByRole("button", { name: "Make one" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Add account" }).click();
  await page.getByText("Added tmpuser@").first().waitFor();
  await page.getByRole("button", { name: "Actions for tmpuser" }).click();
  await page.getByRole("menuitem", { name: "Delete account" }).click();
  const hold = page.getByRole("button", { name: "Hold to delete" });
  const box = await hold.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.waitForTimeout(1700);
  await page.mouse.up();
  await page.getByText("Deleted tmpuser").first().waitFor();
});

await test("group made and deleted", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/groups`);
  const make = page.getByRole("button", { name: "New group" }).first();
  if (!(await make.count())) return;
  await make.click();
  await page.getByLabel("Name").fill("E2E Room");
  await page.getByRole("button", { name: "Make group" }).click();
  await page.getByText(/^Made e2e-room@/).first().waitFor();
  await page.getByRole("button", { name: "Delete E2E Room" }).click();
  const hold = page.getByRole("button", { name: "Hold to delete" });
  const box = await hold.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await page.waitForTimeout(1700);
  await page.mouse.up();
  await page.getByText("Group deleted").first().waitFor();
});

await test("config file checks before saving", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/settings#config`);
  await page.getByRole("button", { name: "Edit quark.toml" }).click();
  const editor = page.locator("textarea").last();
  await editor.waitFor();
  await editor.press("ControlOrMeta+End");
  await editor.type('\nbroken = "');
  await page.getByText(/^Line \d+/).first().waitFor();
  assert.equal(await page.getByRole("button", { name: "Save and reload" }).isDisabled(), true);
});

await test("member sees only their account and is refused admin commands", async (page) => {
  await signIn(page, "sam", "sam password");
  await page.waitForURL(/\/account$/);
  await page.goto(`${APP}/settings`);
  await page.waitForURL(/\/account$/);
  const status = await page.evaluate(async () => (await fetch("/dashboard/api/call", { method: "POST", headers: { "content-type": "application/json", "x-quark-dashboard": "1" }, body: JSON.stringify({ cmd: "snapshot", args: {} }) })).status);
  assert.equal(status, 403);
  await page.getByRole("heading", { name: "Dashboard sessions" }).waitFor();
});

await test("a session ended elsewhere sends the page to sign-in", async (page) => {
  await signIn(page, "luke", "correct horse");
  await page.goto(`${APP}/people`);
  await page.getByRole("heading", { level: 1 }).waitFor();
  await page.evaluate(async () => fetch("/dashboard/api/session", { method: "DELETE", headers: { "x-quark-dashboard": "1" } }));
  await page.waitForURL(/\/sign-in\?next=%2Fpeople&expired=1$/, { timeout: 12_000 });
});

await test("hosted build signs in with a bearer token", async (page) => {
  await page.goto(`${HOSTED}/sign-in`);
  await signIn(page, "luke", "correct horse", HOSTED);
  assert.ok(await page.evaluate(() => sessionStorage.getItem("quark.token")));
});

await browser.close();
stopAll();
rmSync(path.join(WEB, "dist-e2e-real"), { recursive: true, force: true });
process.stdout.write(`\n${passed} passed, ${failed} failed against ${SERVER}\n`);
process.exit(failed ? 1 : 0);
