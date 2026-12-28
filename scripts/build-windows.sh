#!/bin/bash
# Builds dist/winminal.exe on Linux. LLVM_MINGW may point to an unpacked
# https://github.com/mstorsjo/llvm-mingw release.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f ~/.cargo/env ] && . ~/.cargo/env
mingw=${LLVM_MINGW:-$(ls -d ~/.local/opt/llvm-mingw-* | tail -1)}
export PATH="$mingw/bin:$PATH" CARGO_TARGET_DIR=target/win
cargo build --release --target x86_64-pc-windows-gnullvm
mkdir -p dist
# Replace in one step, so a download in progress never gets a mixed file.
cp target/win/x86_64-pc-windows-gnullvm/release/winminal.exe dist/.new
mv dist/.new dist/winminal.exe
ls -l dist/winminal.exe
