#!/usr/bin/env bash
# Build one wheel: tools/ci/build_wheel.sh RUST_TARGET OUTDIR
#
# Linux targets are cross-built with zig as the linker against glibc 2.17, which is what makes the
# wheel manylinux2014 on any host (maturin picks the tag from the symbols it needs and the zig target
# version; the release verifies the result with `auditwheel show`). macOS builds natively with the
# deployment target of the arm64 minimum. Local paths are remapped so the binary carries none.
# Needs maturin (and ziglang for Linux) from tools/ci/release.txt on PATH, and the Rust toolchain
# with RUST_TARGET installed.
set -euo pipefail

target="${1:?rust target}"
outdir="${2:?output directory}"

cargo_home="${CARGO_HOME:-$HOME/.cargo}"
rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$PWD=/build/rustotel --remap-path-prefix=$cargo_home=/cargo --remap-path-prefix=$rustup_home=/rustup"

case "$target" in
  *-unknown-linux-gnu) extra=(--zig --compatibility manylinux2014) ;;
  aarch64-apple-darwin)
    export MACOSX_DEPLOYMENT_TARGET=11.0
    extra=()
    ;;
  *) echo "no build rule for target $target" >&2; exit 1 ;;
esac

# `${extra[@]+...}`: an empty array is an unbound variable under `set -u` in bash 3.2 (macOS)
maturin build --release --locked --target "$target" ${extra[@]+"${extra[@]}"} --out "$outdir"
