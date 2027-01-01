import { createServer } from "node:http";
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";
import { chromium } from "playwright";
const allowed = new Map();
for (const name of [
  "index.html",
  "app.css",
  "app.mjs",
  "controls.mjs",
  "storage.mjs",
  "mark.svg",
  "app.webmanifest",
  "isolate.js",
  "engine.mjs",
  "worker.mjs",
  "transport.mjs",
  "sound.mjs",
  "render.mjs",
  "gpu.mjs",
  "saturn.wgsl",
  "orbit_aot.wasm",
  "THIRD-PARTY.txt",
])
  allowed.set("/" + name, "dist/aot/" + name);
const server = createServer((req, res) => {
  const path = allowed.get(req.url);
  if (req.method !== "GET" || !path) {
    res.writeHead(404).end();
    return;
  }
  const type = path.endsWith(".wasm")
    ? "application/wasm"
    : path.endsWith(".css")
      ? "text/css"
      : path.endsWith(".html")
        ? "text/html"
        : "text/javascript";
  res.writeHead(200, {
    "Content-Type": type,
    "Cross-Origin-Resource-Policy": "same-origin",
    "Cross-Origin-Opener-Policy": "same-origin",
    "Cross-Origin-Embedder-Policy": "require-corp",
    "Cache-Control": "no-store",
  });
  res.end(readFileSync(path));
});
await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
let browser;
try {
  browser = await chromium.launch({
    channel: "chrome",
    headless: true,
    args: [
      "--disable-background-networking",
      "--disable-sync",
      "--disable-component-update",
    ],
  });
  const page = await browser.newPage({ locale: "ja-JP", hasTouch: true });
  const live = process.env.LIVE === "1";
  const base = "http://127.0.0.1:" + (live ? 8080 : server.address().port);
  const violations = [];
  const pages = new Set([
    "/index.html",
    "/app.mjs",
    "/controls.mjs",
    "/storage.mjs",
    "/mark.svg",
    "/app.webmanifest",
    "/isolate.js",
    "/worker.mjs",
    "/transport.mjs",
    "/sound.mjs",
    "/engine.mjs",
    "/render.mjs",
    "/gpu.mjs",
    "/saturn.wgsl",
    "/app.css",
    "/orbit_aot.wasm",
    "/THIRD-PARTY.txt",
    "/favicon.ico",
  ]);
  await page.context().route("**/*", (r) => {
    const request = r.request();
    const url = new URL(request.url());
    if (
      url.origin !== base ||
      request.method() !== "GET" ||
      url.search ||
      request.postData() ||
      (live && !pages.has(url.pathname))
    ) {
      violations.push(request.method());
      return r.abort();
    }
    return r.continue();
  });
  page.on("pageerror", (e) => violations.push(e.name));
  await page.goto(base + "/index.html");
  assert(await page.evaluate(() => crossOriginIsolated));
  assert.equal(await page.locator("html").getAttribute("lang"), "en");
  assert.equal(await page.innerText("#help"), "Help");
  console.log("chrome", browser.version());
  if (process.env.REQUIRE_GPU || process.env.BENCH_GPU) {
    const verified = await page.evaluate(async (bench) => {
      const timings = [];
      const { createGpu } = await import("./gpu.mjs");
      const { renderer } = await import("./engine.mjs");
      const module = await WebAssembly.compileStreaming(
        fetch("./orbit_aot.wasm"),
      );
      const reference = await renderer(module),
        draw = await renderer(module);
      const gpu = await createGpu();
      if (!gpu) throw Error("WebGPU unavailable");
      const input = new Uint8Array(0x182400),
        data = new DataView(input.buffer);
      const reg = (offset, value) => data.setUint16(0x181000 + offset, value);
      let seed = 374;
      for (let i = 0x100000; i < 0x181000; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        input[i] = seed >>> 24;
      }
      // A high-bit polygon can mask the backgrounds in sprite window modes.
      [4, 0, 0, 0x801f, 0, 0, 23, 10, 132, 10, 132, 81, 23, 81].forEach(
        (w, i) => data.setUint16(i * 2, w),
      );
      data.setUint16(32, 0x8000);
      reg(0x30, 0xc002);
      reg(0x32, 0x8021);
      reg(0x74, 0xde00);
      reg(0x72, 0xc000);
      reg(0x9e, 0x800);
      reg(0xa2, 0xb00);
      reg(0xa6, 0x3200);
      reg(0xa8, 0x8000);
      reg(0xaa, 0x3f00);
      reg(0x108, 0x090f);
      reg(0x10e, 0x0514);
      reg(0xf0, 0x0707);
      reg(0xf8, 0x0305);
      const original = input.slice();
      const count = 48,
        rotations = 16,
        splits = 8;
      try {
        for (let i = 0; i < count; i++) {
          reg(0, [0x8000, 0x8011, 0x81e3, 0x8002][i % 4]);
          reg(0x20, i % 5 === 0 ? 0x13 : 3);
          reg(0x2a, 0x1200);
          reg(0xfc, 1);
          reg(0x28, [0x1132, 0x1011, 0x1202, 0x2222, 0x1032, 0x0010][i % 6]);
          reg(0x22, [0, 0, 0x3401, 0xab02, 0x9903][i % 5]);
          reg(0x9a, (((i * 13) & 63) << 8) | ((i * 7) & 63));
          reg(0xe0, i % 3 === 0 ? 0x12 : 0x20);
          reg(0xd0, i % 3 === 0 ? 0x3020 : 0);
          reg(0xec, [0, 3, 0x203, 0x103, 0x43][i % 5]);
          reg(0xe8, i % 4);
          reg(0x200, i % 3 === 1 ? 1 : 0);
          // Only update the affected VDP2 pages after the first field.
          const page = i % 32;
          input.fill(
            i * 5,
            0x100000 + page * 16384,
            0x100000 + (page + 1) * 16384,
          );
          const dirty = i ? 1 << page : -1;
          // The sprite list lives in page zero. Retain it across fields
          // with no writes and update only its color on alternating fields.
          if (i & 1) data.setUint16(6, 0x801f + i);
          const frame = draw(input, null, true, dirty, i ? i & 1 : -1);
          if (
            i % 4 === 2 &&
            i % 3 !== 1 &&
            frame.sprites.length !== (frame.w * frame.h) / 4
          )
            throw Error("Expected native sprite dimensions");
          frame.dirty = dirty;
          if (!frame.packet) throw Error("Software field " + i);
          try {
            await gpu.verify(frame, reference(input).pixels);
          } catch (e) {
            throw Error("Case " + i + " " + e.message);
          }
        }
        // Use non-integral signed steps and both plane sizes. Compare
        // against the full fixed-point software result at every dot.
        input.set(original);
        input.fill(0, 0x181000);
        data.setUint16(0, 0x8000);
        reg(0x20, 16);
        reg(0xfc, 3);
        for (let i = 0; i < 8; i++) reg(0x50 + i * 2, 0x0100 + i * 514);
        for (let i = 0; i < rotations; i++) {
          reg(0, i & 1 ? 0x81e3 : 0x8000);
          reg(0xb0, i & 2 ? 3 : 0);
          reg(0x3a, ((i & 3) << 10) | ((i >> 2) << 8));
          reg(0x2a, [0x1000, 0x0100, 0x1200, 0x3200][(i ^ (i >> 2)) & 3]);
          reg(0x38, i & 4 ? 0x8041 : 0);
          input.fill(0, 0x100000, 0x100080);
          for (const [offset, value] of [
            [0, i & 8 ? -0x351013 : 0xcb4012],
            [4, 0xded555],
            [16, 0x10100],
            [20, 0x114c0],
            [24, -0x2c80],
            [28, 0x10000],
            [44, 0x10000],
            [76, i & 4 ? -0xf749 : 0x10351],
            [80, 0xc881],
          ])
            data.setInt32(0x100000 + offset, value);
          const frame = draw(input, null, true);
          if (!frame.packet?.[232]) throw Error("Missing rotation scanlines");
          await gpu.verify(frame, reference(input).pixels);
        }
        // Cross a table entry at column 137, including transitions to
        // and from a transparent coefficient. Preserve absolute X on both
        // sides of the split.
        reg(0x3a, 0);
        reg(0x2a, 0x1200);
        for (let i = 0; i < splits; ++i) {
          const direction = i & 1 ? -1 : 1;
          reg(0xb4, 1 | ((i & 3) << 2));
          data.setUint32(
            0x100054,
            ((4096 << 10) + (direction < 0 ? 136 : 887)) << 6,
          );
          data.setInt32(0x10005c, direction * 64);
          data.setUint32(0x104000, i === 4 ? 0x80000000 : 0xf648);
          data.setUint32(
            0x104000 + direction * 4,
            i === 5 ? 0x80000000 : 0x11499,
          );
          const frame = draw(input, null, true);
          if (
            !frame.packet?.[232] ||
            ((frame.packet[frame.packet[14]] >> 1) & 511) !== 137
          )
            throw Error("Missing coefficient split");
          await gpu.verify(frame, reference(input).pixels);
        }
        if (bench) {
          input.set(original);
          // Compare the software-composed upload with shader composition.
          // The same WebGPU target and queue drain cadence apply to both.
          data.setUint16(0, 0x8000);
          for (const offset of [0x22, 0x72, 0x74, 0xd0, 0xe0]) reg(offset, 0);
          reg(0x20, 3);
          reg(0x28, 0x1011);
          reg(0x9a, 0x110f);
          reg(0xec, 3);
          reg(0xe8, 1);
          for (const tv of [0x8000, 0x81c3]) {
            reg(0, tv);
            const frame = draw(input, null, true);
            await gpu.verify(frame, reference(input).pixels);
            const { w, h } = frame;
            const texture = gpu.device.createTexture({
              size: [w, h],
              format: gpu.format,
              usage: GPUTextureUsage.RENDER_ATTACHMENT,
            });
            const times = [[], []];
            for (let round = 0; round < 6; round++) {
              for (const test of [round & 1, 1 - (round & 1)]) {
                const t = performance.now();
                for (let i = 0; i < 48; i++) {
                  const f = test ? draw(input, null, true) : reference(input);
                  gpu.submit(f, texture);
                  if (i % 3 === 2) await gpu.device.queue.onSubmittedWorkDone();
                }
                if (round)
                  times[test].push(+((performance.now() - t) / 48).toFixed(3));
              }
            }
            const [wasmMs, webgpuMs] = times.map(
              (row) => row.sort((a, b) => a - b)[2],
            );
            timings.push({ w, h, wasmMs, webgpuMs });
            texture.destroy();
          }
        }
      } finally {
        gpu.device.destroy();
      }
      return { count: count + rotations + splits, timings };
    }, process.env.BENCH_GPU === "1");
    if (verified.timings.length) console.table(verified.timings);
    console.log(
      "PASS WebGPU vs Wasm across",
      verified.count,
      "generated scanline cases",
    );
  }

  await page.setInputFiles("#disc", "build/aot/backup.iso");
  await page.click("#launch");
  await page.waitForFunction(() =>
    document
      .querySelector("#saving")
      .textContent.includes("Internal memory saved."),
  );
  await page.click("#pause");
  const saved = await page.evaluate(async () => {
    const { backupStore } = await import("./engine.mjs");
    return (await (await backupStore()).load())[0x401];
  });
  assert.equal(saved, 42);
  await page.goto(base + "/index.html");
  for (const twice of [false, true]) {
    if (!twice) await page.setInputFiles("#disc", "build/aot/colors.iso");
    if (twice) {
      await page.click("#more");
      assert.equal(await page.isChecked("#parallel-audio"), true);
      await page.uncheck("#parallel-audio");
      await page.click("#settings form button");
      if (!(await page.isVisible("#restart"))) await page.click("#more");
    }
    await page.click(twice ? "#restart" : "#launch");
    await page.waitForFunction(() =>
      document.querySelector("#stats").textContent.includes("Field"),
    );
    await page.waitForTimeout(800);
    const check = await page.evaluate(async () => {
      const b = await createImageBitmap(document.querySelector("canvas"));
      const ctx = new OffscreenCanvas(b.width, b.height).getContext("2d");
      ctx.drawImage(b, 0, 0);
      const data = [...ctx.getImageData(0, 0, 1, 4).data];
      return {
        data,
        gpu: document
          .querySelector("#stats")
          .textContent.includes("WebGPU composition"),
        cache: document.querySelector("#cache").textContent,
        state: document.querySelector("#stats").textContent.split("\n")[0],
      };
    });
    console.log("ui", check);
    assert(
      (await page.locator("#saving").innerText()).includes(
        "Loaded saved internal memory.",
      ),
    );
    if (process.env.REQUIRE_GPU)
      assert(check.gpu, "WebGPU composition inactive");
    assert.equal(check.cache.includes("Reused cached Wasm"), twice);
    assert.equal(
      (await page.textContent("#execution-rate")).includes("Parallel audio"),
      !twice,
    );
    assert.deepEqual(
      check.data,
      [255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255],
    );
    await page.click("#pause");
  }
  await page.goto(base + "/index.html");
  assert.equal(await page.isChecked("#parallel-audio"), false);
  console.log("PASS parallel audio default, reset and stored opt-out");
  await page.setInputFiles("#disc", "build/fixtures/rewrite.iso");
  await page.click("#launch");
  await page.waitForFunction(() =>
    document.querySelector("#status").textContent.includes("Stopped 2"),
  );
  assert(await page.locator("#pause").isDisabled());
  assert((await page.locator("#status").innerText()).includes("06004006"));
  console.log("PASS: rewrite stopped at the changed block");
  assert.deepEqual(violations, []);
  console.log("PASS: no unexpected requests or page errors");
} finally {
  await browser?.close();
  server.closeAllConnections();
  server.close();
}
