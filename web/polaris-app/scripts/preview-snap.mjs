#!/usr/bin/env node
/**
 * Capture multi-scene / multi-theme / multi-viewport screenshots from the real
 * Polaris preview bundle without writing throwaway Playwright scripts.
 *
 * Usage:
 *   npm run --prefix web/polaris-app preview:snap -- \
 *     --scenes workspace,settings,memory \
 *     --themes dark,light \
 *     --viewports desktop,mobile \
 *     --out /path/to/output
 */
import { createServer } from "node:http";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve, join } from "node:path";
import { spawnSync } from "node:child_process";
import { chromium } from "@playwright/test";

const VIEWPORTS = {
  desktop: { width: 1366, height: 860 },
  mobile: { width: 390, height: 844 },
};

const callerCwd = process.env.INIT_CWD || process.cwd();

function parseArgs(argv) {
  const opts = {
    scenes: ["launchpad", "workspace", "memory", "todos", "settings"],
    themes: ["dark"],
    viewports: ["desktop"],
    tab: "execution",
    out: resolve(import.meta.dirname, "../dist-preview/snaps"),
    bundle: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const next = argv[i + 1];
    if (arg === "--scenes" && next) {
      opts.scenes = next.split(",").map((s) => s.trim()).filter(Boolean);
      i++;
    } else if (arg === "--themes" && next) {
      opts.themes = next.split(",").map((s) => s.trim()).filter(Boolean);
      i++;
    } else if (arg === "--viewports" && next) {
      opts.viewports = next.split(",").map((s) => s.trim()).filter(Boolean);
      i++;
    } else if (arg === "--tab" && next) {
      opts.tab = next.trim();
      i++;
    } else if (arg === "--out" && next) {
      opts.out = resolve(callerCwd, next);
      i++;
    } else if (arg === "--bundle" && next) {
      opts.bundle = resolve(callerCwd, next);
      i++;
    }
  }
  return opts;
}

const appDir = resolve(import.meta.dirname, "..");
const opts = parseArgs(process.argv.slice(2));
mkdirSync(opts.out, { recursive: true });

let bundlePath = opts.bundle;
if (!bundlePath) {
  const buildDir = resolve(appDir, "dist-preview");
  const build = spawnSync("npm", ["run", "preview:bundle"], {
    cwd: appDir,
    env: { ...process.env, POLARIS_PREVIEW_OUT: buildDir },
    stdio: "inherit",
  });
  if (build.status !== 0) process.exit(build.status ?? 1);
  bundlePath = join(buildDir, "polaris-preview.html");
}

const html = readFileSync(bundlePath, "utf8");

const server = createServer((_req, res) => {
  res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
  res.end(html);
});

await new Promise((resolveListen) => server.listen(0, "127.0.0.1", resolveListen));
const address = server.address();
const port = typeof address === "object" && address ? address.port : 0;
const baseUrl = `http://127.0.0.1:${port}/polaris-preview.html`;

const browser = await chromium.launch();
const generated = [];

try {
  for (const vpName of opts.viewports) {
    const vp = VIEWPORTS[vpName] ?? VIEWPORTS.desktop;
    const context = await browser.newContext({ viewport: vp, deviceScaleFactor: 2 });
    const page = await context.newPage();
    for (const theme of opts.themes) {
      for (const scene of opts.scenes) {
        const url = `${baseUrl}?scene=${encodeURIComponent(scene)}&theme=${encodeURIComponent(theme)}&tab=${encodeURIComponent(opts.tab)}&bar=0`;
        await page.goto(url, { waitUntil: "networkidle" });
        await page.waitForTimeout(350);
        const fileName = `${scene}-${theme}-${vpName}.png`;
        const filePath = join(opts.out, fileName);
        await page.screenshot({ path: filePath, fullPage: false });
        generated.push(filePath);
        console.log(filePath);
      }
    }
    await context.close();
  }
} finally {
  await browser.close();
  server.close();
}

const manifestPath = join(opts.out, "snaps.json");
writeFileSync(manifestPath, JSON.stringify({ bundle: bundlePath, files: generated }, null, 2) + "\n");
