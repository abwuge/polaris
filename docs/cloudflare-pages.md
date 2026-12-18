# Cloudflare Pages

The Polaris web client is a static Svelte/TypeScript bundle built from `web/polaris-app` and emitted into `crates/polaris-web/web` (generated at build time and excluded from Git).

## Recommended Deploy (GitHub Actions)

`.github/workflows/build-binaries.yml` builds one verified web bundle and uploads it to Cloudflare Pages on affected `main` pushes (or manual deploys) when these repository secrets are configured:

- `CLOUDFLARE_ACCOUNT_ID`
- `CLOUDFLARE_API_TOKEN` (requires *Cloudflare Pages: Edit* / write access)

The workflow ensures the project exists (`wrangler pages project create polaris --production-branch main`, ignoring an already-exists error) and then runs `wrangler pages deploy`.

## Dashboard Git Build

When connecting the repository directly in the Cloudflare Pages dashboard:

- **Build command**: `./scripts/build-web-cloudflare.sh`
- **Build output directory**: `crates/polaris-web/web`
- **Root directory**: repository root
- **Deploy command**: leave empty (or use `./scripts/deploy-web-cloudflare.sh` if required)

Do not set the deploy command to `npx wrangler deploy`—that deploys a Worker rather than a Pages static site.

## CLI Direct Upload

After authenticating with Wrangler:

```sh
./scripts/build-web.sh
./scripts/deploy-web-cloudflare.sh
```

`wrangler.toml` declares `pages_build_output_dir = "crates/polaris-web/web"` so Wrangler detects the build output automatically.

## Caching

`scripts/build-web.sh` writes `_headers` into the output directory:

- `index.html` uses short caching.
- Hashed files under `/assets/*` use long immutable caching.
- Pre-compressed `.br` and `.gz` siblings are uploaded alongside assets for hosts/CDNs that honor them.
