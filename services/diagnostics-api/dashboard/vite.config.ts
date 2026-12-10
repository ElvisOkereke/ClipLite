import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Served by the Axum service from dist/ (index.html, assets/, favicon.svg).
// `npm run dev` proxies the API and auth routes to a local server on :8080.
export default defineConfig({
  plugins: [react()],
  build: { target: "es2020", assetsDir: "assets", sourcemap: false },
  server: {
    port: 5174,
    proxy: {
      "/api": "http://localhost:8080",
      "/auth": "http://localhost:8080",
      "/privacy": "http://localhost:8080",
    },
  },
});
