import fs from "node:fs";
import path from "node:path";
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

function keepDistGitkeep() {
  return {
    name: "keep-dist-gitkeep",
    closeBundle() {
      const distDir = path.resolve(import.meta.dirname, "dist");
      fs.mkdirSync(distDir, { recursive: true });
      fs.writeFileSync(path.join(distDir, ".gitkeep"), "");
    },
  };
}

export default defineConfig({
  base: "/",
  plugins: [react(), tailwindcss(), keepDistGitkeep()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
  server: {
    proxy: {
      "/ui/api": {
        target: process.env.KRAKOZHIA_DEV_API || "http://127.0.0.1:8080",
        changeOrigin: true,
      },
      "/reviews/api": {
        target: process.env.KRAKOZHIA_DEV_API || "http://127.0.0.1:8080",
        changeOrigin: true,
      },
      "/tutorials/api": {
        target: process.env.KRAKOZHIA_DEV_API || "http://127.0.0.1:8080",
        changeOrigin: true,
      },
    },
  },
});
