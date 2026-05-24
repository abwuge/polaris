# Cloudflare Pages

Polaris web is a static Slint/WASM bundle. Cloudflare Pages is a better fit
than GitHub Pages for the hosted web client because Cloudflare can compress
`application/wasm` responses at the edge.

## Dashboard Import

Create a Pages project from this repository with:

- Build command: `./scripts/build-web-cloudflare.sh`
- Build output directory: `crates/polaris-web/web`
- Root directory: repository root

The committed `crates/polaris-web/web/_headers` file sets long cache headers
for the WASM/JS assets. The app itself stays static; users still enter the
Polaris token on the login screen.

## CLI Deploy

After logging in with Wrangler:

```sh
./scripts/build-web.sh
npx wrangler pages deploy crates/polaris-web/web --project-name polaris
```

For Cloudflare's own build environment, use `./scripts/build-web-cloudflare.sh`.
It installs Rust, the `wasm32-unknown-unknown` target, and `wasm-pack` in the
build user's home directory when they are missing, then runs the normal build.
If Binaryen's `wasm-opt` is unavailable, the normal build skips that optimizer
and still verifies the generated WASM table layout before publishing.

`wrangler.toml` also declares:

```toml
pages_build_output_dir = "crates/polaris-web/web"
```

so the output directory is discoverable by Cloudflare tooling.

## WASM Loading Behavior

On Cloudflare Pages (`*.pages.dev`) and `polaris.hxwu.top`, the loader requests
`pkg/polaris_web_bg.wasm` first and lets the host return Brotli/Gzip using
`Content-Encoding`.

On GitHub Pages, the loader still prefers `pkg/polaris_web_bg.wasm.gz` because
GitHub Pages serves precompressed files as ordinary static files instead of
transparent `Content-Encoding` variants.
