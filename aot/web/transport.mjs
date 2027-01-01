// One producer and one consumer own a ring of ordered B-bus batches.
// Each batch holds up to 1024 four-word transactions. Only the sequence
// counters and wake flags need atomics. END also publishes the PCM buffer.
export const slots = 16,
  words = 4096,
  header = 1024;
export const layout = {
  posted: 0,
  producerSleeping: 1,
  consumerSleeping: 2,
  done: 16,
  result: 17,
  failed: 18,
  stats: 32,
  commands: 96,
  pcm: 512,
};
export const soundStats = [
  192,
  193,
  194,
  196,
  197,
  198,
  224,
  244,
  245,
  247,
  248,
  ...Array.from({ length: 24 }, (_, i) => i + 200),
];

export async function startSound(runtime, compiled, rt) {
  const buffer = new SharedArrayBuffer(4 * (header + slots * words));
  const a = new Int32Array(buffer);
  const images = [];
  for (let kind = 0; kind < 2; kind++) {
    for (let j = 0; ; j++) {
      const n = rt.sound_image(kind, j);
      if (!n) break;
      images.push([
        kind,
        new Uint8Array(rt.memory.buffer, rt.output(), n).slice(),
      ]);
    }
  }
  rt.release();
  const worker = new Worker(new URL("./sound.mjs", import.meta.url), {
    type: "module",
  });
  try {
    await new Promise((resolve, reject) => {
      worker.onmessage = ({ data }) =>
        data === "ready" ? resolve() : reject(Error(data));
      worker.onerror = (e) => reject(Error(e.message));
      worker.postMessage(
        { runtime, compiled, buffer, images, blocks: rt.stat(9) },
        images.map(([, bytes]) => bytes.buffer),
      );
    });
  } catch (error) {
    worker.terminate();
    throw error;
  }
  const source = rt.sound_connect(8);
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
  let next = 0;
  function wait() {
    // Use a short spin for intra-field reads. Recheck the sequence in
    // Atomics.wait so a notification between the load and sleep is safe.
    for (let i = 0; ; i++) {
      const ack = Atomics.load(a, done);
      if (ack === next) return;
      if (Atomics.load(a, failed)) throw Error("Audio worker stopped.");
      if (i >= 8192) {
        Atomics.store(a, producerSleeping, 1);
        const timedOut = Atomics.wait(a, done, ack, 5000) === "timed-out";
        Atomics.store(a, producerSleeping, 0);
        if (timedOut && Atomics.load(a, done) === ack)
          throw Error("Audio worker timed out.");
        i = 0;
      }
    }
  }
  function publish(kind, end, count) {
    // Sequence arithmetic wraps at 32 bits. No slot is reused until
    // the consumer acknowledges all preceding work.
    if (((next - Atomics.load(a, done)) | 0) >= slots) wait();
    const pos = next & (slots - 1);
    if (count)
      a.set(
        new Int32Array(rt.memory.buffer, source, 4 * count),
        header + pos * words,
      );
    a[commands + pos] = (kind << 24) | (end << 12) | count;
    next = (next + 1) | 0;
    Atomics.store(a, posted, next);
    if (Atomics.load(a, consumerSleeping)) Atomics.notify(a, posted);
    if (!kind) return 0;
    wait();
    return a[result];
  }
  const indices = new Map(soundStats.map((id, i) => [id, stats + i]));
  const samples = new Int16Array(buffer, pcm, 1470);
  return {
    publish,
    finish: () => rt.sound_finish(),
    stat(id) {
      const index = indices.get(id);
      if (index !== undefined) return a[index] >>> 0;
    },
    pcm: () => samples.subarray(0, a[indices.get(224)]),
    close: () => worker.terminate(),
  };
}
