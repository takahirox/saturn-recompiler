# saturn-recompiler

[**Launch the Web demo**](https://takahirox.github.io/saturn-recompiler/)

An experimental Sega Saturn static recompiler written in Rust. It translates code from your disc into WebAssembly for the browser or ARM64 machine code for the [native macOS and Android players](aot/README.md#native-players).

## Play on the Web

Use a browser with WebAssembly SIMD, shared memory and OffscreenCanvas support.

1. Open the [Web demo](https://takahirox.github.io/saturn-recompiler/) in a new tab. The page may reload once to enable shared memory.
2. Choose **Insert Disc** and select a CHD, ISO or data-track BIN. For a multi-track image, select the CUE sheet and all its BIN files together.
3. Choose **Select BIOS** and open your own uncompressed 512 KiB Japanese Saturn BIOS. The included development tests can run without a BIOS.
4. Press **Play**. The first launch analyzes the disc and compiles the code. Later launches can reuse the browser’s cached WebAssembly.

Use a gamepad, touch controls or the keyboard. In landscape on a phone, the controls sit on either side of the picture. Rotate to portrait to move them below it.

The first row of **More** switches between **Fixed joystick**, **Floating joystick** and **D-pad**. Fixed uses the center of the circle. Floating measures from the initial contact, including starts beside the pad. Slide onto or between the curved action buttons, move into a gap to release, or hold several at once. You can also hide the pads, connect a second controller or keep the screen awake. On smaller screens, **More** also contains Reset, Save state and the display filter.

| Saturn control | Keyboard |
| --- | --- |
| D-pad | Arrow keys |
| Start | Enter |
| A, B, C | Z, X, C |
| X, Y, Z | A, S, D |
| L, R | Q, W |

Check the version in **More**. Use **Help → Check for updates** while online, then **More → Update and reload** when an update is ready. For older versions without this option, close all player tabs and the installed app, then reopen the demo. Your saves stay in browser storage.

## Check playback

The Web player runs sound processing in a separate worker by default and remembers your choice. This can reduce CPU time on multicore devices. If playback stutters, open **More → Playback**, turn off **Parallel audio on next start** and choose **Reset** to restart the game.

Open **More** during play to see the renderer, GPU composition share, frame submissions, CPU worker times and audio underruns. The CPU times show average and peak execution per field over the latest measurement interval. A 60 Hz field takes 16.7 ms. **Frame gap P95** shows the interval within which 95% of recent frames were submitted. The adjacent count shows how many of the last 120 intervals exceeded 25 ms. The browser and display can introduce additional delay. The audio queue can temporarily add up to 50 ms of headroom after a burst of slow fields. Auto uses WebGPU when available and checks it against the software renderer. To compare rendering paths, choose **Software** under **Renderer on next start** and press **Reset**. Reset restarts playback.

## Your files and saves

The player reads your files on your device. Disc images, BIOS files and generated game code stay in the browser. You can opt in to keeping local copies of your media. Use **Change** to save the current selection or search your copies by file name. **Clear** unloads a selection. **Remove** deletes the browser copy and leaves your original files intact.

Select a **Cartridge** under **More → Media** before starting or resetting. **Power Memory (512 KiB)** provides additional save space for compatible software. The 1 MiB and 4 MiB expansion RAM options provide temporary work memory, cleared on reset. The default is no cartridge.

Use **More → Save management** or **Advanced** to select and export internal backup RAM (32 KiB) or Power Memory (512 KiB) as separate raw `.bkr` files before clearing browser data. Importing replaces only the selected memory.

**Save state** offers 16 slots per disc, BIOS and cartridge configuration. Select **New state → Save** to capture a local preview and record your input and initial backup RAM. Loading a slot replays the session from boot, so longer sessions take longer to restore.

To transfer a replay, select its slot and choose **Export**. Start the matching disc, BIOS and cartridge in the other browser, then choose **Save state → New state → Import** and select the `.srp` file. Choose **Load** to restore it. The file includes your initial internal saves. Keep it private. Previews, disc and BIOS files and generated code stay in the original browser.

## Development

The players share the Rust disc analyzer, instruction selection, scanline budgets, hardware model and VDP2 composition shader. The browser uses WebGPU. The native players use wgpu with Metal on Apple Silicon and Vulkan on ARM64 Android. The Web player generates WebAssembly for the SH-2 CPUs, sound CPU and DSPs. The native players lower the same operations to ARM64. Execution and rendering run on separate threads. The player stops if an SH-2 reaches code it has not compiled.

[Build, test and architecture guide](aot/README.md) · [Third-party notices](THIRD-PARTY.txt)
