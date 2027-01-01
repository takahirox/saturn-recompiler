// Compare observable state, stereo samples and complete RGBA fields.
// A fresh private home isolates the comparison from the player's saves.
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { closeSync, fstatSync, mkdtempSync, openSync, readFileSync, readSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import assert from "node:assert/strict";
import { inspect, inspectionLimits } from "../web/engine.mjs";

const [file = "build/aot/pad-signal.iso", bios] = process.argv.slice(2);
const fields = Number(process.env.FRAMES || 120);
const start = Number(process.env.START || 60);
const home = mkdtempSync(join(tmpdir(), "native-parity-"));
let expected;
try {
  const args = [file, "--headless", "--frames", String(fields), "--start-at", String(start)];
  if (bios) args.push("--bios", bios);
  const stdout = execFileSync("dist/saturn", args, {
    encoding: "utf8",
    env: { ...process.env, HOME: home, SATURN_VERIFY: "1" },
  });
  expected = stdout.split("\n").filter((s) => s.startsWith("check "));
} finally {
  rmSync(home, { recursive: true });
}
const fd = openSync(file, "r");
const length = fstatSync(fd).size;
const runtime = await WebAssembly.compile(readFileSync("dist/aot/orbit_aot.wasm"));
const rt = (await WebAssembly.instantiate(runtime, {
  env: {
    audio_bridge() { throw Error("Unexpected sound worker"); },
    read_at(offset, at, size) {
      return readSync(fd, new Uint8Array(rt.memory.buffer, at, size), 0, size, offset >>> 0);
    },
  },
})).exports;
if (bios) {
  const at = rt.bios();
  new Uint8Array(rt.memory.buffer, at, 524288).set(readFileSync(bios));
}
assert.equal(rt.open_image(length, bios ? 1 : 0), 0);
let game;
for (let pass = 0;; pass++) {
  const n = rt.compile();
  const compiled = await WebAssembly.compile(new Uint8Array(rt.memory.buffer, rt.output(), n));
  rt.release();
  game = (await WebAssembly.instantiate(compiled, { rt })).exports;
  if (!bios || pass === inspectionLimits.length) break;
  const more = inspect(rt, game, inspectionLimits[pass]);
  assert.equal(rt.open_image(length, 257), 0);
  if (!more) break;
}
rt.finish_loader();
const dest = rt.video_input(), pixels = rt.pixels();
const state = new Uint32Array(4 + 48 + 3 + 24);
let digest = createHash("sha256");
for (let f = 0; f < fields; f++) {
  rt.input(f >= start && f < start + 5 ? 2048 : 0, 0);
  game.field(f);
  assert.equal(rt.stat(0), 0);
  let index = 0;
  for (const [a, b] of [[1,5],[16,64],[192,195],[200,224]]) {
    for (let i = a; i < b; i++) state[index++] = rt.stat(i);
  }
  digest.update(state);
  const pcm = new Int16Array(1470);
  pcm.set(new Int16Array(rt.memory.buffer, rt.stat(199), rt.stat(224)));
  digest.update(pcm);
  const ptr = rt.stat(11), size = rt.stat(12);
  const data = new Uint8Array(rt.memory.buffer, dest, size);
  data.set(new Uint8Array(rt.memory.buffer, ptr, size));
  data[0x1813f9] = 1;
  const dims = rt.render();
  digest.update(new Uint32Array([dims]));
  digest.update(new Uint8Array(rt.memory.buffer, pixels, (dims >>> 16) * (dims & 65535) * 4));
  if ((f+1) % 60 === 0 || f+1 === fields) {
    assert.equal("check " + (f+1) + " " + digest.digest("hex"), expected.shift());
    digest = createHash("sha256");
  }
}
closeSync(fd);
assert.equal(expected.length, 0);
console.log("Native and Web match through", fields, "fields");
