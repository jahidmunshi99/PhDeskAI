import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  // Tauri drives this server: fixed port, fail rather than move.
  server: { port: 5284, strictPort: true },
  clearScreen: false,
  build: { target: "es2021", sourcemap: false, chunkSizeWarningLimit: 1500 },
});
