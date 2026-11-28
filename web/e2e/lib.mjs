import { spawn, execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import path from "node:path";

const require = createRequire(import.meta.url);
export const WEB = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** The preinstalled Playwright, or a project-local one if there is one. */
export function playwright() {
  for (const id of ["playwright", "/opt/node-tools/node_modules/playwright"]) {
    try {
      return require(id);
    } catch {
      /* try the next */
    }
  }
  throw new Error("Playwright isn't installed.");
}

export function build(env = {}, outDir = "dist") {
  execFileSync("npx", ["vite", "build", "--outDir", outDir, "--emptyOutDir"], { cwd: WEB, env: { ...process.env, ...env }, stdio: "ignore" });
}

async function waitFor(url, ms = 20_000) {
  const until = Date.now() + ms;
  while (Date.now() < until) {
    try {
      const r = await fetch(url);
      if (r.status < 500) return;
    } catch {
      /* not up yet */
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Timed out waiting for ${url}`);
}

const children = [];
export function stopAll() {
  for (const c of children) c.kill("SIGTERM");
}
process.on("exit", stopAll);

export async function preview({ port, outDir = "dist", env = {} }) {
  const c = spawn("npx", ["vite", "preview", "--port", String(port), "--strictPort", "--bypass-lock", "--outDir", outDir], { cwd: WEB, env: { ...process.env, ...env }, stdio: "ignore" });
  children.push(c);
  await waitFor(`http://localhost:${port}/`);
  return c;
}

export async function mockServer({ port, origins }) {
  const c = spawn(process.execPath, ["mock/serve.ts", String(port), ...origins], { cwd: WEB, stdio: "ignore" });
  children.push(c);
  await waitFor(`http://127.0.0.1:${port}/dashboard/api/meta`);
  return c;
}

export async function control(origin, what, body = {}) {
  const r = await fetch(`${origin}/__mock/${what}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
  if (!r.ok) throw new Error(`mock ${what} failed`);
}
