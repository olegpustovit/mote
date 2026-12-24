import path from "node:path";
import babel from "@rolldown/plugin-babel";
import tailwindcss from "@tailwindcss/vite";
import { tanstackRouter } from "@tanstack/router-plugin/vite";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// `mote dev` says where the app listens.
const backend = { target: `http://${process.env.APP_LISTEN ?? "127.0.0.1:8080"}` };

export default defineConfig({
  plugins: [
    tanstackRouter({ target: "react", autoCodeSplitting: true }), // before react()
    react(),
    babel({ presets: [reactCompilerPreset()] }),
    tailwindcss(),
  ],
  resolve: { alias: { "@": path.resolve(import.meta.dirname, "src") } },
  // The manifest is for scripts/check-size.ts.
  build: { manifest: true, modulePreload: { polyfill: false } },
  server: { port: 5173, strictPort: true, proxy: { "/api": backend, "/mcp": backend } },
});
