#!/bin/sh
set -eu
cd "$(dirname "$0")"
sh cargo.sh build --release --locked --target wasm32-unknown-unknown
python3 site_assets.py
