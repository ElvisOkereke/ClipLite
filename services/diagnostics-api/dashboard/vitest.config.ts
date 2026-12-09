import { defineConfig } from "vitest/config";

// The tests cover pure TS helpers (no DOM, no JSX).
export default defineConfig({
  test: { include: ["src/**/*.test.ts"], env: { TZ: "UTC" } },
});
