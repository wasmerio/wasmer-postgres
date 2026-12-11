#!/bin/sh
# Builds generated/big-<n>.wasm: real.c with <n> generated fn<N> functions instead of its 200, to
# measure how compile and deserialize times grow with the size of a module. The bulk is artificial
# (every function has the same shape), so treat the results as a trend, not as real-world numbers.
# Same toolchain as build-wasm.sh: clang with the wasm32 target and wasm-ld.
set -e
cd "$(dirname "$0")"
n=${1:?usage: build-big-wasm.sh <number of generated functions>}
mkdir -p generated
{ sed '$d' real.c; seq 10 $((n + 9)) | sed 's/.*/GEN(&)/'; } > "generated/big-$n.c"
clang --target=wasm32 -O2 -nostdlib -fvisibility=hidden \
  -Wl,--no-entry -Wl,--export-dynamic -Wl,--export-memory -Wl,--initial-memory=1048576 \
  -o "generated/big-$n.wasm" "generated/big-$n.c"
ls -l "generated/big-$n.wasm"
