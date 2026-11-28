import { mkdirSync, rmSync } from "node:fs";
import path from "node:path";
import { WEB, build, control, mockServer, playwright, preview, stopAll } from "./lib.mjs";

/** Every screen at phone and desktop width, light and dark, at 2x: node e2e/shots.mjs [out dir]. */
const OUT = process.argv[2] ?? "/home/user/quark-shots";
const EMBED = "http://localhost:4174";
const APP = `${EMBED}/dashboard`;
const OPEN = "http://localhost:4176";
mkdirSync(OUT, { recursive: true });

build({ QUARK_DASHBOARD_MODE: "embedded", VITE_QUARK_URL: "" }, "dist");
build({ QUARK_DASHBOARD_MODE: "hosted", VITE_QUARK_URL: "" }, "dist-e2e-open");
await Promise.all([
  preview({ port: 4174, env: { QUARK_MOCK: "1", VITE_QUARK_URL: "" } }),
  preview({ port: 4176, outDir: "dist-e2e-open", env: { QUARK_MOCK: "0", QUARK_DASHBOARD_MODE: "hosted", VITE_QUARK_URL: "" } }),
  mockServer({ port: 5282, origins: [] }),
]);

const { chromium } = playwright();
const browser = await chromium.launch();

async function signIn(page, jid, password) {
  await page.goto(`${APP}/sign-in`);
  await page.getByLabel("Chat address").fill(jid);
  await page.getByLabel("Password", { exact: true }).fill(password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await page.getByRole("heading", { level: 1 }).waitFor();
}

for (const width of [390, 1440]) {
  for (const scheme of ["light", "dark"]) {
    const ctx = await browser.newContext({ viewport: { width, height: width < 600 ? 844 : 960 }, deviceScaleFactor: 2, colorScheme: scheme, reducedMotion: "no-preference" });
    const page = await ctx.newPage();
    const shot = async (name, full = true) => {
      await page.waitForTimeout(450);
      await page.screenshot({ path: path.join(OUT, `${name}-${width}-${scheme}.png`), fullPage: full });
    };
    const go = async (p) => {
      await page.goto(`${APP}${p}`);
      await page.getByRole("heading", { level: 1 }).first().waitFor();
    };

    await control(EMBED, "reset");
    await page.goto(`${APP}/sign-in`);
    await page.getByLabel("Chat address").waitFor();
    await page.waitForTimeout(1200);
    await shot("01-sign-in", false);
    await page.getByLabel("Chat address").fill("luke");
    for (let i = 0; i < 6; i++) {
      await page.getByLabel("Password", { exact: true }).fill("wrong");
      const r = page.waitForResponse((x) => x.url().endsWith("/api/session"));
      await page.getByRole("button", { name: "Sign in" }).click();
      await r;
    }
    await shot("02-sign-in-limited", false);

    await control(EMBED, "reset");
    await signIn(page, "luke", "correct horse");
    await page.getByText("per second").waitFor({ timeout: 15_000 });
    await page.waitForTimeout(12_000);
    await shot("03-overview");
    await page.getByRole("button", { name: "Install update" }).click();
    await page.getByRole("dialog").waitFor();
    await shot("04-update-dialog", false);
    await page.keyboard.press("Escape");

    await go("/people");
    await shot("05-people");
    await page.getByRole("button", { name: /^grandma/ }).click();
    await shot("06-person-open");
    await go("/people/invites");
    await shot("07-invites");
    await page.getByRole("button", { name: "New invite" }).first().click();
    await page.getByLabel("Name").fill("zoe");
    await shot("08-invite-new", false);
    await page.getByRole("button", { name: "Make invite" }).click();
    await page.getByRole("img", { name: "QR code for the invite link" }).waitFor();
    await shot("09-invite-ready", false);
    await page.keyboard.press("Escape");

    await go("/groups");
    await shot("10-groups");
    await go("/settings");
    await shot("11-settings");
    await page.getByRole("button", { name: "Edit quark.toml" }).click();
    const editor = page.locator("textarea").last();
    await editor.waitFor();
    await editor.press("ControlOrMeta+End");
    await editor.evaluate((el) => el.scrollIntoView({ block: "center" }));
    await editor.type('\nchannel = "edge');
    await page.getByText(/^Line \d+:/).waitFor();
    await shot("12-settings-config", false);
    await go("/account");
    await shot("13-account-admin");

    await control(EMBED, "reset", { scenario: "many" });
    await signIn(page, "luke", "correct horse");
    await go("/people");
    await page.getByLabel("Search people").fill("ada");
    await page.waitForTimeout(300);
    await shot("14-people-many-search", false);
    await page.getByLabel("Search people").fill("");
    await shot("15-people-many", false);

    await control(EMBED, "reset", { scenario: "first-run" });
    await signIn(page, "luke", "correct horse");
    await page.waitForTimeout(800);
    await shot("16-overview-first-run");
    await go("/groups");
    await shot("17-groups-empty");
    await go("/people/invites");
    await shot("18-invites-empty");

    await control(EMBED, "reset", { scenario: "multi" });
    await signIn(page, "luke", "correct horse");
    await shot("19-overview-two-domains");

    await control(EMBED, "reset");
    await signIn(page, "sam", "sam password");
    await shot("20-account-member");

    await page.goto(`${OPEN}/sign-in`);
    await page.getByLabel("Server").waitFor();
    await page.waitForTimeout(900);
    await shot("21-hosted-server", false);
    await page.getByLabel("Server").fill("http://127.0.0.1:5282");
    await page.getByRole("button", { name: "Continue" }).click();
    await page.getByText(/doesn't allow this site yet/).waitFor();
    await shot("22-hosted-blocked", false);
    await ctx.close();
    process.stdout.write(`${width} ${scheme} done\n`);
  }
}

await browser.close();
stopAll();
rmSync(path.join(WEB, "dist-e2e-open"), { recursive: true, force: true });
