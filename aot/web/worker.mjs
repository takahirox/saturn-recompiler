import {
  start,
  backupStore,
  Pad,
  PcmQueue,
  AudioPacer,
  submissionStats,
} from "./engine.mjs";
const pad = new Pad();
let step = false,
  dump,
  checkpoint,
  finish;
let restartMeter = false;
let paused = false,
  muted = false,
  progressive = true;
onmessage = async ({ data }) => {
  if (data.dump) {
    const bytes = dump?.(data.dump === "power");
    data.port.postMessage(bytes);
    return;
  }
  if (data.checkpoint) {
    if (checkpoint) checkpoint();
    return;
  }
  if (data.finish) {
    if (finish) await finish();
    postMessage({ finished: true });
    return;
  }
  if (data.step) {
    if (paused) step = true;
    return;
  }
  if (data.control) {
    pad.update(data.pad, data.reset || data.paused || paused);
    if (paused !== data.paused) restartMeter = true;
    ({ paused, muted, progressive } = data);
    return;
  }
  try {
    const { file, bios, canvas, mode, persist, cartridge = 0 } = data;
    const queue = data.audioMemory ? new PcmQueue(data.audioMemory) : null;
    const engine = await start(
      file,
      bios,
      mode,
      (progress) => postMessage({ progress }),
      cartridge,
      data.parallelAudio,
    );
    const powerMemory = cartridge === 1;
    let powerRevision = 0;
    let store,
      revision = 0,
      pending = false;
    if (persist) {
      try {
        const db = await backupStore();
        const saved = await db.load();
        if (saved) engine.backup().set(saved);
        const savedCart = powerMemory && (await db.load(true));
        if (savedCart) engine.power().set(savedCart);
        store = db;
        postMessage({
          save:
            (saved ? "Loaded saved internal memory." : "Autosave enabled.") +
            (savedCart ? " Loaded Power Memory." : ""),
        });
      } catch {
        postMessage({
          save: "Could not read backup memory. Autosave disabled.",
        });
      }
    }
    const replay = data.replay;
    const second = replay ? replay.second : data.second;
    engine.rt.connect_second_pad(+!!second);
    let frame = 0,
      previous = 0;
    const events = [];
    if (replay) {
      // Only replay controller input. Never hydrate guest execution memory
      // from serialized native pointers or executable data.
      if (
        replay.program !== engine.info.program ||
        (replay.cartridge ?? 0) !== cartridge ||
        (powerMemory &&
          (!(replay.power instanceof Uint8Array) ||
            replay.power.length !== 524288)) ||
        !(replay.ram instanceof Uint8Array) ||
        replay.ram.length !== 65536 ||
        !Number.isSafeInteger(replay.frame) ||
        replay.frame < 1 ||
        replay.frame > 0xffffffff ||
        !(replay.events instanceof Uint32Array) ||
        replay.events.length % 2
      )
        throw Error("Incompatible save");
      store = null;
      engine.backup().set(replay.ram);
      if (powerMemory) engine.power().set(replay.power);
      postMessage({ save: "Restored session · RAM autosave off" });
    }
    const ram = engine.backup().slice(),
      power = engine.power()?.slice();
    if (replay) {
      let pos = 0;
      while (frame < replay.frame) {
        if (frame % 120 === 0)
          postMessage({ progress: "Replay · " + frame + " / " + replay.frame });
        if (pos < replay.events.length && replay.events[pos] === frame) {
          previous = replay.events[pos + 1];
          events.push(frame, previous);
          pos += 2;
        }
        frame = engine.field(previous);
        if (engine.st(0)) throw Error("Replay stopped at " + frame);
      }
      if (
        pos !== replay.events.length ||
        engine.st(1) !== replay.pc ||
        engine.st(2) !== replay.slave ||
        engine.st(8) !== replay.cd
      )
        throw Error("Replay diverged");
    }
    dump = (power) =>
      power ? engine.power()?.slice() : engine.backup().slice();
    checkpoint = () =>
      postMessage({
        checkpoint: {
          program: engine.info.program,
          cartridge,
          power,
          ram,
          events: Uint32Array.from(events),
          frame,
          second,
          pc: engine.st(1),
          slave: engine.st(2),
          cd: engine.st(8),
          date: Date.now(),
        },
      });
    let saving;
    finish = async () => {
      paused = true;
      engine.closeSound();
      await saving;
      flush();
      await saving;
    };
    function flush() {
      if (!store || pending) return;
      const next = engine.st(226),
        nextPower = powerMemory ? engine.st(252) : 0;
      if (next === revision && nextPower === powerRevision) return;
      pending = true;
      const internal = next !== revision ? engine.backup().slice() : null;
      const external =
        nextPower !== powerRevision ? engine.power().slice() : null;
      saving = store.save(internal, external).then(
        () => {
          revision = next;
          powerRevision = nextPower;
          pending = false;
          postMessage({
            save: [
              internal ? "Internal memory saved." : "",
              external ? "Power Memory saved." : "",
            ]
              .join(" ")
              .trim(),
          });
        },
        () => {
          store = null;
          postMessage({
            save: "Save failed. Check browser storage.",
          });
        },
      );
    }
    const memory = new SharedArrayBuffer(32 + engine.st(12));
    const flags = new Int32Array(memory, 0, 6),
      presentation = new Float64Array(memory, 24, 1),
      video = new Uint8Array(memory, 32);
    const intervals = new Uint32Array(new SharedArrayBuffer(128 * 4));
    const worker = new Worker("./render.mjs", { type: "module" });
    await new Promise((ok, fail) => {
      worker.onerror = (e) => fail(Error(e.message));
      worker.onmessage = ok;
      worker.postMessage(
        {
          runtime: engine.runtime,
          memory,
          intervals,
          canvas,
          software: data.software,
        },
        [canvas],
      );
    });
    let failed = false;
    worker.onmessage = ({ data }) => {
      if (data.lost && !failed) {
        failed = true;
        postMessage({ error: "GPU unavailable. Reload with ?video=software." });
      }
    };
    worker.onerror = (e) => {
      failed = true;
      postMessage({ error: "Rendering stopped. " + e.message });
    };
    postMessage({ info: engine.info });
    const silence = new Int16Array(735 * 2);
    const pacer = new AudioPacer();
    let work = 0,
      longest = 0,
      measured = 0;
    let read = 0,
      progress = performance.now();
    let deadline = performance.now(),
      last = deadline,
      seq = 0,
      resumed = 0,
      lastField = frame,
      slotStarts = 0,
      directPeak = 0;
    // Nested setTimeout(0) is clamped in Chromium. Post a task instead
    // when behind schedule so input messages still get their turn.
    const tasks = new MessageChannel();
    tasks.port1.onmessage = pump;
    function pump() {
      if (failed) return;
      try {
        if (paused && !step) {
          flush();
          deadline = performance.now();
          setTimeout(pump, 35);
          return;
        }
        // A suspended AudioContext must never stall the CPU/video workers.
        if (queue && !muted) {
          const cursor = Atomics.load(queue.state, 1);
          if (read !== cursor) {
            read = cursor;
            progress = performance.now();
          }
        }
        if (restartMeter) {
          restartMeter = false;
          last = deadline = performance.now();
          resumed = seq = Atomics.load(flags, 1);
          lastField = frame;
          work = longest = measured = 0;
        }
        const single = step && paused;
        step = false;
        const input = pad.sample() >>> 0;
        if (input !== previous) {
          events.push(frame, input);
          previous = input;
        }
        const begin = performance.now();
        const f = (frame = engine.field(input));
        const cost = performance.now() - begin;
        work += cost;
        longest = Math.max(cost, longest);
        measured++;
        slotStarts += engine.st(248);
        directPeak = Math.max(directPeak, engine.st(247));
        if (!Atomics.load(flags, 0)) {
          Atomics.store(flags, 4, engine.publishVideo(video, flags));
          // Private display metadata, outside the guest's MMIO ranges.
          video[0x1813f9] = Number(progressive);
          // Publish the deadline with the snapshot. Workers have different
          // time origins, so a relative performance.now() is insufficient.
          presentation[0] = single ? 0 : performance.timeOrigin + deadline;
          Atomics.store(flags, 0, 1);
          Atomics.notify(flags, 0);
        }
        const pcm = muted || single ? null : engine.audio(!queue);
        if (queue && !muted && !single) {
          queue.write(pcm ?? silence);
          if (pcm && pcm.length < silence.length)
            queue.write(silence.subarray(pcm.length));
        } else if (pcm) postMessage({ pcm }, [pcm.buffer]);
        const now = performance.now(),
          err = engine.st(0);
        if (
          err ||
          single ||
          now - last > 400 ||
          f === 1 ||
          f === replay?.frame + 1
        ) {
          flush();
          const drawn = Atomics.load(flags, 1);
          postMessage({
            state: {
              ...engine.status(),
              drawn,
              timing: single
                ? null
                : submissionStats(intervals, drawn, resumed),
              backend: Atomics.load(flags, 2),
              gpuFrames: Atomics.load(flags, 3),
              parallelAudio: data.parallelAudio,
              executionMs: work / measured,
              longestMs: longest,
              slotStarts,
              directPeak,
              progressive,
              rate:
                now - last < 50
                  ? "…"
                  : Math.round(((f - lastField) * 1000) / (now - last)),
              fps:
                now - last < 50
                  ? "…"
                  : Math.round(((drawn - seq) * 1000) / (now - last)),
            },
          });
          slotStarts = directPeak = work = longest = measured = 0;
          last = now;
          seq = drawn;
          lastField = f;
        }
        if (err) return;
        const adjust = pacer.adjust(
          now - begin,
          queue && !single && !muted && now - progress < 150
            ? queue.buffered
            : null,
        );
        deadline = Math.max(deadline + 1000 / 60 + adjust, now - 32);
        const delay = deadline - performance.now();
        if (delay < 2) tasks.port2.postMessage(0);
        else setTimeout(pump, delay);
      } catch (e) {
        postMessage({ error: e.message });
      }
    }
    pump();
  } catch (e) {
    postMessage({ error: String(e.message || e) });
  }
};
