#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
sh aot/cargo.sh test --lib --locked
sh aot/build.sh
python3 tests/disc.py
python3 aot/tests/fixture.py
unset BIOS RESET PAD STORY TRACE WASM
native=$(sh aot/cargo.sh run --quiet --locked --example analyze -- ../build/aot/sum.iso)
HOST_SUM=${native##* }
test "${#HOST_SUM}" -eq 64
export HOST_SUM
# Exercise both the generated scheduler and the individual slice probes.
for field in "" 1; do
FIELD="$field" CHECK=1 FRAMES=6 node aot/tests/probe.mjs \
 build/fixtures/raster.iso build/fixtures/raster.bin build/fixtures/dma.iso \
 build/fixtures/dual.iso build/fixtures/rewrite.iso build/aot/sum.iso \
 build/aot/chain.iso build/aot/branch.iso build/aot/colors.iso build/aot/audio.iso build/aot/loader.iso build/aot/dsp.iso build/aot/dspio.iso build/aot/effects.iso build/aot/capture.iso build/aot/cache.iso build/aot/handoff.iso build/aot/event.iso
done
# The sum test ends on a known idle loop in the first file.
DIAG=1 FRAMES=6 node aot/tests/probe.mjs build/aot/sum.iso |
 sh aot/cargo.sh run --quiet --locked --example locate -- ../build/aot/sum.iso |
 grep -F 'match sector 19 file index Some(0)'
node aot/tests/cue.mjs
node aot/tests/video.mjs
node aot/tests/audio.mjs
node aot/tests/parallel.mjs
node aot/tests/replay.mjs
