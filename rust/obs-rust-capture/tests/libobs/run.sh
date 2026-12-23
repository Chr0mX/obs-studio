#!/bin/sh
# Runs the plugin inside a real libobs on Linux, using generated frames.
# Usage: run.sh <OBS build directory>   (configured with libobs and libobs-opengl)
set -eu
build=$(cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../../.." && pwd)
out="$repo/rust/target/libobs-test"
mkdir -p "$out"

(cd "$repo/rust" && cargo build --quiet --release --package obs-rust-capture --features synthetic --target-dir "$out")
cc -Wall -Wextra -Wno-deprecated-declarations -o "$out/host" "$here/host.c" -I"$repo/libobs" -I"$build/config" \
	-L"$build/libobs" -lobs -lX11 -Wl,-rpath,"$build/libobs"
export LD_LIBRARY_PATH="$build/libobs:$build/libobs-opengl"
set -- "$repo/libobs/data/" "$build/libobs-opengl/libobs-opengl.so"
leaked=$(xvfb-run -a "$out/host" --baseline "" "$@" 2>/dev/null | tail -n 1)
xvfb-run -a "$out/host" "$out/release/libobs_rust_capture.so" "$here/../../data" "$@" "$leaked"
