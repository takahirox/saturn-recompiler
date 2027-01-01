// Local File objects are opened only by a dedicated worker.
const bytes = (rt, at, len) => new Uint8Array(rt.memory.buffer, at, len);
function request(req) {
  return new Promise((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}
async function cache() {
  const op = indexedDB.open("orbit-static", 1);
  op.onupgradeneeded = () => op.result.createObjectStore("modules");
  return request(op);
}
export async function backupStore() {
  const r = indexedDB.open("orbit-saturn-backup", 1);
  r.onupgradeneeded = () => r.result.createObjectStore("internal");
  const db = await request(r);
  db.onversionchange = () => db.close();
  return {
    async load(power = false) {
      const bytes = await request(
        db
          .transaction("internal")
          .objectStore("internal")
          .get(power ? "power" : "ram"),
      );
      if (
        bytes &&
        (!(bytes instanceof Uint8Array) ||
          bytes.length !== (power ? 524288 : 65536))
      )
        throw Error("Unexpected backup RAM size.");
      return bytes;
    },
    save(bytes, power) {
      const tx = db.transaction("internal", "readwrite");
      const store = tx.objectStore("internal");
      if (bytes) store.put(bytes, "ram");
      if (power) store.put(power, "power");
      return new Promise((ok, fail) => {
        tx.oncomplete = ok;
        tx.onabort = fail;
      });
    },
  };
}
// The page can only use files explicitly selected by the user. The Blob holds
// the File slices in CUE order and is read lazily by read_at.
export function cueLayout(text, files) {
  const bin = [],
    tracks = [];
  let current,
    track,
    size = 0,
    gap = 0;
  const fail = () => {
    throw Error("Check the CUE format, track order and BIN lengths.");
  };
  const sectors = (m, s, f) => {
    if (+s >= 60 || +f >= 75) fail();
    return +m * 4500 + +s * 75 + +f;
  };
  for (let line of text.split(/\r?\n/)) {
    line = line.trim();
    if (
      !line ||
      /^(REM|CATALOG|PERFORMER|TITLE|FLAGS|ISRC|SONGWRITER)\b/i.test(line)
    )
      continue;
    let m = line.match(/^FILE\s+(?:"([^"]+)"|(\S+))\s+BINARY$/i);
    if (m) {
      const name = (m[1] || m[2]).split(/[\\/]/).pop().toLowerCase();
      const matches = files.filter((f) => f.name.toLowerCase() === name);
      if (matches.length !== 1)
        throw Error("Select all BIN files referenced by the CUE sheet.");
      const file = matches[0];
      if (bin.includes(file) || !file.size || file.size % 2352) fail();
      current = { offset: size, length: file.size / 2352 };
      bin.push(file);
      size += current.length;
      track = null;
      continue;
    }
    m = line.match(/^TRACK\s+(\d+)\s+(AUDIO|MODE[12]\/2352)$/i);
    if (m) {
      const audio = m[2].toUpperCase() === "AUDIO";
      if (
        !current ||
        +m[1] !== tracks.length + 1 ||
        +m[1] > 99 ||
        audio !== tracks.length > 0
      )
        fail();
      track = { audio };
      tracks.push(track);
      continue;
    }
    if (!track) fail();
    m = line.match(/^(PREGAP|INDEX\s+\d+)\s+(\d+):(\d+):(\d+)$/i);
    if (!m) fail();
    const n = sectors(...m.slice(2));
    if (m[1].toUpperCase() === "PREGAP") {
      if (track.start !== undefined) fail();
      gap += n;
    } else if (+m[1].split(/\s+/)[1] === 1) {
      if (n >= current.length || track.start !== undefined) fail();
      track.source = current.offset + n;
      track.start = 150 + gap + track.source;
    }
  }
  if (
    !tracks.length ||
    tracks[0].start !== 150 ||
    bin.length !== files.length ||
    size + gap > 450000
  )
    fail();
  for (let i = 0; i < tracks.length; i++) {
    const t = tracks[i];
    t.end = tracks[i + 1]?.start ?? 150 + size + gap;
    if (!(t.start < t.end)) fail();
    // Exclude virtual gaps from the stored sector count.
    t.end = Math.min(
      t.end,
      t.start + (tracks[i + 1]?.source ?? size) - t.source,
    );
    if (!(t.start < t.end)) fail();
  }
  return { bin, tracks };
}
export async function media(files) {
  if (!Array.isArray(files)) files = [files];
  const cues = files.filter((f) => /\.cue$/i.test(f.name));
  if (files.length === 1 && !cues.length) return { file: files[0], tracks: [] };
  if (cues.length !== 1 || cues[0].size > 262144)
    throw Error("Select one CUE sheet and all matching BIN files.");
  const { bin, tracks } = cueLayout(
    await cues[0].text(),
    files.filter((f) => f !== cues[0]),
  );
  return { file: new Blob(bin), tracks };
}

export async function start(
  files,
  bios,
  mode = 1,
  progress = () => {},
  cartridge = 0,
  parallelAudio = false,
) {
  if (!crossOriginIsolated || typeof SharedArrayBuffer === "undefined")
    throw Error(
      "Open the Web player in a separate tab to enable shared memory.",
    );
  const { file, tracks } = await media(files);
  const reader = new FileReaderSync();
  let rt, sound, compiled;
  const runtime = await WebAssembly.compileStreaming(fetch("./orbit_aot.wasm"));
  rt = (
    await WebAssembly.instantiate(runtime, {
      env: {
        audio_bridge(kind, end, count) {
          return sound.publish(kind, end, count);
        },
        read_at(offset, at, n) {
          const b = reader.readAsArrayBuffer(
            file.slice(offset >>> 0, (offset >>> 0) + n),
          );
          bytes(rt, at, n).set(new Uint8Array(b));
          return b.byteLength;
        },
      },
    })
  ).exports;
  const t = performance.now();
  if (bios) {
    if (bios.size !== 524288)
      throw Error("Select an uncompressed 512 KiB BIOS.");
    const ptr = rt.bios();
    bytes(rt, ptr, bios.size).set(
      new Uint8Array(reader.readAsArrayBuffer(bios)),
    );
  }
  progress("Analyzing the disc and executable regions…");
  const open = (restart) => {
    const state = (bios ? mode : 0) | (restart ? 256 : 0);
    if (file.size > 0xffffffff || rt.open_image(file.size, state))
      throw Error(
        "Cannot read the boot area. Select a Saturn CHD, ISO or data track BIN.",
      );
    if (cartridge && !rt.select_cartridge(cartridge))
      throw Error("Unknown cartridge.");
    for (const t of tracks)
      if (!rt.add_track(t.start, t.end, t.source, +t.audio))
        throw Error("Invalid track information.");
  };
  open(false);
  let db;
  try {
    db = await cache();
  } catch {}
  let game,
    raw,
    hit = true,
    saved = true,
    passes = 0;
  const limits = bios ? inspectionLimits : [];
  try {
    for (;;) {
      const key =
        "boot-v13/" +
        (cartridge ? "cart-" + cartridge + "/" : "") +
        passes +
        "/" +
        Array.from(bytes(rt, rt.key(), 32), (x) =>
          x.toString(16).padStart(2, "0"),
        ).join("");
      let module, record;
      if (db)
        try {
          record = await request(
            db.transaction("modules").objectStore("modules").get(key),
          );
          if (record) {
            raw = record.raw;
            module = await WebAssembly.compile(raw);
          }
        } catch {}
      const cached = !!module;
      if (!cached) {
        hit = false;
        progress("Compiling to WebAssembly · pass " + (passes + 1));
        const size = rt.compile();
        raw = bytes(rt, rt.output(), size).slice().buffer;
        rt.release();
        module = await WebAssembly.compile(raw);
      }
      compiled = module;
      game = (await WebAssembly.instantiate(module, { rt })).exports;
      let more = false;
      if (passes < limits.length && (!cached || record.more)) {
        progress("Inspecting the boot sequence · pass " + (passes + 1));
        more = inspect(rt, game, limits[passes], (field, limit) =>
          progress(
            "Boot inspection · pass " +
              (passes + 1) +
              " · " +
              field +
              " / " +
              limit +
              " fields",
          ),
        );
        // No snapshot, CPU or backup state from the inspection is resumed.
        open(true);
      }
      if (!cached) {
        if (!db) saved = false;
        else
          try {
            const tx = db.transaction("modules", "readwrite");
            tx.objectStore("modules").put({ raw, more }, key);
            await new Promise((ok, fail) => {
              tx.oncomplete = ok;
              tx.onabort = fail;
            });
          } catch {
            saved = false;
          }
      }
      if (!more) break;
      passes++;
    }
  } finally {
    db?.close();
    rt.finish_loader();
  }

  if (parallelAudio) {
    progress("Starting the audio processor…");
    const { startSound } = await import("./transport.mjs");
    sound = await startSound(runtime, compiled, rt);
  }
  const st = (i) => sound?.stat(i) ?? rt.stat(i) >>> 0;
  const info = {
    program: Array.from(bytes(rt, rt.program_id(), 32), (n) =>
      n.toString(16).padStart(2, "0"),
    ).join(""),
    ms: performance.now() - t,
    bytes: raw.byteLength,
    hit,
    saved,
    blocks: st(9),
    passes,
    tracks: st(227),
    driver: st(195),
  };
  let f = 0;
  function field(pad = 0) {
    advance(rt, game, f, pad);
    sound?.finish();
    return ++f;
  }
  return {
    rt,
    runtime,
    closeSound: () => sound?.close(),
    field,
    info,
    st,
    backup: () => bytes(rt, st(225), 65536),
    power: () => (cartridge === 1 ? bytes(rt, st(251), 524288) : null),
    snapshot: () => bytes(rt, st(11), st(12)),
    // Avoid concatenating plot memory and current background data in Wasm
    // only to copy the entire snapshot again into shared memory.
    copyVideo(out) {
      const boundary = 0x80000;
      out.set(bytes(rt, st(249), boundary));
      out.set(bytes(rt, st(250), st(12) - boundary), boundary);
    },
    // Live transport only. The rasterizer reads VDP1 command/texture
    // memory, VDP2 and registers. It never samples the intervening aperture.
    publishVideo(out, flags) {
      const mask = rt.take_bg_dirty();
      const plotMask = rt.take_plot_dirty();
      if (flags) Atomics.store(flags, 5, plotMask);
      const plot = st(249),
        bg = st(250) + 0x80000;
      forEachPageRun(plotMask, (start, len) =>
        out.set(bytes(rt, plot + start, len), start),
      );
      forEachPageRun(mask, (start, len) =>
        out.set(bytes(rt, bg + start, len), 0x100000 + start),
      );
      out.set(bytes(rt, bg + 0x80000, st(12) - 0x180000), 0x180000);
      return mask;
    },
    status: () => ({
      f,
      err: st(0),
      active: st(13),
      master: st(1),
      slave: st(2),
      ops: st(3),
      ops2: st(4),
      cd: st(8),
      soundpc: st(192),
      sound: st(193),
      samples: st(198),
      cdAudio: st(230),
      cdPeak: st(229),
      effects: st(244),
      fxMissing: st(245),
      dsp: st(237),
      dspUnknown: st(238),
      soundOps: st(194),
      running: st(196),
    }),
    audio: (copy = true) => {
      if (!st(224)) return null;
      const view = sound
        ? sound.pcm()
        : new Int16Array(rt.memory.buffer, st(199), st(224));
      return copy ? view.slice() : view;
    },
  };
}
// Each VDP has 32 pages of 16 KiB. Collapse adjacent changes into one copy.
// Limit fragmentation by copying the remaining tail on the fifth run.
export function forEachPageRun(mask, copy) {
  if (!mask) return;
  if ((mask | 0) === -1) return copy(0, 0x80000);
  let pages = mask | 0;
  let runs = 0;
  while (pages) {
    const start = 31 - Math.clz32(pages & -pages);
    const remaining = ~(pages >>> start);
    const end =
      ++runs === 5 ? 32 : start + 31 - Math.clz32(remaining & -remaining);
    copy(start << 14, (end - start) << 14);
    if (end === 32) break;
    pages &= -1 << end;
  }
}

export async function renderer(runtime) {
  const v = (
    await WebAssembly.instantiate(runtime, {
      env: {
        audio_bridge() {
          throw Error("Unexpected audio access in renderer.");
        },
        read_at() {
          return 0;
        },
      },
    })
  ).exports;
  const input = v.video_input(),
    output = v.pixels();
  return function (snapshot, captured, gpu = false, dirty, plotDirty = -1) {
    const dst = bytes(v, input, snapshot.length);
    if (dirty === undefined) dst.set(snapshot);
    else {
      forEachPageRun(plotDirty, (start, len) =>
        dst.set(snapshot.subarray(start, start + len), start),
      );
      forEachPageRun(dirty, (start, len) =>
        dst.set(
          snapshot.subarray(0x100000 + start, 0x100000 + start + len),
          0x100000 + start,
        ),
      );
      dst.set(snapshot.subarray(0x180000), 0x180000);
    }
    // Once copied, the producer may queue one more field during rasterization.
    captured?.();
    const size = gpu && v.gpu_field();
    if (size) {
      const w = size >>> 16,
        h = size & 65535;
      const buffer = v.memory.buffer;
      const words = new Uint32Array(buffer, output, 16)[15];
      const packet = new Uint32Array(buffer, output, words);
      const Indices = packet[227] ? Uint8Array : Uint16Array;
      return {
        w,
        h,
        packet,
        sprites: new Indices(
          buffer,
          v.gpu_sprites(),
          (w >> packet[228]) * (h >> packet[229]),
        ),
        vram: new Uint8Array(buffer, input + 0x100000, 0x80000),
      };
    }
    const wh = v.render(),
      w = wh >>> 16,
      h = wh & 65535;
    return {
      w,
      h,
      pixels: new Uint8ClampedArray(v.memory.buffer, output, w * h * 4),
    };
  };
}

export const inspectionLimits = [480, 576, 1024, 1210];
export function advance(rt, game, f, pad) {
  rt.input(pad, 0);
  game.field(f);
}

// Run only code produced before this pass. End and discard the entire
// inspection machine before building a new immutable module for playback.
export function inspect(rt, game, limit = 240, onStep) {
  // A first SCU program can be replaced at the transition into video.
  // Keep the longer inspection window for discs that installed one.
  if (limit >= 1024 && rt.stat(239)) {
    limit = Math.max(limit, inspectionLimits.at(-1));
  }
  for (let i = 0; i < limit; i++) {
    if (onStep && i % 60 === 0) onStep(i, limit);
    advance(rt, game, i, 0);
    if (rt.stat(0)) break;
    // Some drivers replace the mix program between logos and the movie.
    // Capture complete snapshots before this disposable run is discarded.
    if ((i + 1) % 16 === 0 && rt.inspect_effects() >= 2 && limit >= 480) {
      limit = Math.max(limit, inspectionLimits.at(-1));
    }
  }
  return !!rt.inspect_loader();
}

// A pointer click can begin and end between two input samples. Keep Start
// through a pair of fields for programs that poll on alternate fields.
export class Pad {
  bits = 0;
  start = 0;
  update(bits, reset) {
    if (reset) this.start = 0;
    else if (bits & ~this.bits & 0x800) this.start = 2;
    this.bits = bits;
  }
  sample() {
    if (!this.start) return this.bits;
    this.start--;
    return this.bits | 0x800;
  }
}

// Estimate the audio consumed during bursts of slow fields. Build up to
// three extra fields of headroom for the next burst, then release that
// reserve over ten seconds. Only producer scheduling changes.
export class AudioPacer {
  debt = 0;
  reserve = 0;
  adjust(ms, buffered) {
    if (buffered === null) {
      this.debt = this.reserve = 0;
      return 0;
    }
    this.debt = Math.min(2205, Math.max(0, this.debt + ms * 44.1 - 735));
    this.reserve = Math.max(this.debt, this.reserve - 2205 / 600);
    return Math.max(-4, Math.min(3, (buffered - 4410 - this.reserve) / 630));
  }
}

// Target the producer's clock, including its audio adjustments. A cheap
// field following an expensive one should not be submitted in a burst.
// The high-water mark drops by 5 ms per second. Delay only presentation,
// never simulation or sound, and never accumulate a queue of old images.
export class PresentationClock {
  peak = 0;
  previous = 0;
  delay(due, now) {
    const elapsed = now - due;
    if (!due || due <= this.previous || due - this.previous > 50) this.peak = 0;
    this.previous = due;
    this.peak = Math.min(25, Math.max(0, elapsed, this.peak - 1 / 12));
    return due ? Math.min(15, Math.max(0, this.peak - elapsed)) : 0;
  }
}

// The renderer publishes the submission count after the interval. Leave
// eight spare positions for concurrent writes during the periodic read.
export function submissionStats(intervals, drawn, start) {
  const count = Math.min(120, drawn - start - 1);
  if (count < 1) return null;
  const samples = new Uint32Array(count);
  let late = 0;
  for (let i = 0; i < count; ++i) {
    const us = Atomics.load(intervals, (drawn - i - 1) & 127);
    samples[i] = us;
    if (us > 25000) late++;
  }
  samples.sort();
  return { count, late, p95: samples[Math.ceil(count * 0.95) - 1] / 1000 };
}

// Single producer (CPU worker) and single consumer (audio rendering thread).
// Counters are stereo frame offsets modulo 2^32. Publish the write cursor
// after the data and the read cursor after all interpolation reads.
const capacity = 16384,
  mask = capacity - 1,
  lead = 3675;
export class PcmQueue {
  constructor(memory = new SharedArrayBuffer(64 + capacity * 4)) {
    this.memory = memory;
    this.state = new Int32Array(memory, 0, 16);
    this.samples = new Int16Array(memory, 64);
    this.active = false;
    this.fraction = 0;
    this.fade = 0;
    this.epoch = 0;
    this.recovering = false;
  }
  get buffered() {
    return (Atomics.load(this.state, 0) - Atomics.load(this.state, 1)) >>> 0;
  }
  enable(on) {
    // Mark the flush boundary before enabling new writes. A packet
    // produced after resume must survive the first audio callback.
    Atomics.store(this.state, 10, Atomics.load(this.state, 0));
    Atomics.store(this.state, 2, on ? 0 : 1);
    Atomics.add(this.state, 3, 1);
  }
  write(data) {
    const s = this.state,
      end = Atomics.load(s, 0) >>> 0,
      n = data.length >> 1;
    if (Atomics.load(s, 2)) return;
    if (n + this.buffered > capacity) {
      Atomics.add(s, 5, 1);
      return;
    }
    const i = (end & mask) * 2;
    const first = Math.min(data.length, this.samples.length - i);
    this.samples.set(data.subarray(0, first), i);
    if (first < data.length) this.samples.set(data.subarray(first), 0);
    Atomics.store(s, 0, end + n);
  }
  read(left, right, rate) {
    left.fill(0);
    right.fill(0);
    const s = this.state,
      end = Atomics.load(s, 0) >>> 0;
    let pos = Atomics.load(s, 1) >>> 0,
      avail = (end - pos) >>> 0;
    const epoch = Atomics.load(s, 3);
    if (this.epoch !== epoch || Atomics.load(s, 2)) {
      this.epoch = epoch;
      this.recovering = false;
      const boundary = Atomics.load(s, 10) >>> 0;
      if (Atomics.load(s, 2)) Atomics.store(s, 1, end);
      else if ((boundary - pos) >>> 0 <= avail) Atomics.store(s, 1, boundary);
      this.active = false;
      this.fade = this.fraction = 0;
      return;
    }
    if (!this.active && avail < lead) {
      if (this.recovering) Atomics.add(s, 11, left.length);
      return;
    }
    this.active = true;
    this.recovering = false;
    Atomics.store(s, 12, rate);
    const step = 44100 / rate;
    let level = 0,
      played = 0;
    for (let j = 0; j < left.length; j++) {
      if (avail < Math.max(2, Math.ceil(step))) {
        Atomics.add(s, 4, 1);
        Atomics.add(s, 11, left.length - j);
        this.recovering = true;
        this.active = false;
        this.fade = this.fraction = 0;
        pos = end;
        break;
      }
      const i = (pos & mask) * 2,
        k = ((pos + 1) & mask) * 2;
      const frac = this.fraction,
        v = this.samples;
      this.fade = Math.min(1, this.fade + 1 / 64);
      const gain = (this.fade * Math.min(1, (avail - 1) / 64)) / 32768;
      left[j] = (v[i] + (v[k] - v[i]) * frac) * gain;
      right[j] = (v[i + 1] + (v[k + 1] - v[i + 1]) * frac) * gain;
      level = Math.max(level, Math.abs(left[j]), Math.abs(right[j]));
      this.fraction += step;
      const take = this.fraction | 0;
      this.fraction -= take;
      pos = (pos + take) >>> 0;
      avail -= take;
      played++;
    }
    Atomics.store(s, 1, pos);
    Atomics.add(s, 6, 1);
    if (level > 0) Atomics.add(s, 7, 1);
    if (level * 32768 > Atomics.load(s, 8))
      Atomics.store(s, 8, Math.round(level * 32768));
    Atomics.add(s, 9, played);
  }
  stats() {
    const val = (i) => Atomics.load(this.state, i) >>> 0;
    return {
      count: val(6),
      nonzero: val(7),
      peak: val(8) / 32768,
      underruns: val(4),
      starvedMs: Math.round((1000 * val(11)) / Math.max(1, val(12))),
      overruns: val(5),
      played: val(9),
      queued: Math.round(this.buffered / 44.1),
    };
  }
}
if (typeof registerProcessor === "function") {
  registerProcessor(
    "orbit-output",
    class extends AudioWorkletProcessor {
      constructor(options) {
        super();
        this.queue = new PcmQueue(options.processorOptions.memory);
      }
      process(_, outputs) {
        if (outputs[0].length === 2)
          this.queue.read(outputs[0][0], outputs[0][1], sampleRate);
        return true;
      }
    },
  );
}
