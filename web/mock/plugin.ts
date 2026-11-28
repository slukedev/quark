import type { Plugin } from "vite";
import { createMock } from "./handler.ts";

/** The server's own headers for the embedded dashboard, so dev and preview run under the policy Quark sends. */
const EMBEDDED_HEADERS = {
  "content-security-policy": "default-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'",
  "x-content-type-options": "nosniff",
  "referrer-policy": "no-referrer",
};

export function mockQuark(enabled: boolean): Plugin {
  const mock = createMock({ origins: [] });
  const middleware = (strictHeaders: boolean) => (req: import("node:http").IncomingMessage, res: import("node:http").ServerResponse, next: () => void) => {
    if (strictHeaders && !req.url?.includes("/@") && !req.url?.includes("/__mock")) for (const [k, v] of Object.entries(EMBEDDED_HEADERS)) res.setHeader(k, v);
    mock.handle(req, res).then((done) => done || next(), next);
  };
  return {
    name: "quark-mock",
    apply: () => enabled,
    configureServer(server) {
      server.middlewares.use(middleware(false));
    },
    configurePreviewServer(server) {
      server.middlewares.use(middleware(true));
    },
  };
}
