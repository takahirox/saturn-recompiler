# Development guide

To use the player, [launch the hosted Web demo](https://takahirox.github.io/saturn-recompiler/). The steps below are for developing and testing changes.

## Build from source

Use a POSIX shell, a current stable Rust toolchain managed by rustup, Python 3 and Node.js 24 or newer. Run these commands from the repository root.

```sh
rustup target add --toolchain stable wasm32-unknown-unknown
sh aot/build.sh
```

The build writes the player to `dist/aot/`. The Rust toolchain and Cargo dependencies need network access on first installation. Subsequent builds can use the local Cargo cache.

For a local development preview, run `python3 aot/serve.py` and open the loopback URL it prints. To change the port, set the `PORT` environment variable. The server sets the cross-origin isolation headers required by shared memory. Opening the HTML as a file does not enable those headers.

## Run the tests

```sh
sh aot/test.sh
sh aot/cargo.sh fmt -- --check
sh aot/cargo.sh clippy --locked --all-targets -- -D warnings
sh aot/cargo.sh clippy --locked --target wasm32-unknown-unknown --lib -- -D warnings
```

The test script runs Rust unit tests, builds the player and generates small test discs from original programs. It checks code generation on the host and in WebAssembly, dual CPU execution, DMA, video output, audio, controller packets, CUE layouts and the stop condition for changed code. It requires no external disc images or BIOS.

For browser tests, install Google Chrome and run the following after the test script.

```sh
npm install --no-save --no-package-lock --ignore-scripts playwright@1.58.2
node aot/tests/browser.mjs
node aot/tests/pages.mjs
# On a machine with a WebGPU adapter
REQUIRE_GPU=1 node aot/tests/browser.mjs
# Optional timing of two generated scenes
BENCH_GPU=1 node aot/tests/browser.mjs
```

The GPU check compares every channel of 72 generated fields with software rendering. The optional benchmark reports median milliseconds per field for five batches of 48 submissions after a warm-up. Both paths draw to the same offscreen texture and wait for queue completion every third submission. This includes CPU preparation and upload time but excludes guest execution, browser layout and display refresh.

The first test checks backup RAM, cache reuse and execution errors in an isolated browser context. The second serves the player under a project path without custom headers. It checks service worker isolation, replay, controls, offline startup and the mobile layout. Both use generated test inputs. To verify a deployment, run `PAGES=live node aot/tests/pages.mjs`.

## How it works

- **Disc access.** The browser passes selected files to a dedicated worker. Raw sectors and compressed hunks share a bounded 128 KiB read-ahead buffer. The Rust library accepts a seekable media source through `StaticImage::analyze`. The caller can obtain a cache key and explicitly request the generated module. The cache key includes the runtime ABI so a compiler update can regenerate code while preserving replay identifiers.
- **Compilation.** Rust emits WebAssembly functions for SH-2, Motorola 68000, SCU DSP and SCSP DSP code. A bounded boot inspection runs already compiled code without controller input to discover additional code loaded into RAM. Each pass discards its temporary machine state and builds an updated module before playback. Analysis also looks for code sections in map resources and small instruction tables referenced by word stores. The linker can select an already compiled sequence only when its instructions and delay slots match RAM.
- **Execution.** The compiler emits a field scheduler that invokes the processing units in scanline order with the same cycle budgets as the diagnostic slice runner. The two SH-2s take turns in the same worker. They share memory and yield at deterministic cycle boundaries. The compiler maps known SH-2 branches and 68000 instruction sequences to direct Wasm calls. Each call checks remaining cycles and the live destination before charging instruction costs. Other transfers use the checked function table. Both paths execute precompiled code. Verified 256-byte work RAM pages remain valid until a write. Mixed pages and blocks that cross page boundaries use individual byte comparisons. A CPU can account for repeated polling within its current slice when the repeated iterations have predictable effects. The scheduler still visits the next processor at the same cycle boundary. An unknown SH-2 block stops execution. A sound CPU fault can leave the picture running without sound. The player implements device behavior and timing in software.
- **Generated code.** For SH-2 blocks with repeated register accesses, a compiler pass selects Wasm locals, initializes them before the entry switch and writes back changes on exit. Blocks with early returns or calls that can observe or change registers keep the register file in memory. Generated helpers access high work RAM and sound RAM directly. SH-2 stores invalidate code and cancel polling shortcuts. Device accesses, timed low RAM reads and writes spanning code pages go through the runtime.
- **Video and audio.** The execution worker publishes video data through a shared buffer. The two video processors track writes in 16 KiB pages. Changes accumulate until publication. VDP1 tracks live writes separately from the displayed list and refreshes the full list on manual buffer exchanges. Contiguous DMA from work RAM into a single video bank can copy the whole range at once. A rendering worker draws to OffscreenCanvas and sends 8-bit sprite indices in packed form when the framebuffer uses that format. On hardware with WebGPU it checks two generated scenes against the Wasm renderer, then composites supported fields in a fragment shader. The CPU handles sprite rasterization and interlace history. In manual display mode, the renderer can reuse the displayed raster until the next bank exchange. For rotation lines on parameter table A with at most one coefficient boundary per line, Wasm sends a fixed-point origin and step for each axis and the exact split column when needed. The shader reconstructs the coordinates and samples the map. Other rotation modes retain the per-dot Wasm sampler. The shader expands low-resolution sprites when full-size history is unnecessary. It also handles normal background mosaic, line colors, vertical cell scroll, line scroll and sprite windows. Both renderers use per-line color offsets when the game changes them during a field. Rotation backgrounds with mosaic, line colors or window-based parameter switching still use Wasm composition. The player can also run entirely in software with Canvas 2D. Add `?video=software` to the URL to compare paths. Debug reports how many fields used GPU composition. This measures frame submissions. Physical refresh rates can differ. Audio analysis checks embedded and packed effect banks. A compiled mixer can read a different coefficient per step while its operation and routing remain fixed. An AudioWorklet consumes stereo samples from a separate queue. The CPU worker adjusts its pacing to keep about six fields buffered, temporarily increasing the target by up to three fields after a burst of slow execution. Each video snapshot includes its scheduled time. After capturing a snapshot the renderer can defer an early submission by up to 15 ms to smooth variable workloads. Late frames and single steps proceed immediately. The display filters affect presentation only.
- **Parallel audio.** The optional sound worker instantiates the same compiled module with its own Rust runtime. It receives immutable 68000 driver images and effects tables at startup. The machine starts from reset with a separate sound RAM. A 260 KiB shared ring carries time-stamped writes, CD audio samples and results. The execution worker normally publishes every eight scanlines. It waits at sound reads, interrupt status accesses, relevant DMA or interrupt boundaries and the end of each field. The sound worker runs the generated audio range, keeping the SCSP timer, sound CPU and effects in order. It returns stereo PCM before video publication. Both SH-2s still share a single execution worker. Replays use the selected audio setting from boot. CPU scheduling, frequent synchronization and the additional Wasm instance can outweigh the gain. The setting is experimental, particularly around sound driver faults and mid-field changes to CD playback.
- **Cartridges.** The bus implements 512 KiB Power Memory and 1 MiB and 4 MiB volatile RAM. Every boot inspection and launch uses the selected cartridge. The browser stores Power Memory separately from internal RAM. Replay files include the initial cartridge save memory when attached.
- **Storage.** IndexedDB holds generated modules, internal backup RAM, replay slots and optional media copies in separate stores. Clearing the compilation cache preserves saves. Storage belongs to the browser origin, so the hosted site and a development server have separate data.
- **Replay.** A slot contains the initial backup RAM, controller transitions and the target field. The player runs forward without presenting intermediate frames and checks the CPU program counters and disc position. Restored sessions disable backup RAM autosave. Keep backups of important saves. Portable `.srp` files (up to 16 MiB) include a program identifier and SHA-256 checksum. Import validates the size, program, checksum, metadata and event order. Different compiler builds can reject or diverge from older replays.

## Packaging and deployment

After changing dependencies, run `python3 aot/package.py --web-notices > build/web-notices.txt` from the workspace root with the dependencies cached and the `build` directory present. Review the changes, copy the result to `THIRD-PARTY.txt` and rebuild the Web player. Native builds generate their own target-specific notices.

Run `python3 aot/package.py` after building to create the source and Web archives and their checksums under `dist/`. To run an extracted Web archive on a development machine, use `python3 serve.py` from that directory.

GitHub Actions tests pushes to `main` and pull requests. A successful build on `main` deploys only the player files listed in `aot/site_assets.py`. The build generates integrity hashes for the service worker, which caches the player and applies isolation headers within its own scope. It never adds user-selected media to that cache.

For a self-hosted installation, serve the generated directory over HTTPS. The page requires shared memory, Web Workers, WebAssembly and OffscreenCanvas. A server can set `Cross-Origin-Opener-Policy: same-origin` and `Cross-Origin-Embedder-Policy: require-corp` directly.

## Implementation limits

The boot loader, bus contention, caches, display timing and audio effects are approximations. Arbitrary self-modifying code, standalone BIOS boot, live disc swapping and executable cartridge code are unsupported. The current presentation layer targets browsers.

## Native players

The experimental native targets are Apple Silicon Macs and ARM64 Android devices. Run the build commands from the repository root with current stable Rust through rustup and Python 3. Use a local CHD, ISO or single data-track BIN and your own uncompressed 512 KiB BIOS. The diagnostic disc below works without a BIOS. Keep the original files accessible until you close the player.

### Shared execution and graphics

| Component | Web | macOS | Android |
| --- | --- | --- | --- |
| Generated CPU code | WebAssembly | ARM64 | ARM64 |
| Video transport | Shared buffer and page masks | Three reusable snapshots | Three reusable direct buffers |
| VDP1 rasterization | Wasm, SIMD128 index packing | Parallel rows, NEON index packing | Parallel rows, NEON index packing |
| VDP2 composition | WebGPU | wgpu on Metal | wgpu on Vulkan |
| Display | OffscreenCanvas | SDL window and Metal layer | SurfaceView and ANativeWindow |
| Audio output | AudioWorklet | SDL | AudioTrack |

The Wasm emitter and the ARM64 scheduler share scanline budgets in `src/timing.rs`. Memory access, interrupts and audio bus events use the same Rust machine. They keep SH-2 execution ordered within a single thread. Native threads share an immutable ARM64 image. A separate sound machine can execute the compiled 68000 and effects program and exchange ordered events with the main machine. Reads, interrupt observations and field completion synchronize the machines. The extra scheduling overhead can cause underruns, so native players default to processing sound on the main CPU thread.

The Web runtime requires WebAssembly SIMD. In 8-bit sprite mode the renderer packs 16 palette indices per vector operation before GPU upload. The original field history stays in 16-bit words. Native players with at least three available CPUs share a pool of up to three workers between VDP1 and software VDP2 rendering. Each VDP1 worker reads the same command list in order and writes a disjoint range of rows. This preserves blending order and the command budget. If the pool is unavailable, one thread draws all rows.

Rust prepares sprites, field history, layer parameters and rotation data. All three players consume the same packet layout and integer shader in `web/saturn.wgsl`. Native hosts embed the shader at build time and use a second pass to scale the guest texture to a 4:3 viewport. They never need to read back the composed image during playback. Unsupported layer combinations use software composition for that field. Native players can also start in software if GPU initialization fails.

Video writes mark 16 KiB pages. Native publication accumulates a separate mask per retained buffer, including changes since that particular buffer last circulated. The GPU tracks changes since its last successful upload, including fields handled by the software path. Registers and palettes are copied each time. A full queue can skip video while execution continues.

### macOS

Install Xcode Command Line Tools and Homebrew SDL2. The build bundles SDL and its notices in a locally signed app.

```sh
brew install sdl2
sh aot/desktop.sh
open "dist/Saturn AOT.app"
```

Select the disc in the first dialog. Choose the BIOS in the second dialog or cancel that dialog to boot directly. You can also pass file paths to the command-line player.

```sh
dist/saturn "/path/to/disc.chd" --bios "/path/to/bios.bin"
```

Use the arrow keys, Enter for Start, Z/X/C for A/B/C, A/S/D for X/Y/Z and Q/W for L/R. Space pauses and resumes, F11 toggles full screen and Escape exits. Losing focus pauses interactive playback. The build uses an ad hoc signature for local use. Set `SATURN_SOFTWARE=1` before launching the command-line player to compare with CPU composition. Set `SATURN_PARALLEL_AUDIO=1` to test the experimental sound thread. The Metal worker submits GPU work before waiting for its next presentation deadline.

### Android

Use JDK 17, Android SDK Platform 35, Build Tools 35.0.0, NDK 26.1.10909125 and zip. Set `ANDROID_HOME` and optionally `ANDROID_NDK_HOME` if the SDK and NDK live outside the default macOS SDK directory. The APK targets arm64-v8a, API 28 and newer. The script creates a local development signing key under `build/android`. Keep it private. This signing configuration is for local testing only.

```sh
rustup target add --toolchain stable aarch64-linux-android
sh aot/android/build.sh
```

Install `dist/saturn-arm64.apk`. Select **Choose BIOS** and then **Open disc**. Use a local file provider with seekable descriptors. The player supports the on-screen controls, keyboard mapping above and Android digital controller buttons. Rotate for landscape. Pause before switching apps and use **Close** to return to the picker.

To test with a dedicated ARM64 Android Virtual Device, start it in Android Studio, check its emulator serial and substitute that serial below. The explicit target keeps the commands off connected phones.

```sh
python3 aot/tests/native_fixture.py
adb -s emulator-5554 install -r dist/saturn-arm64.apk
adb -s emulator-5554 push build/aot/pad-signal.iso /sdcard/Download/
adb -s emulator-5554 shell am start -n io.github.takahirox.recompiler/.Player
```

Open the diagnostic from Downloads without a BIOS. It produces a low-level test signal. Hold Start to change the blue field to red. Release it to return to blue. Check pause, resume, rotation and **Play last selection**. A warm start shows **Cached**. The frame counter shows the active renderer. **Vulkan · CPU** means that the current field used CPU composition followed by Vulkan presentation. The **Parallel audio** option applies when opening a disc. Leave it off if playback stutters. The emulator's graphics driver, audio clock and host load affect frame submissions.

### Verification on Apple Silicon

```sh
sh aot/cargo.sh test --release --locked --test native -- --nocapture
sh aot/cargo.sh test --release --locked --lib compare_composition -- --ignored --nocapture
sh aot/desktop.sh
dist/saturn build/aot/pad-signal.iso --frames 180 --start-at 60
sh aot/build.sh
node aot/tests/native_parity.mjs
```

The optional GPU test requires a real adapter. It compares all channels of 48 generated images against CPU rendering and times two output sizes. The Rust integration test generates original disc fixtures and checks cold and cached runs, corruption recovery, both SH-2s, interrupts, the 68000, SCU transfers, SCSP, video, input and backup RAM. The Node comparison uses a fresh temporary home and compares hashes of CPU state, stereo PCM and every output pixel against the single-worker Web implementation. It also accepts a disc path and optional BIOS path. Use `FRAMES` and `START` for field count and Start timing. The desktop player accepts `--headless --frames 600` for unpaced CPU and software raster timings. Those timings exclude device playback, window presentation and first-load compilation.

### Native implementation and limits

The Rust compiler feeds each statically translated integer function directly into the ARM64 backend. The shared intermediate representation uses Wasm operator encoding. The native player runs without a browser, a Wasm engine or an instruction interpreter. BIOS boot can require several inspection passes using already compiled code. Each pass discards its machine state. The final code is immutable during play. Known 68000 instruction sequences use direct ARM64 branches. Each branch checks the remaining cycle budget and the current instruction bytes. Changed destinations return to the checked linker. An unknown SH-2 target stops execution.

Native software composition can divide the picture into 16-line bands across up to three workers. The GPU path uses the same CPU sprite rasterizer. Android samples input on a 60 Hz clock after priming playback. It absorbs short bursts of jitter with a bounded delay after GPU submission. The FPS label measures submitted frames. Display scanout, battery use and sustained performance depend on the host.

On macOS the data directory is `~/Library/Application Support/Saturn AOT/`. Android uses app-private, non-backed-up storage. The `arm64` subdirectory holds authenticated, position-independent code. A cold load builds this cache, and a warm load still analyzes the disc and may repeat boot inspection. Clear only the code subdirectory with the app closed if space is needed. Keep the private key and cache on the generating device. Internal backup memory lives in `internal.bkr` and is saved periodically, on pause and on normal exit. Use one player instance at a time. Removing the Android app also removes its saves.

The native players currently support one controller and one disc file per session. Multi-file CUE, cartridge selection and replay slots remain Web features. Compatibility varies. Passing the comparison establishes agreement with the Web implementation for the tested input, without establishing hardware accuracy.
