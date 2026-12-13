import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { defineConfig, type Plugin } from "vite";

const VIRTUAL_PREVIEW_PLUGIN_ID = "virtual:artifact-preview-source";
const RESOLVED_VIRTUAL_ID = "\0" + VIRTUAL_PREVIEW_PLUGIN_ID;

function readPreviewPluginSource(): string {
  const tsPath = resolve(import.meta.dirname, "../../plugins/artifact-preview/web/client.ts");
  if (!existsSync(tsPath)) return "";
  try {
    // Prefer already transpiled JS when packaged, otherwise skip embedding raw TS.
    const zipPath = resolve(import.meta.dirname, "../../target/plugins/artifact-preview.zip");
    if (!existsSync(zipPath)) return "";
    // Lazy import fflate (already in package.json dependencies).
    return zipPath;
  } catch {
    return "";
  }
}

function previewVirtualPlugin(): Plugin {
  return {
    name: "polaris-preview-plugin-source",
    resolveId(id) {
      if (id === VIRTUAL_PREVIEW_PLUGIN_ID) return RESOLVED_VIRTUAL_ID;
      return null;
    },
    async load(id) {
      if (id !== RESOLVED_VIRTUAL_ID) return null;
      const zipPath = readPreviewPluginSource();
      if (!zipPath) return "export default '';";
      const { unzipSync } = await import("fflate");
      const files = unzipSync(new Uint8Array(readFileSync(zipPath)));
      const clientBytes = files["client.js"];
      if (!clientBytes) return "export default '';";
      const source = new TextDecoder().decode(clientBytes);
      return `export default ${JSON.stringify(source)};`;
    },
  };
}

/** Inline all emitted JS and CSS into a single self-contained polaris-preview.html. */
function singleFilePreviewPlugin(): Plugin {
  return {
    name: "polaris-single-file-preview",
    enforce: "post",
    generateBundle(_options, bundle) {
      const htmlKey = Object.keys(bundle).find((name) => name.endsWith(".html"));
      if (!htmlKey) return;
      const htmlAsset = bundle[htmlKey];
      if (htmlAsset.type !== "asset" || typeof htmlAsset.source !== "string") return;

      let html = htmlAsset.source;
      const inlineCss: string[] = [];
      const inlineJs: string[] = [];

      for (const [fileName, item] of Object.entries(bundle)) {
        if (fileName === htmlKey) continue;
        if (item.type === "asset" && fileName.endsWith(".css") && typeof item.source === "string") {
          inlineCss.push(item.source);
          delete bundle[fileName];
        } else if (item.type === "chunk" && fileName.endsWith(".js")) {
          inlineJs.push(item.code);
          delete bundle[fileName];
        }
      }

      // Remove external stylesheet/script tags referencing inlined assets.
      html = html
        .replace(/<link\b[^>]*rel=["']stylesheet["'][^>]*>/gi, "")
        .replace(/<link\b[^>]*rel=["']modulepreload["'][^>]*>/gi, "")
        .replace(/<script\b[^>]*type=["']module["'][^>]*src=["'][^"']+["'][^>]*>\s*<\/script>/gi, "");

      const styleTag = inlineCss.length ? `<style>${inlineCss.join("\n")}</style>` : "";
      const escapedJs = inlineJs.join("\n").replace(/<\/script/gi, "<\\/script");
      const scriptTag = escapedJs ? `<script type="module">${escapedJs}</script>` : "";

      html = html.replace("</head>", () => `${styleTag}\n</head>`);
      html = html.replace("</body>", () => `${scriptTag}\n</body>`);

      delete bundle[htmlKey];
      this.emitFile({
        type: "asset",
        fileName: "polaris-preview.html",
        source: html,
      });
    },
  };
}

const outDir = process.env.POLARIS_PREVIEW_OUT
  ? resolve(process.env.POLARIS_PREVIEW_OUT)
  : resolve(import.meta.dirname, "dist-preview");

export default defineConfig({
  plugins: [svelte(), previewVirtualPlugin(), singleFilePreviewPlugin()],
  base: "./",
  build: {
    outDir,
    emptyOutDir: false,
    target: "es2022",
    cssCodeSplit: false,
    assetsInlineLimit: 10_000_000,
    rollupOptions: {
      input: resolve(import.meta.dirname, "preview.html"),
      output: {
        codeSplitting: false,
      },
    },
  },
});
