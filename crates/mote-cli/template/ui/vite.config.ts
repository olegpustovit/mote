import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react()],
  build: { modulePreload: { polyfill: false } },
  // `bun run dev` serves the UI with reloading and sends API calls to the running app.
  server: { proxy: { "/api": "http://127.0.0.1:8080" } },
});
