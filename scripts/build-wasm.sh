#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="${ROOT_DIR}/packages/okf-search-wasm/wasm"

mkdir -p "${OUT_DIR}"

cargo build \
  --manifest-path "${ROOT_DIR}/Cargo.toml" \
  --profile wasm-release \
  --target wasm32-unknown-unknown \
  -p okf-search-wasm

wasm-bindgen \
  --target web \
  --out-dir "${OUT_DIR}" \
  --out-name okf_search_wasm \
  "${ROOT_DIR}/target/wasm32-unknown-unknown/wasm-release/okf_search_wasm.wasm"

rm -f "${OUT_DIR}/.gitignore"
