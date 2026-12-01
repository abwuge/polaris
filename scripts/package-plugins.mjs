import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const root = fileURLToPath(new URL("../", import.meta.url));
const require = createRequire(new URL("../web/polaris-app/package.json", import.meta.url));
const { zipSync } = require("fflate");
const ts = require("typescript");
const ids = process.argv.slice(2);
const extension = process.platform === "win32" ? ".exe" : "";

const target = join(root, "target");
const output = join(target, "plugins");
mkdirSync(output, { recursive: true });

function binary(name) {
  return [readFileSync(join(target, "release", name + extension)), {
    os: 3,
    attrs: (0o100755 << 16) >>> 0,
  }];
}

for (const id of ids) {
  if (!/^[a-z0-9-]+$/.test(id)) throw new Error("Invalid plugin name");
  const source = join(root, "plugins", id);
  const manifest = readFileSync(join(source, "plugin.json"));
  const files = {
    "plugin.json": manifest,
    ["worker" + extension]: binary("polaris-" + id),
  };
  if (JSON.parse(manifest.toString("utf8")).kind === "transport") {
    const code = readFileSync(join(source, "web", "transport.ts"), "utf8");
    const { outputText } = ts.transpileModule(code, {
      compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ES2022 },
    });
    files["transport.js"] = Buffer.from(outputText, "utf8");
    files["polaris-p2p" + extension] = binary("polaris-p2p");
  }
  const archive = zipSync(files, { level: 3 });
  if (archive.byteLength > 128 * 1024 * 1024) throw new Error("Plugin archive exceeds 128 MB");
  const path = join(output, id + ".zip");
  writeFileSync(path, archive);
  console.log(path);
}
