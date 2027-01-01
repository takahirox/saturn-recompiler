#!/bin/sh
set -eu
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
ndk=${ANDROID_NDK_HOME:-$sdk/ndk/26.1.10909125}
case "$(uname -s)" in
 Darwin) host=darwin-x86_64 ;;
 Linux) host=linux-x86_64 ;;
esac
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/toolchains/llvm/prebuilt/$host/bin/aarch64-linux-android28-clang"
rt=$("$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER" -print-resource-dir)
export RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384,--no-undefined -C link-arg=$rt/lib/linux/libclang_rt.builtins-aarch64-android.a"
exec sh "$(dirname "$0")/../cargo.sh" build --release --target aarch64-linux-android "$@"
