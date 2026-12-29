#!/usr/bin/env sh
# Build the zero-npm, zero-external-crate Rust WebAssembly frontend for Kanbrix.
# Requires ONLY: rustc + cargo with target wasm32-unknown-unknown.
# Optional: wasm-opt (from binaryen) for even smaller .wasm output.
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)"
WASM_DIR="$REPO_ROOT/apps/web-wasm"
OUT_DIR="${1:-$WASM_DIR/dist}"

if ! rustup target list --installed 2>/dev/null | grep -q '^wasm32-unknown-unknown$'; then
  echo "Adding Rust target wasm32-unknown-unknown..."
  rustup target add wasm32-unknown-unknown
fi

echo "Building kanbrix-web-wasm (zero npm, zero external crates)..."
cargo build --manifest-path "$WASM_DIR/Cargo.toml" --target wasm32-unknown-unknown --release

WASM_BIN="$WASM_DIR/target/wasm32-unknown-unknown/release/kanbrix_web_wasm.wasm"
mkdir -p "$OUT_DIR"
cp "$WASM_DIR/static/index.html" "$OUT_DIR/index.html"
cp "$WASM_DIR/static/styles.css" "$OUT_DIR/styles.css"
cp "$WASM_DIR/static/wasm-host.js" "$OUT_DIR/wasm-host.js"
cp "$WASM_BIN" "$OUT_DIR/kanbrix_web_wasm.wasm"

if command -v wasm-opt >/dev/null 2>&1; then
  echo "Optimizing WebAssembly binary with wasm-opt -Oz..."
  wasm-opt -Oz "$OUT_DIR/kanbrix_web_wasm.wasm" -o "$OUT_DIR/kanbrix_web_wasm.wasm"
fi

echo "Built zero-npm WASM frontend into: $OUT_DIR"
ls -lh "$OUT_DIR"
echo ""
echo "Serve directly from kanbrix-api without Nginx or Node.js:"
echo "  FRONTEND_STATIC_DIR=$OUT_DIR ./kanbrix-api"
