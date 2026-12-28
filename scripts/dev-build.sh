#!/usr/bin/env bash
# Build the renderer host and the GLSL language server, install the host into the
# plugin's .winc-bin (Winc loads local plugins in place without downloading binaries).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PROFILE="${1:-debug}"
if [ "$PROFILE" = "release" ]; then FLAG="--release"; else FLAG=""; fi
cargo build $FLAG --manifest-path "$ROOT/crates/winc-shadertoy/Cargo.toml"
cargo build $FLAG --manifest-path "$ROOT/crates/winc-shadertoy-glsl-lsp/Cargo.toml"
mkdir -p "$ROOT/.winc-bin" "$ROOT/target/bin"
cp "$ROOT/crates/winc-shadertoy/target/$PROFILE/winc-shadertoy" "$ROOT/.winc-bin/winc-shadertoy"
cp "$ROOT/crates/winc-shadertoy-glsl-lsp/target/$PROFILE/winc-shadertoy-glsl-lsp" "$ROOT/target/bin/winc-shadertoy-glsl-lsp"
echo "installed:"
echo "  $ROOT/.winc-bin/winc-shadertoy"
echo "  $ROOT/target/bin/winc-shadertoy-glsl-lsp (put this directory on PATH)"
