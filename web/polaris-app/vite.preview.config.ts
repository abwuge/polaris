import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import ts from "typescript";
import { defineConfig, type Plugin } from "vite";

import { previewArtifacts } from "./src/preview/artifact-fixtures.ts";

const VIRTUAL_PREVIEW_PLUGIN_ID = "virtual:artifact-preview-source";
const RESOLVED_VIRTUAL_ID = "\0" + VIRTUAL_PREVIEW_PLUGIN_ID;

function loadPreviewPluginSource(watchFile: (file: string) => void): string {
  const tsPath = resolve(import.meta.dirname, "../../plugins/artifact-preview/web/client.ts");
  if (!existsSync(tsPath)) return "";
  watchFile(tsPath);
  return ts.transpileModule(readFileSync(tsPath, "utf8"), {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ES2022 },
  }).outputText;
}

function previewVirtualPlugin(): Plugin {
  return {
    name: "polaris-preview-plugin-source",
    resolveId(id) {
      if (id === VIRTUAL_PREVIEW_PLUGIN_ID) return RESOLVED_VIRTUAL_ID;
      return null;
    },
    load(id) {
      if (id !== RESOLVED_VIRTUAL_ID) return null;
      const source = loadPreviewPluginSource((file) => this.addWatchFile(file));
      const fixtureData: Record<string, string> = {};
      const fixtureRefs = previewArtifacts.map(({ id, name, mime, ...body }) => {
        const bytes = "base64" in body ? Buffer.from(body.base64, "base64") : Buffer.from(body.text);
        fixtureData[id] = bytes.toString("base64");
        return { id, name, mime, size_bytes: bytes.length,
          sha256: createHash("sha256").update(bytes).digest("hex") };
      });
      return `export default ${JSON.stringify(source)};
export const previewArtifactData = ${JSON.stringify(fixtureData)};
export const previewArtifactRefs = ${JSON.stringify(fixtureRefs)};`;
    },
  };
}

/** Inline all emitted JS and CSS into a single self-contained polaris-preview.html. */
function singleFilePreviewPlugin(): Plugin {
  return {
    name: "polaris-single-file-preview",
    enforce: "post",
    generateBundle: {
      order: "post",
      handler(_options, bundle) {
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
    },
  };
}

const callerCwd = process.env.INIT_CWD || process.cwd();
const outDir = process.env.POLARIS_PREVIEW_OUT
  ? resolve(callerCwd, process.env.POLARIS_PREVIEW_OUT)
  : resolve(import.meta.dirname, "dist-preview");

export default defineConfig({
  plugins: [svelte(), previewVirtualPlugin(), singleFilePreviewPlugin()],
  base: "./",
  optimizeDeps: { entries: ["preview.html"] },
  build: {
    outDir,
    emptyOutDir: false,
    copyPublicDir: false,
    modulePreload: false,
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
