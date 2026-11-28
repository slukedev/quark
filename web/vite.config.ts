/// <reference types="vitest/config" />
import { defineConfig, loadEnv } from "vite";
import react from "@vitejs/plugin-react";
import { hostedCsp, resolveMode } from "./build/mode.ts";
import { mockQuark } from "./mock/plugin.ts";

export default defineConfig(({ mode, command }) => {
  const env = { ...process.env, ...loadEnv(mode, process.cwd(), ["VITE_", "QUARK_"]) };
  const m = resolveMode(env);
  const useMock = command === "serve" && env.QUARK_MOCK !== "0" && !m.hosted;
  return {
    base: m.base,
    plugins: [
      react(),
      mockQuark(useMock || env.QUARK_MOCK === "1"),
      {
        name: "quark-hosted-csp",
        transformIndexHtml: (html) => (m.hosted ? html.replace("<!--csp-->", `<meta http-equiv="Content-Security-Policy" content="${hostedCsp(m.server)}" />`) : html.replace("<!--csp-->", "")),
      },
    ],
    define: {
      __QUARK_HOSTED__: JSON.stringify(m.hosted),
      __QUARK_SERVER__: JSON.stringify(m.server),
    },
    build: {
      outDir: "dist",
      assetsDir: "assets",
      target: "es2022",
      sourcemap: false,
      cssCodeSplit: true,
      assetsInlineLimit: 0,
    },
    preview: { port: 4174, strictPort: true },
    server: { port: 5174 },
    test: {
      environment: "jsdom",
      setupFiles: ["src/test/setup.ts"],
      include: ["src/**/*.test.ts", "src/**/*.test.tsx", "build/**/*.test.ts", "mock/**/*.test.ts"],
    },
  };
});
