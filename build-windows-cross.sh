#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

if ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
    echo "Missing x86_64-w64-mingw32-gcc. On Arch Linux install it with:"
    echo "  sudo pacman -S mingw-w64-gcc"
    exit 1
fi

if ! command -v rustup >/dev/null 2>&1; then
    echo "Cross-compiling stdlib requires rustup (Arch's 'rust' package only ships the Linux stdlib)."
    echo "Install rustup with: sudo pacman -S rustup && rustup default stable && rustup target add x86_64-pc-windows-gnu"
    exit 1
fi

rustup target add x86_64-pc-windows-gnu
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    cargo build --release --target x86_64-pc-windows-gnu

echo ""
echo "Windows binary ready:"
echo "  $(pwd)/target/x86_64-pc-windows-gnu/release/lan-flow.exe"
