#!/usr/bin/env bash
# Build the Polaris web client as a self-contained static bundle.
#
# Output: crates/polaris-web/web/  — a directory you can drop on any
# static host (GitHub Pages, S3, nginx, `python -m http.server`, …).
# All paths inside index.html are relative, so subdirectory hosting
# (e.g. user.github.io/polaris/) works without configuration.
#
# Pre-compressed .br/.gz files are emitted next to the originals; hosts
# that honor Accept-Encoding will serve them at zero CPU cost. Hosts
# that don't will simply serve the originals.
set -euo pipefail

cd "$(dirname "$0")/.."

WEB_DIR=crates/polaris-web/web
PKG_DIR=$WEB_DIR/pkg

WASM_PACK_ARGS=(build --target web --release --out-dir web/pkg)
if command -v wasm-opt >/dev/null 2>&1; then
  WASM_OPT_VERSION="$(wasm-opt --version | awk '{print $NF}')"
  # Binaryen 108 can mis-export wasm-bindgen's externref table while still exiting successfully.
  if [[ "$WASM_OPT_VERSION" =~ ^[0-9]+$ ]] && (( WASM_OPT_VERSION < 129 )); then
    echo "   wasm-opt $WASM_OPT_VERSION is too old for this wasm-bindgen output; skipping wasm-opt"
    WASM_PACK_ARGS+=(--no-opt)
  fi
else
  echo "   wasm-opt not installed; skipping wasm-opt"
  WASM_PACK_ARGS+=(--no-opt)
fi

echo "=> wasm-pack ${WASM_PACK_ARGS[*]}"
(cd crates/polaris-web && wasm-pack "${WASM_PACK_ARGS[@]}")

echo "=> verify wasm"
node scripts/verify-web-wasm.mjs "$PKG_DIR/polaris_web_bg.wasm"

echo "=> precompress"
for f in "$PKG_DIR"/polaris_web_bg.wasm "$PKG_DIR"/polaris_web.js "$WEB_DIR"/index.html; do
  [ -f "$f" ] || continue
  gzip -9 -k -f "$f"
  if command -v brotli >/dev/null 2>&1; then
    brotli -q 11 -k -f "$f"
  else
    echo "   (brotli not installed, skipping .br for $f)"
  fi
done

echo "=> sizes"
ls -lh "$PKG_DIR"/polaris_web_bg.wasm* "$PKG_DIR"/polaris_web.js* "$WEB_DIR"/index.html* 2>/dev/null \
  | awk '{print "   "$5"\t"$NF}'

cat <<EOF

done. Static bundle in $WEB_DIR/.

To host locally for testing:
  python3 -m http.server --directory $WEB_DIR 5173
  open http://localhost:5173

To deploy: copy $WEB_DIR/ to any static host. The server URL + token
is supplied by the user on the login page.
EOF
