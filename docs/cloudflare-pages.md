# Cloudflare Pages

Polaris web is a static Slint/WASM bundle. Cloudflare Pages is a better fit
than GitHub Pages for the hosted web client because Cloudflare can compress
`application/wasm` responses at the edge.

## Recommended Deploy

Use GitHub Actions to build once with Cargo cache, then upload the finished
static directory to Cloudflare Pages. This avoids Cloudflare's Git builder
compiling the Rust/Slint dependency graph from a cold checkout.

The existing `.github/workflows/deploy-pages.yml` workflow does this
automatically when these GitHub repository secrets are present:

- `CLOUDFLARE_ACCOUNT_ID`
- `CLOUDFLARE_API_TOKEN`

The Cloudflare token needs the permission described as "Grants write access to
Cloudflare Pages". Without those secrets, the workflow still deploys GitHub
Pages and skips Cloudflare.

The workflow first runs `wrangler pages project create polaris
--production-branch main` and ignores the error if the project already exists,
then runs `wrangler pages deploy`.

## Dashboard Git Build

This path is supported, but it is slower because Cloudflare's build environment
has to install Rust/wasm-pack and compile the Slint stack inside Cloudflare.

Create a Pages project from this repository with:

- Build command: `./scripts/build-web-cloudflare.sh`
- Build output directory: `crates/polaris-web/web`
- Root directory: repository root
- Deploy command: leave empty, or `./scripts/deploy-web-cloudflare.sh` if the
  dashboard requires an explicit deploy command

Do not set the deploy command to `npx wrangler deploy`. That command deploys a
Worker, not a Pages static site, and fails with "Missing entry-point to Worker
script or to assets directory".

The committed `crates/polaris-web/web/_headers` file sets long cache headers
for the WASM/JS assets. The app itself stays static; users still enter the
Polaris token on the login screen.

## CLI Direct Upload

After logging in with Wrangler:

```sh
./scripts/build-web.sh
./scripts/deploy-web-cloudflare.sh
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
