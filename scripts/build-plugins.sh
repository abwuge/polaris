#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ $# -eq 0 ]]; then
  set -- chatgpt-subscription local-memory-embeddings webrtc-remote-connection
fi

build=()
for plugin in "$@"; do
  case "$plugin" in
    chatgpt-subscription|local-memory-embeddings) ;;
    webrtc-remote-connection)
      build+=(--bin polaris-p2p --features polaris-webrtc-remote-connection/transport)
      if [[ ! -f web/polaris-app/node_modules/typescript/lib/typescript.js ]]; then
        npm ci --prefix web/polaris-app
      fi
      ;;
    *) echo "Unknown plugin: $plugin" >&2; exit 2 ;;
  esac
  build+=(-p "polaris-$plugin" --bin "polaris-$plugin")
done
cargo build --release --locked "${build[@]}"

for plugin in "$@"; do
  binary="polaris-$plugin"
  output="target/plugins/$plugin"
  mkdir -p "$output"
  install -m 644 "plugins/$plugin/plugin.json" "$output/plugin.json"
  if [[ -f "target/release/$binary.exe" ]]; then
    install -m 755 "target/release/$binary.exe" "$output/worker.exe"
  else
    install -m 755 "target/release/$binary" "$output/worker"
  fi
  if [[ "$plugin" == "webrtc-remote-connection" ]]; then
    relay=polaris-p2p
    if [[ -f "target/release/$relay.exe" ]]; then relay="$relay.exe"; fi
    install -m 755 "target/release/$relay" "$output/$relay"
    node --input-type=module - "$output" <<'JS'
import { readFileSync, writeFileSync } from "node:fs";
import ts from "./web/polaris-app/node_modules/typescript/lib/typescript.js";
const source = readFileSync("plugins/webrtc-remote-connection/web/transport.ts", "utf8");
const result = ts.transpileModule(source, { compilerOptions: {
  target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ES2022,
} });
writeFileSync(process.argv[2] + "/transport.js", result.outputText);
JS
  fi
  echo "$output"
done
