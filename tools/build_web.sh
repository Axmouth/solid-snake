#!/usr/bin/env bash
# Rebuild the browser demo artifacts: the wasm module, its wasm-bindgen glue, and the examples
# list. Run from the repo root. Requires the wasm32-unknown-unknown target and wasm-bindgen.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "building wasm..."
cargo build -p solid-snake-wasm --target wasm32-unknown-unknown --release

echo "generating bindings..."
wasm-bindgen --target web --out-dir solid-snake-wasm/web/pkg --no-typescript \
    target/wasm32-unknown-unknown/release/solid_snake_wasm.wasm

echo "generating examples list..."
python3 tools/gen_examples.py

echo "done. serve solid-snake-wasm/web/ or deploy it to GitHub Pages."
