import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { renderer } from "../web/engine.mjs";

const runtime = await WebAssembly.compile(readFileSync("dist/aot/orbit_aot.wasm"));
const draw = await renderer(runtime);
const input = new Uint8Array(0x182400);
const words = new DataView(input.buffer);
const reg = (offset, value) => words.setUint16(0x181000 + offset, value);
reg(0, 0x81c3);
reg(0x200, 1);
reg(0x202, 8);

// Cross vector boundaries at both ends of each row. A different
// palette bank on the second field exposes damage to weave history.
const x = 659, y = 438, width = 40, height = 10;
[0, 0, 0xc0, 0x20, 128, 0x50a, x, y].forEach((v, i) =>
  words.setUint16(2 * i, v),
);
words.setUint16(32, 0x8000);
for (let i = 0; i < (width * height) / 2; i++)
  input[1024 + i] = ((2 * i) & 15) * 16 + ((2 * i + 1) & 15);
const expected = new Uint8Array(704 * 448);
for (let field = 0; field < 3; field++) {
  const bank = 0x20 + field * 16;
  words.setUint16(6, bank);
  reg(0x202, 8 | ((field & 1) << 2));
  reg(0x3f2, field);
  for (let j = 0; j < height; j++) {
    if (field && (j & 1) !== (field & 1)) continue;
    for (let i = 0; i < width; i++)
      expected[(y + j) * 704 + x + i] = bank | ((j * width + i) & 15);
  }
  const frame = draw(input, null, true);
  assert.equal(frame.packet[227], 1);
  assert.deepEqual(frame.sprites, expected);
}
console.log("PASS packed Wasm sprite indices and interlaced history");
