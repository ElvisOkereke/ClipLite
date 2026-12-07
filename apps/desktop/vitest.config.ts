import { defineConfig } from "vitest/config";

// Tests are pure TS (no JSX), so the app's Vite plugins aren't needed here.
// A fixed non-UTC zone (+05:30, no DST) makes UTC -> local conversions
// testable with known answers.
export default defineConfig({
  test: { env: { TZ: "Asia/Kolkata" } },
});
