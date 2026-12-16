import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import { viteSingleFile } from "vite-plugin-singlefile";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const cargoToml = fs.readFileSync(path.resolve(__dirname, "../Cargo.toml"), "utf8");
const cargoVersionMatch = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);
const cargoRepoMatch = cargoToml.match(/^repository\s*=\s*"([^"]+)"/m);
const CARGO_VERSION = cargoVersionMatch ? cargoVersionMatch[1] : "";
const CARGO_REPO_URL = cargoRepoMatch ? cargoRepoMatch[1].replace(/\/+$/, "") : "";
const CARGO_IMAGE_REPO = CARGO_REPO_URL
  ? "ghcr.io/" + CARGO_REPO_URL.replace(/^https?:\/\/github\.com\//i, "").toLowerCase()
  : "";

export default defineConfig({
  define: {
    __CARGO_VERSION__: JSON.stringify(CARGO_VERSION),
    __CARGO_REPO_URL__: JSON.stringify(CARGO_REPO_URL),
    __CARGO_IMAGE_REPO__: JSON.stringify(CARGO_IMAGE_REPO),
  },
  plugins: [vue(), viteSingleFile()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "es2020",
    cssCodeSplit: false,
    assetsInlineLimit: 100000000,
    rollupOptions: {
      output: {
        inlineDynamicImports: true,
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      "/ops": "http://127.0.0.1:18788",
      "/healthz": "http://127.0.0.1:18787",
    },
  },
});
