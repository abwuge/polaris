#!/usr/bin/env bash
# Build the Polaris TypeScript DOM client as a self-contained static bundle.
set -euo pipefail

cd "$(dirname "$0")/.."

APP_DIR=web/polaris-app
WEB_DIR=crates/polaris-web/web

# CI has already installed dependencies, verified generated bindings and checked types.
case "${1:-}" in
  "")
    echo "=> install frontend dependencies"
    npm ci --prefix "$APP_DIR"
    echo "=> generate protocol bindings"
    cargo run --locked -p polaris-protocol --bin generate-ts
    echo "=> typecheck frontend"
    npm run --prefix "$APP_DIR" check
    ;;
  --prepared) ;;
  *) echo "Unknown option: $1" >&2; exit 2 ;;
esac
echo "=> build frontend"
npm run --prefix "$APP_DIR" build

echo "=> publish static bundle"
rm -rf "$WEB_DIR"
mkdir -p "$WEB_DIR"
cp -R "$APP_DIR/dist/." "$WEB_DIR/"
cat > "$WEB_DIR/_headers" <<'EOF'
/
  Content-Type: text/html; charset=utf-8
  X-Content-Type-Options: nosniff
  X-Frame-Options: DENY
  Referrer-Policy: no-referrer
  Content-Security-Policy: default-src 'self'; script-src 'self' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; frame-src 'self' blob:; connect-src 'self' ws: wss: http: https:; base-uri 'none'; frame-ancestors 'none'

/index.html
  Content-Type: text/html; charset=utf-8
  Cache-Control: public, max-age=600
  X-Content-Type-Options: nosniff
  X-Frame-Options: DENY
  Referrer-Policy: no-referrer
  Content-Security-Policy: default-src 'self'; script-src 'self' blob:; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; frame-src 'self' blob:; connect-src 'self' ws: wss: http: https:; base-uri 'none'; frame-ancestors 'none'

/assets/*
  Cache-Control: public, max-age=31536000, immutable
  X-Content-Type-Options: nosniff

/*.gz
  Cache-Control: public, max-age=31536000, immutable

/*.br
  Cache-Control: public, max-age=31536000, immutable

/*
  Cache-Control: public, max-age=600
  X-Content-Type-Options: nosniff
  Referrer-Policy: no-referrer
EOF

echo "=> precompress"
while IFS= read -r -d '' f; do
  gzip -9 -n -k -f "$f"
  node -e 'const fs=require("node:fs"), z=require("node:zlib"), f=process.argv[1];fs.writeFileSync(f+".br",z.brotliCompressSync(fs.readFileSync(f),{params:{[z.constants.BROTLI_PARAM_QUALITY]:11}}))' "$f"
done < <(find "$WEB_DIR" -type f \( -name '*.html' -o -name '*.js' -o -name '*.css' \) -print0)

echo "=> sizes"
find "$WEB_DIR" -maxdepth 2 -type f \( -name '*.html' -o -name '*.js' -o -name '*.css' -o -name '*.gz' -o -name '*.br' \) -print \
  | sort \
  | xargs ls -lh \
  | awk '{print "   "$5"\t"$NF}'

cat <<EOF

done. Static bundle in $WEB_DIR/.

To host locally for testing:
  python3 -m http.server --directory $WEB_DIR 5173
  open http://localhost:5173
EOF
