#!/usr/bin/env bash
# Build entrypoint for Cloudflare Pages.
set -euo pipefail

cd "$(dirname "$0")/.."

./scripts/build-web.sh
