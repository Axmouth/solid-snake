#!/usr/bin/env bash
# Build the WASM demo: compile the cdylib for wasm32 and generate the browser bindings into
# web/pkg. Run from anywhere.
set -euo pipefail

cd "$(dirname "$0")/.."

cargo build -p solid-snake-wasm --target wasm32-unknown-unknown --release

wasm-bindgen --target web --no-typescript \
    --out-dir solid-snake-wasm/web/pkg \
    target/wasm32-unknown-unknown/release/solid_snake_wasm.wasm

echo
echo "Built. Serve it with:"
echo "  (cd solid-snake-wasm/web && python3 -m http.server 8080)"
echo "then open http://localhost:8080"
