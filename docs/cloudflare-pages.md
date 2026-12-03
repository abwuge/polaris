# Cloudflare Pages

Polaris web is a static TypeScript DOM bundle built from `web/polaris-app` and
published from `crates/polaris-web/web`.

## Recommended Deploy

Use GitHub Actions to build once, then upload the finished static directory to
Cloudflare Pages. The web and deploy jobs in `.github/workflows/build-binaries.yml`
share one verified artifact and deploy on affected main pushes (or an explicit manual deploy) when these GitHub repository secrets are present:

- `CLOUDFLARE_ACCOUNT_ID`
- `CLOUDFLARE_API_TOKEN`

The Cloudflare token needs the permission described as "Grants write access to
Cloudflare Pages". Without those secrets, the workflow fails before upload.

The workflow first runs:

```sh
wrangler pages project create polaris --production-branch main
```

and ignores the error if the project already exists, then runs
`wrangler pages deploy`.

## Dashboard Git Build

Create a Pages project from this repository with:

- Build command: `./scripts/build-web-cloudflare.sh`
- Build output directory: `crates/polaris-web/web`
- Root directory: repository root
- Deploy command: leave empty, or `./scripts/deploy-web-cloudflare.sh` if the
  dashboard requires an explicit deploy command

Do not set the deploy command to `npx wrangler deploy`. That command deploys a
Worker, not a Pages static site.

## CLI Direct Upload

After logging in with Wrangler:

```sh
./scripts/build-web.sh
./scripts/deploy-web-cloudflare.sh
```

`wrangler.toml` also declares:

```toml
pages_build_output_dir = "crates/polaris-web/web"
```

so the output directory is discoverable by Cloudflare tooling.

## Caching

`scripts/build-web.sh` writes `_headers` into the output directory:

- `index.html` uses short caching.
- hashed files under `/assets/*` use long immutable caching.
- generated `.br` and `.gz` siblings are uploaded for static hosts/CDNs that
  honor pre-compressed assets.
