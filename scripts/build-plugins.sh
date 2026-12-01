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
      ;;
    *) echo "Unknown plugin: $plugin" >&2; exit 2 ;;
  esac
  build+=(-p "polaris-$plugin" --bin "polaris-$plugin")
done
cargo build --release --locked "${build[@]}"

if [[ ! -f web/polaris-app/node_modules/typescript/lib/typescript.js ||
      ! -f web/polaris-app/node_modules/fflate/package.json ]]; then
  npm ci --prefix web/polaris-app
fi
node scripts/package-plugins.mjs "$@"
