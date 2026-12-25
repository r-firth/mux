#!/bin/sh
set -eu

project_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
zig=${MUX_ZIG:-/tmp/mux-zig-0.17.0/zig-aarch64-macos-0.17.0/zig}
if [ ! -x "$zig" ]; then
  zig=zig
fi
optimize=${MUX_WASM_OPTIMIZE:-ReleaseSmall}

wasm_dir="$project_dir/native/ghostty-wasm"
out_wasm="$project_dir/crates/mux-web/assets/ghostty-vt.wasm"
pkg_dir="$project_dir/native/ghostty/zig-pkg"

cd "$wasm_dir"
if [ -z "${ZIG_GLOBAL_CACHE_DIR:-}" ] && [ ! -w "${HOME:-/nonexistent}/.cache/zig" ]; then
  export ZIG_GLOBAL_CACHE_DIR="/tmp/mux-zig-global-cache"
fi
if [ -d "../ghostty/zig-pkg" ]; then
  "$zig" build --system ../ghostty/zig-pkg "-Doptimize=$optimize"
else
  "$zig" build "-Doptimize=$optimize"
fi

mkdir -p "$(dirname -- "$out_wasm")"
cp "$wasm_dir/zig-out/bin/ghostty-vt.wasm" "$out_wasm"

bytes=$(wc -c < "$out_wasm" | tr -d ' ')
echo "Built $out_wasm ($bytes bytes, optimize=$optimize)"
