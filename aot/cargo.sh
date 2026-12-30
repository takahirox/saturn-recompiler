#!/bin/sh
set -eu
cd "$(dirname "$0")"
export RUSTC="$(rustup which --toolchain stable rustc)"
export PATH="$(dirname "$RUSTC"):$PATH"
exec rustup run stable cargo "$@"
