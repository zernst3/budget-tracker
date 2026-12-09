#!/usr/bin/env bash
# Single pre-merge mechanical gate for budget-tracker (see GEMINI.md).
# Throttled to CARGO_BUILD_JOBS=2 to protect the machine alongside other work.
set -euo pipefail

export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"
OFFLINE_FLAG=""
if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
  OFFLINE_FLAG="--offline"
fi

echo "==> [1/4] cargo fmt --all -- --check"
cargo fmt --all -- --check

# Same flags as CI's clippy job (.github/workflows/ci.yml), so a passing gate
# means a passing CI: pedantic lints and every feature, warnings denied.
echo "==> [2/4] cargo clippy (workspace, all-targets, all-features, pedantic, -D warnings)"
cargo clippy --workspace --all-targets --all-features ${OFFLINE_FLAG} -q -- -W clippy::pedantic -D warnings

echo "==> [3/4] cargo test (workspace, quiet)"
cargo test --workspace ${OFFLINE_FLAG} -q

echo "==> [4/4] wasm32 client check (budget-ui --no-default-features --features web)"
cargo check -p budget-ui --target wasm32-unknown-unknown --no-default-features --features web ${OFFLINE_FLAG} -q

echo "==> GATE PASSED"
