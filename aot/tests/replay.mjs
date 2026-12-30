import assert from "node:assert/strict";
import { exportReplay, importReplay, blankRam } from "../web/storage.mjs";
import { webcrypto } from "node:crypto";
globalThis.crypto ??= webcrypto;
const replay = {
  program: "ab".repeat(32),
  frame: 670,
  second: true,
  pc: 0x6004000,
  slave: 0xffffffff,
  cd: 42,
  date: Date.now(),
  events: Uint32Array.of(0, 0x80000000, 1, 0, 669, 1024),
  ram: blankRam(),
};
replay.ram[1001] = 77;
const blob = await exportReplay({ ...replay, preview: new Uint8Array(40000) });
assert.deepEqual(await importReplay(blob, replay.program), replay);
assert.equal(blob.size, 112 + 65536 + replay.events.byteLength + 32);
await assert.rejects(importReplay(blob, "ff".repeat(32)), /different program/);
await assert.rejects(importReplay(blob.slice(0, 100), replay.program), /size/);
const bad = new Uint8Array(await blob.arrayBuffer());
bad[1113] ^= 2;
await assert.rejects(importReplay(new Blob([bad]), replay.program), /Damaged/);
for (const changes of [
  { frame: 0 },
  { date: NaN },
  { second: 2 },
  { events: Uint32Array.of(6, 7, 6, 0) },
  { events: Uint32Array.of(671, 1) },
  { events: Uint32Array.of(670, 1) },
  { events: Uint32Array.of(3, 1, 2, 1) },
  { events: Uint32Array.of(1) },
]) {
  const invalid = await exportReplay({ ...replay, ...changes });
  await assert.rejects(importReplay(invalid, replay.program), /Invalid/);
}
console.log(
  "PASS replay round trip, program match, file integrity and event ordering",
);
