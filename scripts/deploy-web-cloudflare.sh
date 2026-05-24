#!/usr/bin/env bash
# Deploy an already-built Polaris web bundle to Cloudflare Pages.
set -euo pipefail

cd "$(dirname "$0")/.."

ASSET_DIR="${1:-crates/polaris-web/web}"
PROJECT_NAME="${CLOUDFLARE_PAGES_PROJECT_NAME:-polaris}"
BRANCH="${CF_PAGES_BRANCH:-${GITHUB_REF_NAME:-main}}"

npx wrangler pages project create "$PROJECT_NAME" --production-branch main || true
npx wrangler pages deploy "$ASSET_DIR" --project-name "$PROJECT_NAME" --branch "$BRANCH"
