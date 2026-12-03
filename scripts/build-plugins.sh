#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ $# -eq 0 ]]; then
  set --
  for spec in plugins/*/package-spec.json; do
    [[ -f "$spec" ]] || continue
    plugin_dir="$(dirname "$spec")"
    set -- "$@" "${plugin_dir##*/}"
  done
fi
[[ $# -gt 0 ]] || { echo "No plugins found" >&2; exit 1; }

if [[ ! -f scripts/plugin-packager/node_modules/typescript/lib/typescript.js ||
      ! -f scripts/plugin-packager/node_modules/fflate/package.json ]]; then
  npm ci --prefix scripts/plugin-packager --ignore-scripts
fi
node scripts/package-plugins.mjs "$@"
