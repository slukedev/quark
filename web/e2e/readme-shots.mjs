import { mkdirSync } from "node:fs";
import path from "node:path";
import { build, control, playwright, preview, stopAll } from "./lib.mjs";

/**
 * The README's screenshots, light and dark at 1440x900 and 2x: node e2e/readme-shots.mjs [out dir], then save each
 * PNG as docs/images/<name>.webp at quality 90 (Pillow: Image.open(p).save(o, "WEBP", quality=90, method=6)).
 * The mock's versions show as the current release (the Update page offers a newer Edge commit, not a made-up
 * version), and its long edge-case account name as a plain one.
 */
const OUT = process.argv[2] ?? "/home/user/quark-shots/readme";
const EMBED = "http://localhost:4176";
const APP = `${EMBED}/dashboard`;
mkdirSync(OUT, { recursive: true });

if (!process.env.NO_BUILD) build({}, "dist");
await preview({ port: 4176, env: { QUARK_MOCK: "1" } });

const { chromium } = playwright();
const browser = await chromium.launch();

for (const scheme of ["light", "dark"]) {
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2, colorScheme: scheme, reducedMotion: "no-preference" });
  const page = await ctx.newPage();
  await page.route("**/dashboard/api/**", async (route) => {
    const res = await route.fetch();
    const body = (await res.text())
      .replace(/(?<![\d.])0\.(2\.4|3\.0)(?![\d.])/g, "0.4.0")
      .replaceAll("grandma.margaret.thompson-whitfield", "margaret");
    await route.fulfill({ response: res, body });
  });
  const shot = async (name) => {
    await page.waitForTimeout(450);
    await page.screenshot({ path: path.join(OUT, `${name}-${scheme}.png`) });
  };
  const go = async (p) => {
    await page.goto(`${APP}${p}`);
    await page.getByRole("heading", { level: 1 }).first().waitFor();
  };
  const signIn = async () => {
    await page.goto(`${APP}/sign-in`);
    await page.getByLabel("Chat address").fill("luke");
    await page.getByLabel("Password", { exact: true }).fill("correct horse");
    await page.getByRole("button", { name: "Sign in" }).click();
    await page.getByRole("heading", { level: 1 }).waitFor();
  };

  await control(EMBED, "reset");
  await page.goto(`${APP}/sign-in`);
  await page.getByLabel("Chat address").waitFor();
  await page.waitForTimeout(1200);
  await shot("sign-in");

  // A healthy server: up to date, its certificate far from expiry.
  await control(EMBED, "update", { scenario: "current" });
  await control(EMBED, "cert", { days: 75 });
  await signIn();
  await page.getByText("per second").waitFor({ timeout: 15_000 });
  // Let the traffic chart fill its minute.
  await page.waitForTimeout(62_000);
  await shot("overview");

  await go("/people");
  await shot("people");
  await go("/settings");
  await shot("settings");

  await control(EMBED, "update", { scenario: "edge" });
  await page.goto(`${APP}/settings/update`);
  await page.getByRole("button", { name: /commits/ }).click();
  await page.getByText("Group chats: joins answer before history loads").waitFor();
  await shot("update");

  await ctx.close();
  process.stdout.write(`${scheme} done\n`);
}

await browser.close();
stopAll();
