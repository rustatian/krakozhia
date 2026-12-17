import { cpSync, mkdirSync, rmSync, writeFileSync, readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";

const ROOT = import.meta.dir;
const DIST = join(ROOT, "dist");
const ASSETS = join(DIST, "assets");

rmSync(DIST, { recursive: true, force: true });
mkdirSync(join(ASSETS, "fonts"), { recursive: true });
writeFileSync(join(DIST, ".gitkeep"), "");

function hashFile(filePath: string): string {
  return createHash("sha256").update(readFileSync(filePath)).digest("hex").slice(0, 10);
}

// 1. Lightweight global app chrome + HTMX runtime (loaded on every page, zero diff/shiki code).
const appRes = await Bun.build({
  entrypoints: [join(ROOT, "src", "app.ts")],
  outdir: ASSETS,
  naming: { entry: "[name].js" },
  target: "browser",
  format: "esm",
  minify: true,
  sourcemap: "none",
  splitting: false,
});
if (!appRes.success) {
  for (const log of appRes.logs) console.error(log);
  process.exit(1);
}

// 2. Pierre diff/tree workbench island + web worker with code splitting so Shiki
// language grammars stay out of the main island bundle and load on demand.
const islandRes = await Bun.build({
  entrypoints: [join(ROOT, "src", "diff-island.ts"), join(ROOT, "src", "diff-worker.ts")],
  outdir: ASSETS,
  naming: {
    entry: "[name].js",
    chunk: "chunks/[name]-[hash].js",
  },
  target: "browser",
  format: "esm",
  minify: true,
  sourcemap: "none",
  splitting: true,
});
if (!islandRes.success) {
  for (const log of islandRes.logs) console.error(log);
  process.exit(1);
}

// 3. On-demand Mermaid diagram island (lazy-loaded only when visible mermaid fences exist).
const mermaidRes = await Bun.build({
  entrypoints: [join(ROOT, "src", "mermaid-island.ts")],
  outdir: ASSETS,
  naming: {
    entry: "[name].js",
    chunk: "chunks/mermaid-[name]-[hash].js",
  },
  target: "browser",
  format: "esm",
  minify: true,
  sourcemap: "none",
  splitting: true,
});
if (!mermaidRes.success) {
  for (const log of mermaidRes.logs) console.error(log);
  process.exit(1);
}

const cssSrc = join(ROOT, "src/styles/app.css");
const cssDst = join(ASSETS, "app.css");
cpSync(cssSrc, cssDst);
cpSync(join(ROOT, "src/assets/fonts"), join(ASSETS, "fonts"), { recursive: true });

const appJsHash = hashFile(join(ASSETS, "app.js"));
const diffIslandHash = hashFile(join(ASSETS, "diff-island.js"));
const diffWorkerHash = hashFile(join(ASSETS, "diff-worker.js"));
const mermaidIslandHash = hashFile(join(ASSETS, "mermaid-island.js"));
const cssHash = hashFile(cssDst);

console.log(`built assets/app.js (${(readFileSync(join(ASSETS, "app.js")).byteLength / 1024).toFixed(1)} kB, ${appJsHash})`);
console.log(`built assets/diff-island.js (${(readFileSync(join(ASSETS, "diff-island.js")).byteLength / 1024).toFixed(1)} kB, ${diffIslandHash})`);
console.log(`built assets/diff-worker.js (${(readFileSync(join(ASSETS, "diff-worker.js")).byteLength / 1024).toFixed(1)} kB, ${diffWorkerHash})`);
console.log(`built assets/mermaid-island.js (${(readFileSync(join(ASSETS, "mermaid-island.js")).byteLength / 1024).toFixed(1)} kB, ${mermaidIslandHash})`);
console.log(`copied assets/app.css (${(readFileSync(cssDst).byteLength / 1024).toFixed(1)} kB, ${cssHash})`);

const manifest = {
  app_js: `/assets/app.js?v=${appJsHash}`,
  diff_island_js: `/assets/diff-island.js?v=${diffIslandHash}`,
  diff_worker_js: `/assets/diff-worker.js?v=${diffWorkerHash}`,
  mermaid_island_js: `/assets/mermaid-island.js?v=${mermaidIslandHash}`,
  app_css: `/assets/app.css?v=${cssHash}`,
};
writeFileSync(join(DIST, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
console.log("wrote dist/manifest.json", manifest);
