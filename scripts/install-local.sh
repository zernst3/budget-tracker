#!/usr/bin/env bash
# Build a compact stripped release bundle of budget-tracker, install ONLY the
# standalone server binary + public/ WASM assets (~30-40 MB) to INSTALL_DIR,
# and immediately `cargo clean` target/ so 0 GB of compiler cache stays on disk.
set -euo pipefail

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export CARGO_INCREMENTAL=0

INSTALL_DIR="${INSTALL_DIR:-$HOME/.local/budget-tracker}"
BUNDLE_DIR="target/dx/budget-server/release/web"

echo "==> [1/3] Building stripped release bundle (CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}, CARGO_INCREMENTAL=0)"
dx bundle --package budget-ui --bin budget-server --platform web --release

echo "==> [2/3] Installing standalone binary + public/ assets to ${INSTALL_DIR}"
mkdir -p "${INSTALL_DIR}"
rm -rf "${INSTALL_DIR}/public" "${INSTALL_DIR}/server.new"
cp "${BUNDLE_DIR}/server" "${INSTALL_DIR}/server.new"
chmod +x "${INSTALL_DIR}/server.new"
mv -f "${INSTALL_DIR}/server.new" "${INSTALL_DIR}/server"
cp -R "${BUNDLE_DIR}/public" "${INSTALL_DIR}/public"

echo "==> [3/3] Cleaning target/ compiler cache"
cargo clean

echo "==> Done! Installed standalone app size:"
du -sh "${INSTALL_DIR}"
echo "Run from the repo root (so .env loads):"
echo "  PORT=8080 ${INSTALL_DIR}/server"
echo "(LOCAL_LOGIN=1 in .env gives a one-click Sign in on 127.0.0.1; no password or code.)"
