import { defineConfig } from "vitest/config";

export default defineConfig({
  clearScreen: false,
  server: { port: 1420, strictPort: true, host: "127.0.0.1" },
  build: { target: "es2023" },
  test: { environment: "happy-dom", include: ["test/**/*.test.ts"] },
});
