#!/usr/bin/env bash
# Build entrypoint for Cloudflare Pages.
#
# Cloudflare Pages' build image includes Node.js but not Rust. This script
# installs the Rust toolchain and wasm-pack into the build user's home
# directory when they are missing, then delegates to the normal web build.
set -euo pipefail

cd "$(dirname "$0")/.."

export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export PATH="$CARGO_HOME/bin:$PATH"

if ! command -v rustup >/dev/null 2>&1; then
  echo "=> install rustup"
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain stable
  # shellcheck source=/dev/null
  [ -f "$CARGO_HOME/env" ] && . "$CARGO_HOME/env"
fi

echo "=> rust target wasm32-unknown-unknown"
rustup target add wasm32-unknown-unknown

if ! command -v wasm-pack >/dev/null 2>&1; then
  echo "=> install wasm-pack"
  curl -sSfL https://rustwasm.github.io/wasm-pack/installer/init.sh | sh \
    || cargo install wasm-pack --locked
fi

./scripts/build-web.sh
