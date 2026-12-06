#!/usr/bin/env python3
"""Current build graph has no optional plugin roots or plugin-to-runtime business dependencies."""
import json
import pathlib
import re
import subprocess
ROOT = pathlib.Path(__file__).resolve().parents[1]

def metadata(manifest):
    return json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1", "--manifest-path", str(manifest)]))

def visit(manifest, seen):
    manifest = manifest.resolve()
    if manifest in seen:
        return
    seen.add(manifest)
    for package in metadata(manifest)["packages"]:
        if pathlib.Path(package["manifest_path"]).resolve() != manifest:
            continue
        for dep in package["dependencies"]:
            if dep.get("kind") == "dev" or not dep.get("path"):
                continue
            path = pathlib.Path(dep["path"])
            assert dep["name"] not in {"polaris-runtime", "polaris-server", "polaris-api-models", "polaris-ui", "polaris-client"}, (manifest, dep["name"])
            visit(path / "Cargo.toml", seen)

sdk = (ROOT / "crates/polaris-plugin-sdk/src/plugin_io.rs").read_text()
version = int(re.search(r"^pub const VERSION: u32 = (\d+);$", sdk, re.M).group(1))
core = metadata(ROOT / "Cargo.toml")
assert all(not pathlib.Path(p["manifest_path"]).is_relative_to(ROOT / "plugins") for p in core["packages"])
for path in sorted((ROOT / "plugins").glob("*/Cargo.toml")):
    manifest = json.loads((path.parent / "plugin.json").read_text())
    assert manifest["version"] == version, (path.parent.name, manifest["version"], version)
    visit(path, set())
    print("independent:", path.parent.name)
