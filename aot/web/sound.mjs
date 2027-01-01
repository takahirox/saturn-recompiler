import { layout, slots, words, header, soundStats } from "./transport.mjs";

self.onmessage = async ({ data }) => {
  const { runtime, compiled, buffer, blocks } = data;
  const {
    posted,
    producerSleeping,
    consumerSleeping,
    done,
    result,
    failed,
    commands,
    stats,
    pcm,
  } = layout;
  const a = new Int32Array(buffer);
  try {
    const unexpected = () => {
      throw Error("Unexpected bus access in sound worker.");
    };
    const rt = (
      await WebAssembly.instantiate(runtime, {
        env: { read_at: unexpected, audio_bridge: unexpected },
      })
    ).exports;
    rt.sound_create(blocks);
    for (const [kind, bytes] of data.images) {
      const ptr = rt.sound_buffer(bytes.length);
      new Uint8Array(rt.memory.buffer, ptr, bytes.length).set(bytes);
      rt.sound_add(kind);
    }
    data.images = null;
    const events = rt.sound_connect(0);
    const game = (await WebAssembly.instantiate(compiled, { rt })).exports;
    const samples = new Int16Array(buffer, pcm, 1470);
    let ack = 0,
      first = true,
      line = 0;
    self.postMessage("ready");
    for (;;) {
      let spins = 0;
      while (Atomics.load(a, posted) === ack) {
        if (first || ++spins > 8192) {
          Atomics.store(a, consumerSleeping, 1);
          Atomics.wait(a, posted, ack);
          Atomics.store(a, consumerSleeping, 0);
          spins = 0;
        }
      }
      const pos = ack & (slots - 1);
      const cmd = a[commands + pos];
      const count = cmd & 4095,
        kind = cmd >>> 24,
        end = (cmd >>> 12) & 511;
      if (first) line = 0;
      if (end < line || end > 263 || count * 4 > words)
        throw Error("Invalid audio batch.");
      if (count) {
        const begin = header + pos * words;
        new Int32Array(rt.memory.buffer, events, count * 4).set(
          a.subarray(begin, begin + count * 4),
        );
      }
      rt.sound_packet(count, first);
      if (end > line) game.audio_range(line, end);
      line = end;
      // READ returns the last bus value. The two other fences return
      // interrupt times. END releases ownership of this field's samples.
      a[result] = rt.sound_result(end, kind === 1);
      first = kind === 3;
      if (first) {
        for (let k = 0; k < soundStats.length; k++)
          a[stats + k] = rt.stat(soundStats[k]);
        const n = rt.stat(224);
        if (n > samples.length) throw Error("Invalid PCM length.");
        samples.set(new Int16Array(rt.memory.buffer, rt.stat(199), n));
      }
      ack = (ack + 1) | 0;
      Atomics.store(a, done, ack);
      if (Atomics.load(a, producerSleeping)) Atomics.notify(a, done);
    }
  } catch (err) {
    Atomics.store(a, failed, 1);
    Atomics.notify(a, done);
    self.postMessage(String(err));
  }
};
