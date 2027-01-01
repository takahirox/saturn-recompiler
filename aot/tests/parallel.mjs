import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { Worker, isMainThread, parentPort } from "node:worker_threads";
import { startSound, soundStats } from "../web/transport.mjs";

// Run the production Worker protocol against generated media in Node.
if (!isMainThread) {
  globalThis.self = { postMessage: (msg) => parentPort.postMessage(msg) };
  await import("../web/sound.mjs");
  parentPort.once("message", (data) => self.onmessage({ data }));
} else {
  globalThis.Worker = class extends Worker {
    constructor() {
      super(new URL(import.meta.url));
      this.on("message", (data) => this.onmessage({ data }));
      this.on("error", (error) => this.onerror(error));
    }
  };
  const runtime = await WebAssembly.compile(
    readFileSync("dist/aot/orbit_aot.wasm"),
  );
  const disc = readFileSync("build/aot/audio.iso");
  // Have the SH-2 key on the voice after the first field has begun.
  const main = 19 * 2048;
  [0xd10f, 0xd210, 0x2121, 0xaffe, 9].forEach((word, i) =>
    disc.writeUInt16BE(word, main + i * 2),
  );
  disc.writeUInt32BE(0x25b00000, main + 64);
  disc.writeUInt32BE(0x1821, main + 68);
  async function create(parallel) {
    let sound;
    const rt = (
      await WebAssembly.instantiate(runtime, {
        env: {
          audio_bridge: (...args) => sound.publish(...args),
          read_at(offset, ptr, n) {
            new Uint8Array(rt.memory.buffer, ptr, n).set(
              disc.subarray(offset, offset + n),
            );
            return n;
          },
        },
      })
    ).exports;
    assert.equal(rt.open_image(disc.length, 0), 0);
    const size = rt.compile();
    const module = await WebAssembly.compile(
      new Uint8Array(rt.memory.buffer, rt.output(), size),
    );
    rt.release();
    const game = (await WebAssembly.instantiate(module, { rt })).exports;
    if (parallel) sound = await startSound(runtime, module, rt);
    const stat = (n) => sound?.stat(n) ?? rt.stat(n) >>> 0;
    return { rt, sound, stat, game };
  }
  const base = await create(false);
  const split = await create(true);
  try {
    const RAM = 0x25a00000,
      REG = 0x25b00000,
      SCU = 0x25fe0000;
    for (const { rt } of [base, split]) {
      for (let i = 0; i < 512; i += 4)
        rt.write(RAM + i, disc.readUInt32BE(20 * 2048 + i), 4);
      // Wrap the entire ring several times before the first read.
      for (let i = 0; i < 65536; i++) rt.write(RAM + 0x10000 + i, i, 1);
      assert.equal(rt.read(RAM + 0x1fffc, 4) >>> 0, 0xfcfdfeff);
      rt.write(0x2010001f, 6, 1);
      // A looping PCM slot reads the ramp in sound RAM.
      for (const [reg, value] of [
        [0x400, 0x20f],
        [6, 512],
        [8, 31],
        [10, 31],
        [22, 0xe000],
      ])
        rt.write(REG + reg, value, 2);
    }
    let audible = 0;
    for (let i = 0; i < 80; i++) {
      for (const { rt, sound, game } of [base, split]) {
        if (i === 4) {
          // Arm sound-request DMA while the SH-2 interrupt is masked.
          rt.write(0x06005100, 0x10203040, 4);
          for (const [reg, value] of [
            [0, 0x06005100],
            [4, 0x06005200],
            [8, 4],
            [12, 0x102],
            [20, 5],
            [16, 0x100],
          ])
            rt.write(SCU + reg, value, 4);
          rt.write(REG + 0x42a, 0x400, 2);
        }
        if (i === 13) {
          rt.write(REG + 0x42a, 0, 2);
          rt.write(SCU + 0xa4, ~64, 4);
        }
        if (i === 19) rt.write(0x2010001f, 7, 1);
        if (i === 22) rt.write(0x2010001f, 6, 1);
        if (i === 27) rt.write(SCU + 0xa0, 0xffff & ~64, 4);
        if (i === 31) rt.write(SCU + 0xa0, 0xffff, 4);
        rt.input(0, 0);
        game.field(i);
        sound?.finish();
        assert.equal(rt.stat(0), 0);
        assert.equal(!!(rt.stat(254) & 64), i >= 4 && i < 13);
        assert.equal(!!(rt.read(SCU + 0xa4, 4) & 64), i >= 4 && i < 13);
        if (i >= 4) assert.equal(rt.read(0x06005200, 4), 0x10203040);
      }
      for (const k of [1, 2, 3, 4, 254, ...soundStats])
        assert.equal(split.stat(k), base.stat(k), "field " + i + " stat " + k);
      const pcm = new Int16Array(
        base.rt.memory.buffer,
        base.stat(199),
        base.stat(224),
      );
      assert.deepEqual(split.sound.pcm(), pcm);
      if (pcm.some((v) => v)) audible++;
    }
    assert.ok(audible > 0);
    console.log("PASS parallel audio, PCM, ring wrap, IRQ, DMA and restart");
  } finally {
    await split.sound.close();
  }
}
