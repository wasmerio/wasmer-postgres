#!/bin/sh
# Rebuilds real.wasm from real.c. Needs clang with the wasm32 target and wasm-ld (Arch: pacman -S clang lld).
set -e
cd "$(dirname "$0")"
clang --target=wasm32 -O2 -nostdlib -fvisibility=hidden \
  -Wl,--no-entry -Wl,--export-dynamic -Wl,--export-memory -Wl,--initial-memory=1048576 \
  -o real.wasm real.c
ls -l real.wasm
