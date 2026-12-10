import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Tauri loads the production build from `dist`; the dev server is pinned to
// 1420 so tauri.conf.json's devUrl stays stable.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: "localhost",
  },
  envPrefix: ["VITE_"],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "es2021",
  },
});
