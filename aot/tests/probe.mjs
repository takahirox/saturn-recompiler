import { Meter } from "./signal.mjs";
import { inspect, inspectionLimits } from "../web/engine.mjs";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
const E = process.env,
  hex = (v) => (v >>> 0).toString(16);
const runtime = await WebAssembly.compile(
  fs.readFileSync(E.WASM || "dist/aot/orbit_aot.wasm"),
);
const bios = E.BIOS && fs.readFileSync(E.BIOS);
for (const filename of process.argv.slice(2)) {
  const fd = fs.openSync(filename, "r");
  const rt = (
    await WebAssembly.instantiate(runtime, {
      env: {
        audio_bridge() {
          throw Error("Unexpected sound worker");
        },
        read_at(off, at, n) {
          return fs.readSync(
            fd,
            new Uint8Array(rt.memory.buffer, at, n),
            0,
            n,
            off >>> 0,
          );
        },
      },
    })
  ).exports;
  let t = performance.now();
  if (bios) {
    let p = rt.bios();
    new Uint8Array(rt.memory.buffer, p, 524288).set(bios);
  }
  if (rt.open_image(fs.fstatSync(fd).size, bios ? (E.RESET ? 2 : 1) : 0))
    throw Error("open " + filename);
  let size = rt.compile(),
    ptr = rt.output();
  if (E.HOST_SUM && path.basename(filename) === "sum.iso") {
    const digest = createHash("sha256")
      .update(new Uint8Array(rt.memory.buffer, ptr, size))
      .digest("hex");
    assert.equal(digest, E.HOST_SUM, "native and Wasm code generators diverge");
    console.log("native/Web AOT output identical", size, "bytes");
  }
  let compiled = await WebAssembly.compile(
    new Uint8Array(rt.memory.buffer, ptr, size),
  );
  let g = (await WebAssembly.instantiate(compiled, { rt })).exports;
  if (
    (E.PASSES ?? inspectionLimits.length) > 0 &&
    (bios || /\/(dsp|dspio|loader|effects)\.iso$/.test(filename)) &&
    !E.RESET
  ) {
    const len = fs.fstatSync(fd).size;
    rt.release();
    for (let pass = 0; pass < +(E.PASSES ?? inspectionLimits.length); pass++) {
      const found = inspect(rt, g, +(E.LIMIT || inspectionLimits[pass]));
      console.log(
        "analysis",
        pass,
        found,
        rt.stat(0),
        hex(rt.stat(1)),
        hex(rt.stat(192)),
        rt.stat(193),
      );
      if (rt.open_image(len, bios ? 257 : 256))
        throw Error("stage reopen failed");
      if (!found) break;
      size = rt.compile();
      ptr = rt.output();
      compiled = await WebAssembly.compile(
        new Uint8Array(rt.memory.buffer, ptr, size),
      );
      g = (await WebAssembly.instantiate(compiled, { rt })).exports;
      rt.release();
    }
    rt.finish_loader();
  }
  const name = path.basename(filename);
  if (E.CHECK) {
    assert.deepEqual(
      WebAssembly.Module.imports(compiled).map((i) => i.name),
      [
        "memory",
        "read",
        "write",
        "link",
        "div1",
        "mac",
        "trap",
        "mread",
        "mwrite",
        "cc",
        "bad68",
        "prepare",
        "stat",
        "effect_ptr",
        "finish_fx",
      ],
    );
    if (name === "audio.iso" || name === "effects.iso") {
      const b = fs.readFileSync(filename);
      for (let i = 0; i < 512; i += 4)
        rt.write(0x25a00000 + i, b.readUInt32BE(20 * 2048 + i), 4);
      rt.write(0x2010001f, 6, 1);
      rt.mwrite(0x100400, 0x20f, 2);
    }
  }
  rt.release();
  const st = (n) => rt.stat(n) >>> 0,
    read = (a, s = 4) => rt.read(a, s) >>> 0;
  if (E.CHECK && name === "audio.iso") {
    rt.mwrite(0x11e, 0x4567, 2);
    // Cpu is repr(C): a signed cycle budget follows 24 registers.
    const regs = rt.prepare(0, 256, 263, 0);
    const remaining = () =>
      new DataView(rt.memory.buffer).getInt32(regs + 96, true);
    const before = remaining();
    read(0x25a03c20);
    assert.equal(remaining(), before - 48);
    read(0x25b00408, 2);
    assert.equal(remaining(), before - 72);
    rt.mread(0x3c20, 4);
    assert.equal(
      remaining(),
      before - 72,
      "68000 traffic must not stall the SH-2",
    );
    // SCSP DMA in each direction, 512 KiB wrap, gate clear, completion and IRQ reset.
    rt.mwrite(0x7fffe, 0xabcd, 2);
    const saved = rt.mread(0, 2);
    rt.mwrite(0x100412, 0xfffe, 2);
    rt.mwrite(0x100414, 0x77001004, 4);
    assert.equal(rt.mread(0x100700, 2), 0xabcd);
    assert.equal(rt.mread(0x100702, 2), saved);
    assert.equal(rt.mread(0x100416, 2) & 0x1000, 0);
    for (const reg of [0x100420, 0x10042c]) {
      assert.equal(rt.mread(reg, 2) & 16, 16);
      rt.mwrite(reg + 2, 16, 2);
      assert.equal(rt.mread(reg, 2) & 16, 0);
    }
    rt.write(0x25b00412, 0xfffa, 2);
    rt.write(0x25b00416, 0x3002, 2);
    assert.equal(rt.mread(0x7fffa, 2), 0xabcd);
    rt.mwrite(0x100416, 0x7002, 2);
    assert.equal(rt.mread(0x7fffa, 2), 0);
    assert.equal(rt.mread(0x100700, 2), 0xabcd);
    rt.mwrite(0x100416, 0x5004, 2);
    assert.equal(rt.mread(0x100700, 4), 0);
    console.log("PASS: SCSP local DMA and flags");
    // A one-shot reload of FF triggers at the next sample. After clearing
    // the event, the free-running counter must signal again after wrap.
    rt.mwrite(0x100418, 0xff, 2);
    rt.mwrite(0x100422, 0x40, 2);
    rt.prepare(2, 0, 0, 0);
    assert.equal(rt.mread(0x100420, 2) & 0x40, 0x40);
    assert.equal(rt.mread(0x100418, 2) & 255, 0);
    rt.mwrite(0x100422, 0x40, 2);
    for (let j = 1; j < 90; j++) rt.prepare(2, 0, j, 0);
    assert.equal(rt.mread(0x100420, 2) & 0x40, 0);
    for (let j = 90; j < 94; j++) rt.prepare(2, 0, j, 0);
    assert.equal(rt.mread(0x100420, 2) & 0x40, 0x40);
    console.log("PASS: SCSP timer reload and wrap");
    // Slot 4 at 1x. Enter its second 4096-sample bank while slot 0
    // is selected. Switching the selector must not cost a scanline.
    rt.mwrite(0x100086, 8192, 2);
    rt.mwrite(0x100088, 31, 2);
    rt.mwrite(0x10008a, 31, 2);
    rt.mwrite(0x100080, 0x1820, 2);
    for (let i = 0; i < 6 * 263; i++)
      rt.prepare(2, 0, i % 263, Math.floor(i / 263));
    rt.mwrite(0x100408, 4 << 11, 2);
    assert.equal(rt.mread(0x100408, 2), 128 | 64);
    rt.write(0x25b00408, 0, 2);
    assert.equal(rt.read(0x25b00408, 2), 127);
    rt.write(0x25b00408, 4 << 11, 2);
    assert.equal(rt.read(0x25b00408, 2), 128 | 64);
    rt.mwrite(0x100080, 0x1000, 2);
    console.log("PASS: same-slice SCSP slot switch on both buses");
  }
  if (E.CHECK && name === "dspio.iso") {
    for (const [r, v] of [
      [24, 0x200],
      [28, 0],
      [32, 0],
      [36, 0],
    ])
      rt.write(0x25890000 + r, v, 2);
  }
  if (E.CHECK && name === "event.iso") {
    rt.write(0x6004100, 0x12345678, 4);
    for (const [r, v] of [
      [0, 0x6004100],
      [4, 0x6004200],
      [8, 4],
      [12, 0x102],
      [20, 0],
      [16, 0x100],
    ])
      rt.write(0x25fe0000 + r, v, 4);
  }
  const fmt = () => [1, 2, 5, 6, 7, 37, 32].map((i) => hex(st(i))).join(" ");
  const trace = () =>
    Array.from({ length: 128 }, (_, i) => hex(st(64 + i))).slice(
      -Math.min(128, st(14)),
    );
  const elapsed = Math.round(performance.now() - t);
  const meter = E.SURVEY ? new Meter() : null;
  let lastColors = 0;
  let last = 0,
    f,
    l;
  t = performance.now();
  rt.input(0, parseInt(E.WATCH, 16) || !!E.TRACE);
  let counts = new Map();
  outer: for (f = 0; f < +(E.FRAMES || 2); f++) {
    if (E.CHECK && name === "effects.iso" && f === 1) {
      for (let i = 0; i < 16; i++) rt.write(0x25a04000 + 2 * i, 0x2000, 2);
      for (const [offset, value] of [
        [2, 0x4000],
        [6, 16],
        [8, 31],
        [12, 256],
        [20, 7],
        [22, 255],
        [0x700, 0x4000],
        [0, 0x1820],
      ])
        rt.write(0x25b00000 + offset, value, 2);
    }
    if (E.CHECK && name === "effects.iso" && f === 3) {
      // Keep the pipeline, change the multiplier from COEF0 to COEF1.
      rt.write(0x25b00702, 0x2000, 2);
      rt.write(0x25b00806, 0x0200, 2);
    }
    if (E.INPUT) {
      const event = E.INPUT.split(",")
        .map((a) => a.split("/").map(Number))
        .find(([start, n]) => f >= start && f < start + n);
      rt.input(event ? event[2] : 0, parseInt(E.WATCH, 16) || !!E.TRACE);
    } else if (E.STORY)
      rt.input(
        f < 950
          ? f % 240 >= 150 && f % 240 < 160
            ? 0x800
            : f % 240 >= 200 && f % 240 < 208
              ? 0x400
              : 0
          : f % 38 < 6
            ? +(E.BUTTON || 1024)
            : 0,
        parseInt(E.WATCH, 16) || 0,
      );
    else if (E.PAD)
      rt.input(
        f % 240 >= 150 && f % 240 < 160
          ? 0x800
          : f % 240 >= 200 && f % 240 < 208
            ? 0x400
            : 0,
        parseInt(E.WATCH, 16) || !!E.TRACE,
      );
    if (E.FIELD) {
      g.field(f);
      if (st(0)) break outer;
    } else
      for (l = 0; l < 263; l++) {
        if (
          E.CHECK &&
          name === "event.iso" &&
          f === 0 &&
          (l === 224 || l === 225)
        )
          assert.equal(read(0x6004200), l === 224 ? 0 : 0x12345678);
        const steps = st(10) ? +(E.STEPS || 16) : 1;
        for (let j = 0; j < steps; j++) {
          const a = rt.prepare(
            0,
            E.IRQ && +E.IRQ == f && (l === 224 || l === 0)
              ? 210
              : +(E.CYCLES || 1700) / steps,
            j ? 263 : l,
            f,
          );
          if (a) g.run(a);
          if (E.IRQ && f == +E.IRQ && (l === 0 || l === 224))
            console.log(l, [...new Set(trace().slice(-60))].join(" "));
          if (st(10)) {
            const b = rt.prepare(1, 1700 / steps, j ? 263 : l, f);
            if (b) g.run(b);
          }
        }
        if (st(196)) {
          let t = rt.prepare(2, 716, l, f);
          if (t) g.run(t);
        }
        const fx = rt.effect_ptr();
        if (fx) {
          g.effects(fx);
          rt.finish_fx();
        }
        if (st(236)) {
          const d = rt.prepare(3, 850, l, f);
          if (d) g.run(d);
        }
        if (E.EVENT && last !== st(14)) {
          let delta = st(14) - last;
          last = st(14);
          if (f >= +E.EVENT)
            console.log(
              f,
              l,
              trace().slice(-delta).join(" "),
              st(196),
              hex(st(1)),
            );
        }
        if (E.SAMPLE) {
          let pc = hex(st(1));
          counts.set(pc, 1 + (counts.get(pc) || 0));
        }
        if (st(0)) break outer;
      }
    if (meter && st(224))
      meter.add(new Int16Array(rt.memory.buffer, st(199), st(224)));
    if (E.DRAW && f % +E.DRAW == 0) {
      let i = rt.video_input();
      new Uint8Array(rt.memory.buffer, i, st(12)).set(
        new Uint8Array(rt.memory.buffer, st(11), st(12)),
      );
      let wh = rt.render(),
        w = wh >>> 16,
        h = wh & 65535,
        frame = new Uint32Array(rt.memory.buffer, rt.pixels(), w * h);
      let hash = 0;
      const colors = new Set();
      let lit = 0;
      for (let v of frame) {
        colors.add(v);
        hash = Math.imul(hash ^ v, 16777619);
        if (v & 0xffffff) lit++;
      }
      lastColors = colors.size;
      console.log(
        "draw",
        f,
        w,
        h,
        colors.size,
        lit,
        hex(hash),
        hex(st(1)),
        st(8),
        hex(st(192)),
        st(193),
        st(198),
      );
    }
    if (E.PERIOD && !(f % E.PERIOD))
      console.log(f, fmt(), st(8), hex(read(0x5f80000)), hex(read(0x5f80020)));
  }
  const ms = Math.round(performance.now() - t);
  if (E.SURVEY)
    console.log(
      "metrics",
      JSON.stringify({
        signal: meter.report(),
        fxSamples: st(244),
        fxMissing: st(245),
        fxImages: st(246),
        dspOps: st(237),
        dspMiss: st(238),
        dspImages: st(239),
        tracks: st(227),
        cdPeak: st(229),
        finalColors: lastColors,
      }),
    );
  console.log(
    path.basename(filename).slice(0, 25),
    st(9),
    size,
    elapsed + "ms",
    f,
    E.FIELD ? "field" : l,
    ms + "ms",
    "err",
    st(0),
    fmt(),
    "ops",
    st(3),
    st(4),
    "r0",
    hex(st(16)),
    "cd",
    st(8),
    "m68",
    hex(st(192)),
    st(193),
    st(194),
    st(195),
    st(197),
    st(198),
    "video",
    hex(read(0x5f80000)),
    hex(read(0x5f80020)),
  );
  if (E.CDDA)
    console.log(
      "tracks, pairs, peak, active",
      st(227),
      st(228),
      st(229),
      st(230),
    );
  if (E.DSP)
    console.log("DSP count, missed, images", st(237), st(238), st(239));
  if (E.SLAVE)
    console.log(
      "slave",
      st(10),
      Array.from({ length: 5 }, (_, i) => hex(st(231 + i))).join(" "),
      Array.from({ length: 23 }, (_, i) => hex(st(40 + i))).join(" "),
    );
  if (E.SND)
    console.log(
      Array.from({ length: 17 }, (_, i) => hex(st(200 + i))).join(" "),
    );
  if (E.TRACE)
    console.log(
      trace().slice(-Number(E.TRACE)).join(" "),
      "\nregs",
      Array.from({ length: 22 }, (_, i) => hex(st(i + 16))).join(" "),
    );
  if (E.SAMPLE)
    console.log([...counts].sort((a, b) => b[1] - a[1]).slice(0, 6));
  if (E.FIND) {
    let start = parseInt(E.START || "6004000", 16),
      end = parseInt(E.END || "605ffff", 16);
    for (const x of E.FIND.split(",")) {
      let found = [];
      for (let i = start; i < end; i += 2)
        if (
          (read(i, x.length === 8 ? 4 : 2) & (x.length === 8 ? -1 : 65535)) ===
          (parseInt(x, 16) | 0)
        )
          found.push(hex(i));
      console.log(x, found.slice(0, 25).join(" "));
    }
  }
  if (E.DIAG)
    console.log(
      "diag",
      hex(st(1)),
      Array.from({ length: 5 }, (_, i) => hex(read(st(1) + i * 4))).join(" "),
      hex(st(5)),
      hex(read(0x25a00000)),
      hex(read(0x25a00004)),
      hex(read(0x5fe00a0)),
      hex(read(0x2010001c)),
    );
  if (E.PEEK)
    for (const a of E.PEEK.split(",")) {
      let p = parseInt(a, 16);
      console.log(
        a,
        Array.from({ length: +E.N || 8 }, (_, i) => hex(read(p + i * 4))).join(
          " ",
        ),
      );
    }
  if (E.CHECK) {
    assert.equal(st(0), name === "rewrite.iso" ? 2 : 0, name);
    switch (name) {
      case "raster.bin":
      case "raster.iso": {
        assert.equal(st(16), 0xfffffffd);
        const video = () => new DataView(rt.memory.buffer, st(11), st(12));
        // First and final 32-byte INTBACK block, with Start pressed.
        rt.input(0x800, 0);
        rt.write(0x20100001, 0, 1);
        rt.write(0x20100003, 8, 1);
        rt.write(0x2010001f, 0x10, 1);
        assert.equal(read(0x20100061, 1) & 0xe0, 0xc0);
        assert.equal(read(0x20100025, 1) & 255, 0xf7);
        rt.input(0, 0);
        rt.write(0x2010001f, 0x10, 1);
        assert.equal(read(0x20100025, 1) & 255, 0xff);
        assert.equal(read(0x20100029, 1) & 255, 0xf0);
        rt.connect_second_pad(1);
        rt.input(0x08000100, 0);
        rt.write(0x2010001f, 0x10, 1);
        assert.deepEqual(
          [0x25, 0x29, 0x2b, 0x2d, 0x2f].map(
            (x) => read(0x20100000 + x, 1) & 255,
          ),
          [0xfe, 0xf1, 2, 0xf7, 0xff],
        );
        rt.connect_second_pad(0);
        rt.input(0, 0);
        rt.write(0x25d00002, 2, 2);
        rt.write(0x25c00000, 0x1234, 2);
        rt.write(0x25d00004, 1, 2);
        rt.write(0x25c00000, 0x5678, 2);
        rt.write(0x25d00002, 3, 2);
        rt.write(0x25e00000, 0xabcd, 2);
        assert.equal(video().getUint16(0), 0x1234);
        assert.equal(video().getUint16(0x100000), 0xabcd);
        assert.equal(read(0x25c00000, 2), 0x5678);
        rt.write(0x25d00004, 0x10000, 4);
        rt.write(0x25d00002, 3, 2);
        assert.equal(video().getUint16(0), 0x5678);
        rt.write(0x25d00002, 0, 2);
        rt.write(0x25c00000, 0, 2);
        assert.equal(video().getUint16(0), 0);
        rt.write(0x25d00004, 2, 2);
        rt.write(0x25c00000, 0x1243, 2);
        rt.prepare(0, 0, 0, 9);
        rt.write(0x25c00000, 0x4321, 2);
        assert.equal(video().getUint16(0), 0x1243);
        assert.equal(
          new DataView(rt.memory.buffer, st(249), 2).getUint16(0),
          0x1243,
        );
        rt.prepare(0, 0, 0, 10);
        assert.equal(video().getUint16(0), 0x4321);
        // Two short grants belong to one line. FRCL is latched on FRCH.
        const regs = rt.prepare(0, 106, 0, 0);
        const spend = () =>
          new DataView(rt.memory.buffer).setInt32(regs + 96, 0, true);
        spend();
        assert.equal(read(0xfffffe12, 1), 0);
        rt.prepare(0, 106, 263, 0);
        spend();
        assert.equal(read(0xfffffe13, 1), 13);
        assert.equal(read(0xfffffe12, 1), 0);
        assert.equal(read(0xfffffe13, 1), 26);
        assert.equal(read(0x25f80004, 2) & 4, 0);
        rt.prepare(0, 1488, 263, 0);
        spend();
        assert.equal(read(0x25f80004, 2) & 4, 4);
        break;
      }
      case "handoff.iso":
        assert.equal(st(16), 8192);
        assert.equal(read(0x06004100), 8192);
        assert.equal(read(0x06004104), 8192);
        assert(st(4) > 0);
        break;
      case "cache.iso":
      case "capture.iso":
      case "dual.iso":
        assert.equal(st(16), 42);
        assert(st(4) > 0);
        break;
      case "loader.iso":
        assert.equal(st(16), 42);
        break;
      case "effects.iso": {
        assert.equal(st(246), 1);
        assert.equal(st(245), 0);
        assert.equal(st(244), 735 * (f - 1));
        const pcm = new Int16Array(rt.memory.buffer, st(199), st(224));
        assert.equal(pcm.length, 1470);
        for (let j = 0; j < pcm.length; j++)
          assert.equal(pcm[j], j % 2 === 0 ? (f > 3 ? 2048 : 4096) : 0);
        break;
      }
      case "dspio.iso":
        assert.equal(st(237), 11);
        for (const addr of [0x6009000, 0x5e00200]) {
          assert.equal(read(addr), 0x41000096);
          assert.equal(read(addr + 4), 0xffffffff);
        }
        break;
      case "dsp.iso":
        assert.equal(st(239), 1);
        assert.equal(st(237), 9);
        assert.equal(st(238), 0);
        assert.equal(read(0x06009000), 42);
        assert.equal(read(0x25fe0080) & 0x50000, 0x40000);
        assert.equal(read(0x25fe0080) & 0x50000, 0);
        rt.write(0x25fe0088, 64, 4);
        assert.equal(read(0x25fe008c), 42);
        break;
      case "event.iso":
        assert.equal(read(0x6004200), 0x12345678);
        break;
      case "dma.iso":
        assert.equal(st(16), 0x19761231);
        // A forward SH-2 transfer straddles the last two sprite pages.
        rt.take_plot_dirty();
        for (const [r, v] of [
          [0, 0x06004080],
          [4, 0x25c7bfe0],
          [8, 16],
          [12, 0x5a11],
        ])
          rt.write(0xffffff80 + r, v, 4);
        assert.equal(read(0x25c7c01c), 0x19761231);
        assert.equal(read(0xffffff80), 0x060040c0);
        assert.equal(read(0xffffff84), 0x25c7c020);
        assert.equal(rt.take_plot_dirty() >>> 0, 0xc0000000);
        // The SCU splits longwords at a two-byte destination stride.
        rt.take_bg_dirty();
        for (const [r, v] of [
          [0, 0x06004080],
          [4, 0x05e03fe0],
          [8, 64],
          [12, 0x101],
          [20, 0x10107],
          [16, 1],
        ])
          rt.write(0x25fe0000 + r, v, 4);
        assert.equal(read(0x25e0401c), 0x19761231);
        assert.equal(read(0x25fe0000), 0x060040c0);
        assert.equal(read(0x25fe0004), 0x05e04020);
        assert.equal(rt.take_bg_dirty(), 3);
        break;
      case "sum.iso":
        assert.equal(read(0x6004100), 0x1a987290);
        break;
      case "colors.iso":
        assert.equal(rt.take_bg_dirty(), -1);
        assert.equal(rt.take_bg_dirty(), 0);
        rt.write(0x25e03ffe, 0x12345678, 4);
        rt.write(0x25efffff, 255, 1);
        assert.equal(rt.take_bg_dirty() >>> 0, 0x80000003);
        assert.equal(rt.take_bg_dirty(), 0);
        assert.equal(read(0x25e08000), 0x001f001f);
        assert.equal(read(0x25e08004), 0x7c007c00);
        break;
      case "chain.iso": {
        // Count the actual host dispatches, including the final budget check.
        let calls = 0;
        const { run } = (
          await WebAssembly.instantiate(compiled, {
            rt: {
              ...rt,
              link(p) {
                calls++;
                return rt.link(p);
              },
            },
          })
        ).exports;
        const slice = (word, cycles, addr, value, trace = 0) => {
          rt.input(0, trace);
          const p = rt.prepare(0, cycles, 263, 0);
          const view = new DataView(rt.memory.buffer, p);
          view.setUint32(0, value, true);
          view.setUint32(4, addr, true);
          view.setUint32(88, 0x06004000 + 2 * word, true);
          view.setInt32(96, cycles, true);
          const before = st(3);
          calls = 0;
          run(p);
          assert.equal(st(0), 0);
          assert.equal(view.getInt32(96, true), 0);
          return [calls, st(3) - before, st(1), st(16)];
        };
        const addr = 0x06004100;
        assert.deepEqual(slice(0, 12, addr, 0), [2, 10, 0x06004016, 46]);
        assert.equal(read(addr), 46);
        assert.deepEqual(slice(0, 12, addr, 0, 1), [3, 10, 0x06004016, 46]);
        assert.deepEqual(slice(2, 10, addr, 100), [2, 8, 0x06004016, 141]);
        assert.deepEqual(slice(0, 7, addr, 0), [2, 6, 0x0600400e, 18]);
        for (const a of [addr, 0x26004101, 0x060041ff]) {
          for (const [i, size] of [1, 2, 4].entries()) {
            slice(13 + i, 2, a, 0xabcd89ef);
            assert.equal(
              read(a, size),
              [0xffffffef, 0xffff89ef, 0xabcd89ef][i],
            );
          }
          slice(16, 6, a, 0);
          assert.deepEqual(
            [st(18), st(19), st(20)],
            [0xffffffab, 0xffffabcd, 0xabcd89ef],
          );
        }
        // Write a code page from generated code. Even a change outside
        // the target suffix must disable direct links until revalidation.
        slice(13, 2, 0x060040f0, 1);
        assert.deepEqual(slice(0, 12, addr, 0), [3, 10, 0x06004016, 46]);
        slice(13, 2, 0x060040f0, 0);
        assert.deepEqual(slice(0, 12, addr, 0), [2, 10, 0x06004016, 46]);
        break;
      }
      case "branch.iso":
        assert.equal(st(16), 4);
        break;
      case "rewrite.iso":
        assert.notEqual(st(16), 42);
        break;
      case "audio.iso":
        assert.equal(st(193), 0);
        assert(st(194) > 0);
        assert.equal(rt.mread(0x188, 2), 0x4567);
        assert.equal(rt.mread(0x180, 4), 42);
        assert.equal(rt.mread(0x184, 4) >>> 0, 0x80000000);
        // The third instruction is six bytes long. A late
        // patch to its last byte must break the chain before the store.
        for (const patch of [false, true]) {
          const p = rt.prepare(2, 30, 263, 0);
          const view = new DataView(rt.memory.buffer, p);
          view.setUint32(88, 0x100, true);
          view.setInt32(96, 30, true);
          rt.mwrite(0x180, 0, 4);
          if (patch) rt.mwrite(0x109, 0x90, 1);
          const before = st(194);
          g.run(p);
          assert.equal(st(194) - before, patch ? 2 : 3);
          assert.equal(rt.mread(0x180, 4), patch ? 0 : 42);
          assert.equal(st(193), patch ? 1 : 0);
        }
        break;
      default:
        throw Error("Unknown fixture");
    }
  }
  fs.closeSync(fd);
}
