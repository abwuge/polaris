import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { join, resolve, relative, isAbsolute } from "node:path";
import { spawnSync } from "node:child_process";

const root = fileURLToPath(new URL("../", import.meta.url));
const sdkSource = readFileSync(join(root, "crates", "polaris-plugin-sdk", "src", "plugin_io.rs"), "utf8");
const version = sdkSource.match(/^pub const VERSION: u32 = (\d+);$/m);
if (!version) throw new Error("Missing plugin SDK protocol version");
const sdkVersion = Number(version[1]);
const require = createRequire(new URL("./plugin-packager/package.json", import.meta.url));
const { zipSync } = require("fflate");
const ts = require("typescript");
const ids = process.argv.slice(2);
const extension = process.platform === "win32" ? ".exe" : "";
const target = join(root, "target");
const output = join(target, "plugins");
mkdirSync(output, { recursive: true });

function binary(target, name) {
  return [readFileSync(join(target, "release", name + extension)), {
    os: 3, attrs: (0o100755 << 16) >>> 0,
  }];
}

function validateName(name) {
  if (typeof name !== "string" || !/^[a-z0-9-]+$/.test(name)) {
    throw new Error("Invalid plugin or binary name");
  }
  return name;
}

for (const id of ids) {
  validateName(id);
  const source = join(root, "plugins", id);
  const manifestBytes = readFileSync(join(source, "plugin.json"));
  const manifest = JSON.parse(manifestBytes.toString("utf8"));
  const spec = JSON.parse(readFileSync(join(source, "package-spec.json"), "utf8"));
  const worker = spec.worker === null ? null : validateName(spec.worker);
  const extra = (spec.extra_binaries ?? []).map(validateName);
  if (manifest.id !== id || manifest.version !== sdkVersion || manifest.browser_extension !== (spec.client !== null)) {
    throw new Error("Plugin manifest and package spec disagree");
  }
  if (worker === null && (spec.client === null || extra.length > 0)) {
    throw new Error("Browser-only plugin must declare client and no native binaries: " + id);
  }
  const files = {
    "plugin.json": manifestBytes,
  };
  if (worker !== null) {
    const args = [
      "build", "--release", "--locked", "--manifest-path", join(source, "Cargo.toml"),
      "--target-dir", target,
      ...[worker, ...extra].flatMap((name) => ["--bin", name]),
    ];
    if (spec.features?.length) args.push("--features", spec.features.join(","));
    const build = spawnSync("cargo", args, { cwd: root, stdio: "inherit" });
    if (build.status !== 0) throw new Error("Plugin build failed: " + id);
    files["worker" + extension] = binary(target, worker);
    for (const name of extra) {
      if (name === "worker") throw new Error("Reserved binary name");
      files[name + extension] = binary(target, name);
    }
  }
  if (spec.client !== null) {
    const path = resolve(source, spec.client);
    const rel = relative(source, path);
    if (rel.startsWith("..") || isAbsolute(rel)) throw new Error("Client module outside plugin");
    const code = readFileSync(path, "utf8");
    const { outputText } = ts.transpileModule(code, {
      compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ES2022 },
    });
    files["client.js"] = Buffer.from(outputText, "utf8");
  }
  const archive = zipSync(files, { level: 3 });
  if (archive.byteLength > 128 * 1024 * 1024) throw new Error("Plugin archive exceeds 128 MB");
  const path = join(output, id + ".zip");
  writeFileSync(path, archive);
  console.log(path);
}
