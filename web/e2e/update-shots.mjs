import { mkdirSync } from "node:fs";
import path from "node:path";
import { build, control, playwright, preview, stopAll } from "./lib.mjs";

/** The Update page in each of its states, at phone and desktop width, light and dark, at 2x: node e2e/update-shots.mjs [out dir]. */
const OUT = process.argv[2] ?? "/home/user/quark-shots";
const EMBED = "http://localhost:4175";
const APP = `${EMBED}/dashboard`;
mkdirSync(OUT, { recursive: true });

if (!process.env.NO_BUILD) build({}, "dist");
await preview({ port: 4175, env: { QUARK_MOCK: "1" } });

const { chromium } = playwright();
const browser = await chromium.launch();
const overflow = [];

for (const width of [390, 1440]) {
  for (const scheme of ["light", "dark"]) {
    const ctx = await browser.newContext({ viewport: { width, height: width < 600 ? 844 : 900 }, deviceScaleFactor: 2, colorScheme: scheme });
    const page = await ctx.newPage();
    const shot = async (name) => {
      await page.waitForTimeout(350);
      const w = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
      if (w !== 0) overflow.push(`${name}-${width}-${scheme}: ${w}px`);
      await page.screenshot({ path: path.join(OUT, `update-${name}-${width}-${scheme}.png`), fullPage: true });
    };
    const open = async (scenario) => {
      await control(EMBED, "reset");
      await control(EMBED, "update", { scenario });
      await page.goto(`${APP}/sign-in`);
      await page.getByLabel("Chat address").fill("luke");
      await page.getByLabel("Password", { exact: true }).fill("correct horse");
      await page.getByRole("button", { name: "Sign in" }).click();
      await page.getByRole("heading", { level: 1 }).waitFor();
      await page.goto(`${APP}/settings/update`);
      await page.getByRole("heading", { level: 2, name: "Settings" }).waitFor();
      await page.getByText(/Checked/).waitFor();
    };

    await open("current");
    await shot("01-up-to-date");
    await open("stable");
    await shot("02-stable");
    await open("edge");
    await page.getByRole("button", { name: /commits/ }).waitFor();
    await shot("03-edge");
    await page.getByRole("button", { name: "Update now" }).click();
    await page.getByText(/Downloading, [3-9]\d%/).waitFor();
    await shot("04-downloading");
    await page.getByText(/Restarting/).waitFor({ timeout: 8000 });
    await shot("05-restarting");
    await page.getByText(/Back online on/).waitFor({ timeout: 15000 });
    await shot("06-done");
    await open("failing");
    await page.getByRole("button", { name: "Update now" }).click();
    await page.getByText(/checksum/).first().waitFor({ timeout: 8000 });
    await shot("07-failed");
    await open("container");
    await shot("08-container");
    await ctx.close();
  }
}

await browser.close();
stopAll();
process.stdout.write(overflow.length ? `horizontal overflow:\n${overflow.join("\n")}\n` : "no horizontal overflow\n");
