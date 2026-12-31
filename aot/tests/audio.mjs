import assert from "node:assert/strict";
import {
  AudioPacer,
  Pad,
  PcmQueue,
  PresentationClock,
  submissionStats,
  forEachPageRun,
} from "../web/engine.mjs";
import { Meter } from "./signal.mjs";
const pad = new Pad();
pad.update(0x800);
pad.update(0);
assert.deepEqual([pad.sample(), pad.sample(), pad.sample()], [0x800, 0x800, 0]);
pad.update(0x840);
assert.deepEqual(
  [pad.sample(), pad.sample(), pad.sample()],
  [0x840, 0x840, 0x840],
);
pad.update(0);
assert.equal(pad.sample(), 0);
pad.update(0x800);
pad.update(0, true);
assert.equal(pad.sample(), 0);
console.log("PASS: brief Start, held buttons and focus reset");
const producer = new PcmQueue(),
  consumer = new PcmQueue(producer.memory);
const l = new Float32Array(128),
  r = l.slice();
const read = (rate = 44100) => consumer.read(l, r, rate);
const silence = () => assert(!l.some(Boolean) && !r.some(Boolean));
const pcm = Int16Array.from({ length: 8192 }, (_, i) => (i % 2 ? -i : i + 101));
producer.state[0] = producer.state[1] = -100;
producer.write(pcm.subarray(0, 2048));
read();
silence();
assert.equal(consumer.buffered, 1024);
producer.write(pcm.subarray(2048));
read();
assert.equal(l[100], 301 / 32768);
assert.equal(r[100], -201 / 32768);
assert.equal(producer.buffered, 4096 - 128);
for (let i = 0; i < 32; i++) read();
silence();
assert.equal(producer.stats().underruns, 1);
assert.equal(producer.stats().starvedMs, 3);
assert.equal(producer.buffered, 0);
for (let i = 0; i < 5; i++) producer.write(pcm);
assert.equal(producer.stats().overruns, 1);
assert.equal(producer.buffered, 16384);
producer.enable(false);
read();
silence();
assert.equal(producer.buffered, 0);
producer.write(pcm);
assert.equal(producer.buffered, 0);
producer.enable(true);
producer.write(pcm);
read();
silence();
assert.equal(producer.buffered, 4096);
for (let i = 0; i < 10; i++) read(48000);
assert(Math.abs(4096 - producer.buffered - 1176) <= 1);
producer.enable(false);
producer.enable(true);
read();
silence();
assert.equal(producer.buffered, 0);
const meter = new Meter(),
  quiet = new Int16Array(4410 * 2);
meter.add(quiet);
for (let i = 0; i < 10; i++) meter.add(pcm);
meter.add(quiet);
meter.add(pcm);
const m = meter.report();
assert.equal(m.period, 0.0929);
assert(m.repeat > 0.8);
assert.equal(m.onset, 0.1);
assert.equal(m.quiet, 0.1);
assert.equal(m.samples, 11 * 4096 + 8820);
assert.equal(m.clipped, 0);
assert.equal(producer.stats().starvedMs, 3);
const noise = new Meter();
noise.add(new Int16Array(44100 * 4));
assert.equal(noise.report().onset, null);
assert.equal(noise.report().repeat, 0);
console.log(
  "PASS: stereo, cursor wrap, resampling, starvation, overflow, mute, resume and signal checks",
);

// All requested pages must be covered, including bit 31 and sparse runs.
for (const mask of [
  0,
  -1,
  0x55555555,
  0x7fffffff,
  0x80000001,
  ...Array.from({ length: 32 }, (_, n) => 1 << n),
]) {
  let covered = 0,
    last = 0,
    runs = 0;
  forEachPageRun(mask, (offset, bytes) => {
    assert(offset >= last && bytes > 0 && offset + bytes <= 524288);
    last = offset + bytes;
    for (let pos = offset; pos < last; pos += 16384)
      covered |= 1 << (pos >> 14);
    runs++;
  });
  assert.equal(covered & mask, mask | 0);
  assert(runs <= 5);
}
console.log("PASS incremental video page ranges");

const clock = new AudioPacer();
assert.equal(clock.adjust(10, 4410), 0);
assert(clock.adjust(42, 4410) < 0);
assert.equal(clock.adjust(200, 6615), 0);
for (let i = 0; i < 601; i++) clock.adjust(8, 4410);
assert.equal(clock.adjust(8, 4410), 0);
assert.equal(clock.adjust(12, 0), -4);
assert.equal(clock.adjust(12, 16384), 3);
assert.equal(clock.adjust(45, null), 0);
assert.equal(clock.adjust(10, 4410), 0);
console.log("PASS bounded audio headroom and recovery");

const display = new PresentationClock();
let previous;
for (let i = 0; i < 180; ++i) {
  const due = 5000 + (1000 / 60) * i;
  const ready = due + (i % 2 ? 4 : 16);
  const delay = display.delay(due, ready);
  assert(delay >= 0 && delay <= 15);
  if (previous) assert(Math.abs(ready + delay - previous - 1000 / 60) < 0.1);
  previous = ready + delay;
}
assert.equal(display.delay(8000, 8100), 0);
assert.equal(display.delay(8017, 8020), 15);
assert.equal(display.delay(8200, 8202), 0);
assert.equal(display.delay(0, 8220), 0);
assert.equal(display.delay(8230, 8232), 0);
console.log("PASS bounded presentation delay, late fields and pause reset");

const intervals = new Uint32Array(new SharedArrayBuffer(128 * 4));
intervals.fill(16667);
assert.equal(submissionStats(intervals, 101, 100), null);
intervals[100] = 500000;
assert.deepEqual(submissionStats(intervals, 102, 100), {
  count: 1,
  late: 0,
  p95: 16.667,
});
intervals.fill(26000, 0, 6);
intervals[127] = 25000;
assert.deepEqual(submissionStats(intervals, 134, 110), {
  count: 23,
  late: 6,
  p95: 26,
});
intervals[100] = 16667;
assert.deepEqual(submissionStats(intervals, 134, 0), {
  count: 120,
  late: 6,
  p95: 25,
});
console.log("PASS submission timing, pause boundaries and sample wrap");
