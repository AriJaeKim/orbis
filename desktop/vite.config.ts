import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The port tauri.conf.json's devUrl names; strict so a busy port fails instead of drifting.
const DEV_PORT = 1420;

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { host: "localhost", port: DEV_PORT, strictPort: true, watch: { ignored: ["**/src-tauri/**"] } },
  build: { target: ["es2021", "safari14"], outDir: "dist", emptyOutDir: true },
  test: { environment: "node", include: ["src/**/*.test.{ts,tsx}"] },
});
