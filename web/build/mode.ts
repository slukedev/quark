/** How this build talks to Quark: embedded in the binary at /dashboard/, or hosted elsewhere (Vercel) against a server. */
export interface BuildMode {
  hosted: boolean;
  base: string;
  /** Origin of the server baked in with VITE_QUARK_URL, or null when people type it on the sign-in screen. */
  server: string | null;
}

export function normalizeServer(input: string): string {
  const raw = input.trim();
  if (!raw) throw new Error("VITE_QUARK_URL is empty.");
  const url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(raw) ? raw : `https://${raw}`);
  if (url.protocol !== "https:" && url.protocol !== "http:") throw new Error(`VITE_QUARK_URL must be an https address, not ${url.protocol}`);
  if (url.username || url.password) throw new Error("VITE_QUARK_URL must not contain a user name or password.");
  return url.origin;
}

export function resolveMode(env: Record<string, string | undefined>): BuildMode {
  const server = env.VITE_QUARK_URL ? normalizeServer(env.VITE_QUARK_URL) : null;
  const forced = env.QUARK_DASHBOARD_MODE;
  if (forced && forced !== "hosted" && forced !== "embedded") throw new Error('QUARK_DASHBOARD_MODE must be "hosted" or "embedded".');
  const hosted = forced ? forced === "hosted" : Boolean(server || env.VERCEL);
  if (!hosted && server) throw new Error("VITE_QUARK_URL only applies to a hosted build.");
  return { hosted, base: hosted ? "/" : "/dashboard/", server };
}

/** The meta CSP narrows the hosting platform's header policy: the browser enforces both, so connect-src ends up as the intersection. */
export function hostedCsp(server: string | null): string {
  // Without a fixed server, any https server may be typed in; local ones are allowed for trying it out on one machine.
  const connect = server ? `'self' ${server}` : "'self' https: http://localhost:* http://127.0.0.1:*";
  return [
    "default-src 'self'",
    "script-src 'self'",
    "style-src 'self'",
    "img-src 'self' data:",
    "font-src 'self'",
    `connect-src ${connect}`,
    "base-uri 'none'",
    "form-action 'none'",
    "object-src 'none'",
  ].join("; ");
}
