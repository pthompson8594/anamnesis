#!/usr/bin/env bash
# Static release build for hermes (Debian 13, glibc 2.41): musl, no C deps.
set -euo pipefail
cd "$(dirname "$0")/.."
CARGO=${CARGO:-$HOME/.cargo/bin/cargo}
"$CARGO" build --release --target x86_64-unknown-linux-musl
BIN=target/x86_64-unknown-linux-musl/release/anamnesis
strip "$BIN" 2>/dev/null || true
file "$BIN"
ls -lh "$BIN"
