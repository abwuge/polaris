#!/usr/bin/env bash
# Build polaris-web and pre-compress the bundle for fast cold-start.
#
# polaris-server ServeDir does precompressed_br().precompressed_gzip(), so as
# long as the .br/.gz files sit next to the originals it serves them based on
# the client's Accept-Encoding without any per-request CPU cost.
set -euo pipefail

cd "$(dirname "$0")/.."

PKG_DIR=crates/polaris-web/web/pkg

echo "=> wasm-pack build"
(cd crates/polaris-web && wasm-pack build --target web --release --out-dir web/pkg)

echo "=> precompress"
for f in "$PKG_DIR"/polaris_web_bg.wasm "$PKG_DIR"/polaris_web.js; do
  [ -f "$f" ] || continue
  gzip -9 -k -f "$f"
  if command -v brotli >/dev/null 2>&1; then
    brotli -q 11 -k -f "$f"
  else
    echo "   (brotli not installed, skipping .br for $f)"
  fi
done

echo "=> sizes"
ls -lh "$PKG_DIR"/polaris_web_bg.wasm* "$PKG_DIR"/polaris_web.js* 2>/dev/null \
  | awk '{print "   "$5"\t"$NF}'

echo "done"
