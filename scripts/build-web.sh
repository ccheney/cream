#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

OUT_DIR="$ROOT_DIR/web/dist"
mkdir -p "$OUT_DIR"

echo "▸ Building cream-web (wasm32-unknown-unknown, release)…"
# Preserve Wasm target_features custom section for wasm-bindgen; wasm-opt strips debug info after.
CARGO_PROFILE_RELEASE_STRIP=false cargo build --target wasm32-unknown-unknown --release -p cream-web

echo "▸ Generating wasm-bindgen JS glue…"
wasm-bindgen \
  --target web \
  --out-dir "$OUT_DIR" \
  --no-typescript \
  "$ROOT_DIR/target/wasm32-unknown-unknown/release/cream_web.wasm"

if command -v wasm-opt >/dev/null 2>&1; then
  echo "▸ Optimizing WASM binary with wasm-opt -O…"
  wasm-opt -O \
    --enable-bulk-memory \
    --enable-nontrapping-float-to-int \
    --enable-sign-ext \
    --enable-mutable-globals \
    --enable-reference-types \
    --strip-debug \
    -o "$OUT_DIR/cream_web_bg.wasm.opt" \
    "$OUT_DIR/cream_web_bg.wasm"
  mv "$OUT_DIR/cream_web_bg.wasm.opt" "$OUT_DIR/cream_web_bg.wasm"
else
  echo "▸ wasm-opt not found; skipping post-optimization."
fi

echo "▸ Copying static web assets to web/dist/…"
cp "$ROOT_DIR/web/index.html" "$OUT_DIR/index.html"
cp "$ROOT_DIR/web/styles.css" "$OUT_DIR/styles.css"
cp "$ROOT_DIR/web/sw.js" "$OUT_DIR/sw.js"

echo "▸ Build complete:"
ls -lh "$OUT_DIR"
