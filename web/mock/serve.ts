import { createServer } from "node:http";
import { createMock } from "./handler.ts";

/** A standalone mock Quark for the hosted (cross-origin) dashboard: node mock/serve.ts <port> <allowed origin>... */
const port = Number(process.argv[2] ?? 5281);
const origins = process.argv.slice(3);
const mock = createMock({ origins });
createServer((req, res) => {
  mock.handle(req, res).then((done) => {
    if (!done) {
      res.writeHead(404);
      res.end();
    }
  });
}).listen(port, "127.0.0.1", () => {
  process.stdout.write(`mock quark on http://127.0.0.1:${port} for ${origins.join(", ") || "no other origins"}\n`);
});
