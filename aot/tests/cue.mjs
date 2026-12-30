import assert from "node:assert/strict";
import { cueLayout } from "../web/engine.mjs";
const main = { name: "main.bin", size: 2352 * 900 };
const audio = { name: "voice.bin", size: 2352 * 1200 };
const base =
  'FILE "MAIN.BIN" BINARY\r\n TRACK 01 MODE1/2352\n INDEX 01 00:00:00\n';
const split =
  base +
  'FILE "voice.bin" BINARY\n TRACK 02 AUDIO\n INDEX 00 00:00:00\n INDEX 01 00:02:00';
const { bin, tracks } = cueLayout(split, [audio, main]);
assert.deepEqual(bin, [main, audio]);
assert.deepEqual(tracks[1], {
  audio: true,
  start: 1200,
  end: 2250,
  source: 1050,
});
const single = cueLayout(
  base + "TRACK 02 AUDIO\n FLAGS DCP\n PREGAP 00:02:00\n INDEX 01 00:08:00",
  [main],
);
assert.deepEqual(single.tracks[0], {
  audio: false,
  start: 150,
  end: 750,
  source: 0,
});
assert.deepEqual(single.tracks[1], {
  audio: true,
  start: 900,
  end: 1200,
  source: 600,
});
assert.throws(() => cueLayout(split, [main]));
assert.throws(() =>
  cueLayout(split.replace("00:02:00", "00:02:75"), [main, audio]),
);
assert.throws(() => cueLayout(base + "TRACK 02 AUDIO", [main]));
console.log(
  "CUE · single and split BIN, virtual and stored pregaps, invalid layouts passed",
);
