/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { mockQuark } from "./mock/plugin.ts";

export default defineConfig(({ command }) => {
  const mock = process.env.QUARK_MOCK === "1" || (command === "serve" && process.env.QUARK_MOCK !== "0");
  return {
    base: "/dashboard/",
    plugins: [react(), mockQuark(mock)],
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
      include: ["src/**/*.test.ts", "src/**/*.test.tsx", "mock/**/*.test.ts"],
    },
  };
});
