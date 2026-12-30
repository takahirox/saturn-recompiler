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
  "render.mjs",
  "gpu.mjs",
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
    "/engine.mjs",
    "/render.mjs",
    "/gpu.mjs",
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
    if (twice && !(await page.isVisible("#restart"))) await page.click("#more");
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
        gpu: document.querySelector("#stats").textContent.includes("WebGPU composition"),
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
    if (process.env.REQUIRE_GPU) assert(check.gpu, "WebGPU composition inactive");
    assert.equal(check.cache.includes("Reused cached Wasm"), twice);
    assert.deepEqual(
      check.data,
      [255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255],
    );
    await page.click("#pause");
  }
  await page.goto(base + "/index.html");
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
