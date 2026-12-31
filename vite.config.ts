import { defineConfig } from "vite";

// Tauri attend un port fixe en dev et sert le dossier dist en prod.
export default defineConfig({
  clearScreen: false,
  server: { port: 1420, strictPort: true },
  build: { target: "safari16", outDir: "dist", emptyOutDir: true },
});
