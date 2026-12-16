#!/usr/bin/env bash
# Build the Android library for phones and x86_64 emulators with the NDK toolchain.
set -euo pipefail
cd "$(dirname "$0")"
ndk=${1:?expected path to Android NDK}
out=${2:?expected absolute output directory}
case "$(uname -s)" in
    Linux) host=linux-x86_64 ;;
    Darwin) host=darwin-x86_64 ;;
    *) echo 'Run the native build on Linux or macOS.' >&2; exit 1 ;;
esac
tools="$ndk/toolchains/llvm/prebuilt/$host/bin"
[[ -x "$tools/llvm-ar" ]] || { echo "Missing NDK toolchain: $tools" >&2; exit 1; }
export CARGO_TARGET_DIR="$PWD/app/build/cargo"
for pair in 'arm64-v8a:aarch64-linux-android' 'x86_64:x86_64-linux-android'; do
    abi=${pair%:*}; target=${pair#*:}; suffix=${target//-/_}; linker="$tools/${target}26-clang"
    upper=$(printf '%s' "$suffix" | tr '[:lower:]' '[:upper:]')
    env "CC_$suffix=$linker" "AR_$suffix=$tools/llvm-ar" \
        "CARGO_TARGET_${upper}_LINKER=$linker" \
        "CARGO_TARGET_${upper}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384" \
        cargo build --locked --manifest-path native/Cargo.toml --lib --release --target "$target"
    mkdir -p "$out/$abi"
    "$tools/llvm-strip" -o "$out/$abi/libvoice_input_android.so" \
        "$CARGO_TARGET_DIR/$target/release/libvoice_input_android.so"
done
