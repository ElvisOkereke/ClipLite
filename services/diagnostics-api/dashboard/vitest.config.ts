import { defineConfig } from "vitest/config";

// Pure TS helpers, plus components rendered to static markup (no DOM needed).
export default defineConfig({
  test: { include: ["src/**/*.test.{ts,tsx}"], env: { TZ: "UTC" } },
});
