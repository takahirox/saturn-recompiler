// Test a static project site without server-supplied isolation headers.
import { createServer } from "node:http";
import { readFileSync, existsSync } from "node:fs";
import assert from "node:assert/strict";
import { chromium } from "playwright";
const prefix = "/saturn-recompiler/";
const types = {
  html: "text/html",
  js: "text/javascript",
  mjs: "text/javascript",
  css: "text/css",
  wgsl: "text/plain",
  txt: "text/plain",
  wasm: "application/wasm",
  svg: "image/svg+xml",
  webmanifest: "application/manifest+json",
};
const requests = [];
let nextRelease = false;
const server = createServer((req, res) => {
  requests.push([req.method, req.url]);
  const path = req.url.slice(prefix.length) || "index.html";
  if (
    req.method !== "GET" ||
    !req.url.startsWith(prefix) ||
    !/^[\w-]+[.]\w+$/.test(path) ||
    !existsSync("dist/aot/" + path)
  )
    return res.writeHead(404).end();
  if (nextRelease && path === "isolate.js") {
    res
      .writeHead(200, { "Content-Type": "text/javascript" })
      .end(readFileSync("dist/aot/isolate.js", "utf8") + "\n// Test update");
    return;
  }
  res
    .writeHead(200, { "Content-Type": types[path.split(".").at(-1)] })
    .end(readFileSync("dist/aot/" + path));
});
const live = process.env.PAGES === "live";
if (!live) await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
const url = live
  ? "https://takahirox.github.io" + prefix
  : "http://127.0.0.1:" + server.address().port + prefix;
const browser = await chromium.launch({ channel: "chrome", headless: true });
try {
  const ctx = await browser.newContext({
    viewport: { width: 1280, height: 800 },
    locale: "en-US",
  });
  const page = await ctx.newPage();
  const errors = [];
  page.setDefaultTimeout(18000);
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("console", (msg) => {
    if (msg.type() === "error") console.log(msg.text().slice(0, 150));
  });
  ctx.on("request", (r) => {
    if (!r.url().startsWith(url) || r.method() !== "GET" || r.postData())
      errors.push("Unexpected request");
  });
  const shot = async (name) => {
    if (process.env.SHOTS)
      await page.screenshot({ path: "build/pages/" + name + ".png" });
  };
  await page.goto(url, { waitUntil: "domcontentloaded" });
  await page.waitForFunction(
    () =>
      crossOriginIsolated &&
      navigator.serviceWorker.controller &&
      document.querySelector("#offline")?.textContent.includes("ready"),
  );
  assert.equal(await page.title(), "saturn-recompiler · Web player");
  await shot("initial");
  console.log(
    "PASS isolated",
    await page.evaluate(() => navigator.serviceWorker.controller.scriptURL),
  );
  await page.locator("#empty [data-picker=disc]").click();
  await page.check("#remember");
  await page.setInputFiles("#disc", "build/aot/colors.iso");
  await page.waitForFunction(() => !document.querySelector("dialog[open]"));
  await page.click("#launch");
  await page.waitForFunction(() =>
    document.querySelector("#stats").textContent.includes("Field"),
  );
  await page.click("#mute");
  assert.equal(await page.getAttribute("#mute", "aria-pressed"), "true");
  await page.fill("#volume", "65");
  assert.equal(await page.innerText("#level"), "65%");
  await page.selectOption("#display-filter", "rgb");
  await page.click("#fullscreen");
  await page.waitForFunction(
    () => document.fullscreenElement || document.querySelector(".expanded"),
  );
  await page.click("#fullscreen");
  await page.click("#states");
  await page.click("#save-slot");
  await page.waitForSelector("#slot-list canvas");
  await shot("slots");
  const [download] = await Promise.all([
    page.waitForEvent("download"),
    page.click("#export-slot"),
  ]);
  assert.match(download.suggestedFilename(), /slot-1\.srp$/);
  const bytes = readFileSync(await download.path());
  const upload = () =>
    page.setInputFiles("#replay-file", {
      name: "test.srp",
      mimeType: "application/octet-stream",
      buffer: bytes,
    });
  await page.locator("#slot-list button").first().click();
  bytes[199] ^= 1;
  await upload();
  await page.getByText("Damaged replay.", { exact: true }).waitFor();
  assert.match(await page.innerText("#slot-count"), /^1 of 16/);
  bytes[199] ^= 1;
  await upload();
  await page.getByText("Replay imported.", { exact: false }).waitFor();
  assert.match(await page.innerText("#slot-count"), /^2 of 16/);
  assert.match(
    await page.innerText("#slot-list [aria-pressed=true]"),
    /Slot 2/,
  );
  console.log("PASS replay preview / export / reject corruption / import");
  await page.getByRole("button", { name: "Load", exact: true }).click();
  await page.waitForFunction(
    () =>
      document
        .querySelector("#saving")
        .textContent.includes("Restored session") &&
      document.querySelector("#stats").textContent.includes("Field"),
  );
  await page.click("#debug");
  await page.waitForTimeout(200);
  const field = () =>
    page.evaluate(
      () => document.querySelector("#stats").textContent.split(/\s+/)[1],
    );
  const n = await field();
  await page.click("#step");
  await page.waitForFunction(
    (x) =>
      parseInt(document.querySelector("#stats").textContent.split(/\s+/)[1]) >
      x,
    +n,
  );
  await page.click("#pause");
  await page.click("#restart");
  await page.waitForFunction(() =>
    document.querySelector("#stats").textContent.includes("Field"),
  );
  console.log("PASS play / sound / fullscreen / replay / step / reset");
  assert.equal(await page.isChecked("#parallel-audio"), true);
  assert.match(await page.textContent("#execution-rate"), /Parallel audio/);
  await ctx.setOffline(true);
  const notices = await page.evaluate(async () => {
    const link = document.querySelector('#manual a[href="./THIRD-PARTY.txt"]');
    const response = await fetch(link.href);
    return (
      response.ok && (await response.text()).includes("BSD 3-Clause License")
    );
  });
  assert(notices, "Missing third-party notices");
  await page.reload();
  await page.waitForFunction(
    () => document.querySelector("#disc-name").textContent === "colors.iso",
  );
  assert.equal(await page.inputValue("#display-filter"), "rgb");
  await page.click("#launch");
  await page.waitForFunction(() =>
    document.querySelector("#stats").textContent.includes("Field"),
  );
  assert.match(await page.innerText("#cache"), /Reused/);
  await page.click("#disc-clear");
  await page.waitForFunction(() => document.querySelector("#launch").disabled);
  assert.equal(await page.isChecked("#parallel-audio"), true);
  assert.match(await page.textContent("#execution-rate"), /Parallel audio/);
  console.log(
    "PASS offline media library, parallel audio and local Wasm cache",
  );
  await page.setInputFiles("#disc", "build/aot/backup.iso");
  await page.waitForFunction(() =>
    document.querySelector("#disc-state").textContent.includes("Session only"),
  );
  await page.click("#disc-drop [data-picker=disc]");
  await page.click("#keep-current");
  await page.waitForSelector("#filter-copies");
  assert.match(await page.innerText("#library-size"), /2 copies/);
  assert.match(await page.innerText("#disc-state"), /Saved in browser/);
  await shot("library");
  await page.fill("#filter-copies", "COLORS");
  assert.equal(await page.locator("#copies li:visible").count(), 1);
  await page.locator("#copies li:visible button").first().click();
  await page.waitForSelector("#library", { state: "hidden" });
  assert.equal(await page.innerText("#disc-name"), "colors.iso");
  await page.click("#disc-drop [data-picker=disc]");
  page.once("dialog", (dialog) => dialog.accept());
  await page.getByRole("button", { name: "Remove backup.iso" }).click();
  await page.waitForFunction(() =>
    document.querySelector("#library-size").textContent.includes("1 copy"),
  );
  assert.equal(await page.innerText("#disc-name"), "colors.iso");
  await page.click("#library form button");
  console.log("PASS opt-in copy / search / reselect / remove while offline");
  await page.setInputFiles("#disc", "build/aot/cartridge.iso");
  for (const [cart, id, marker, workRam] of [
    [1, 0x21, 42, 255],
    [2, 0x5a, 255, 75],
    [3, 0x5c, 255, 75],
    [0, 255, 255, 255],
  ]) {
    await page.selectOption("#cartridge", String(cart));
    await page.click(cart === 1 ? "#launch" : "#restart");
    await page.waitForFunction(() =>
      document
        .querySelector("#saving")
        .textContent.includes("Internal memory saved."),
    );
    const bytes = await page.evaluate(async () => {
      const { backupStore } = await import("./engine.mjs");
      const db = await backupStore(),
        internal = await db.load(),
        power = await db.load(true);
      return [internal[0x401], internal[0x403], internal[0x405], power?.[2048]];
    });
    assert.deepEqual(bytes, [id, marker, workRam, 42]);
  }
  if (!(await page.isVisible("#memory-kind"))) await page.click("#advanced");
  await page.selectOption("#memory-kind", "power");
  const [powerCopy] = await Promise.all([
    page.waitForEvent("download"),
    page.click("#export"),
  ]);
  const powerFile = readFileSync(await powerCopy.path());
  assert.equal(powerFile.length, 524288);
  assert.equal(powerFile[2048], 42);
  assert.equal(powerFile.toString("ascii", 496, 512), "BackUpRam Format");
  powerFile[2049] = 99;
  page.once("dialog", (dialog) => dialog.accept());
  await page.setInputFiles("#ram", {
    name: "power.bkr",
    mimeType: "application/octet-stream",
    buffer: powerFile,
  });
  await page.waitForFunction(() =>
    document
      .querySelector("#backup-notice")
      .textContent.includes("Memory updated"),
  );
  await page.selectOption("#cartridge", "1");
  await page.click("#launch");
  await page.waitForFunction(() =>
    document
      .querySelector("#saving")
      .textContent.includes("Internal memory saved."),
  );
  assert.equal(
    await page.evaluate(async () => {
      const db = await (await import("./engine.mjs")).backupStore();
      return (await db.load(true))[2049];
    }),
    99,
  );
  await page.click("#pause");
  console.log(
    "PASS compiled cartridge probe / ID / expansion buses / Power Memory persistence and file round trip",
  );
  const mobile = await browser.newPage({
    isMobile: true,
    hasTouch: true,
    viewport: { width: 390, height: 844 },
    locale: "ja-JP",
  });
  await mobile.goto(url, { waitUntil: "domcontentloaded" });
  await mobile.waitForFunction(
    () => crossOriginIsolated && document.querySelector("html").lang === "en",
  );
  assert.equal(await mobile.innerText("#help"), "Help");
  assert.equal(await mobile.innerText("#launch"), "Play");
  assert(await mobile.isVisible("#keys [data-bit='800']"));
  assert(
    await mobile.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  );
  if (process.env.SHOTS)
    await mobile.screenshot({ path: "build/pages/phone.png", fullPage: true });
  mobile.on("pageerror", (e) => errors.push(e.message));
  for (const [width, height] of [
    [320, 568],
    [568, 320],
    [851, 393],
  ]) {
    await mobile.setViewportSize({ width, height });
    await mobile.waitForFunction((w) => innerWidth === w, width);
    for (const selector of [
      "#more",
      "#fullscreen",
      "#start-pad",
      "#dpad",
      "#stage",
      ".face",
    ]) {
      const box = await mobile.locator(selector).boundingBox();
      assert(
        box &&
          box.x >= 0 &&
          box.y >= 0 &&
          box.x + box.width <= width + 1 &&
          box.y + box.height <= height + 1,
        selector +
          " outside " +
          width +
          "x" +
          height +
          " " +
          JSON.stringify(box),
      );
    }
  }
  await mobile.setInputFiles("#disc", "build/aot/colors.iso");
  await mobile.tap("#launch");
  await mobile.waitForFunction(() =>
    document.querySelector("#stats").textContent.includes("Field"),
  );
  const cdp = await mobile.context().newCDPSession(mobile);
  const point = async (sel, id, dx = 0, dy = 0) => {
    const b = await mobile.locator(sel).boundingBox();
    return { id, x: b.x + b.width / 2 + dx, y: b.y + b.height / 2 + dy };
  };
  const touch = (type, ...touchPoints) =>
    cdp.send("Input.dispatchTouchEvent", { type, touchPoints });
  const pressed = async (...bits) => {
    await mobile.waitForFunction(
      (expected) =>
        Array.from(
          document.querySelectorAll("#keys .pressed"),
          (b) => b.dataset.bit,
        )
          .sort()
          .join() === expected,
      bits.sort().join(),
      { timeout: 2500 },
    );
  };
  const a = await point('[data-bit="400"]', 2);
  const b = await point('[data-bit="100"]', 2);
  const diag = await point("#dpad", 1, 32, -32);
  // Start in neutral space beside both controls, slide in, then release in a gap.
  const beside = await point("#dpad", 1, 73, 0);
  const beforeA = { ...a, x: a.x - 33 };
  await touch("touchStart", beside, beforeA);
  await pressed();
  await touch("touchMove", diag, a);
  await pressed("8000", "1000", "400");
  await touch("touchMove", diag, beforeA);
  await pressed("8000", "1000");
  await touch("touchEnd");
  await pressed();
  await touch("touchStart", diag, a);
  await pressed("8000", "1000", "400");
  await touch("touchMove", diag, b);
  await pressed("8000", "1000", "100");
  await touch("touchCancel");
  await pressed();
  await mobile.tap("#more");
  assert(await mobile.isVisible("#settings #states"));
  await mobile.waitForFunction(() =>
    document.querySelector("#video-rate").textContent.includes("fields/s"),
  );
  assert.match(await mobile.innerText("#video-rate"), /fields\/s/);
  assert.match(await mobile.innerText("#frame-time"), /P95 [0-9.]+ ms/);
  assert.match(await mobile.innerText("#video-mode"), /WebGPU|Canvas 2D/);
  if (process.env.SHOTS)
    await mobile.screenshot({ path: "build/pages/settings.png" });
  await mobile.tap("#direction [data-mode=floating]");
  await mobile.uncheck("#slide");
  await mobile.tap("#settings form button");
  await touch("touchStart", beside);
  await pressed();
  await touch("touchMove", await point("#dpad", 1, 42, 0));
  await pressed("4000");
  await touch("touchEnd");
  await pressed();
  assert.equal(await mobile.innerText("#pause"), "Pause");
  await touch("touchStart", diag, a);
  await pressed("400");
  await touch("touchMove", await point("#dpad", 1, 0, -32), b);
  await pressed("4000", "400");
  await touch("touchEnd");
  await pressed();
  await mobile.tap("#more");
  await mobile.tap("#direction [data-mode=dpad]");
  await mobile.tap("#settings form button");
  await touch("touchStart", await point('[data-bit="2000"]', 1));
  await pressed("2000");
  await touch("touchEnd");
  await pressed();
  await mobile.tap("#fullscreen");
  await mobile.waitForSelector("#player.full");
  for (const [width, height] of [
    [851, 393],
    [393, 851],
    [480, 300],
    [851, 393],
  ]) {
    await mobile.setViewportSize({ width, height });
    await mobile.waitForFunction((w) => innerWidth === w, width);
    const box = async (selector) => mobile.locator(selector).boundingBox();
    const image = await box("#screen"),
      pad = await box("#dpad"),
      face = await box(".face");
    if (width > height) {
      assert(
        pad.x + pad.width <= image.x && face.x >= image.x + image.width - 1,
      );
      assert(image.width >= Math.min(width - 302, ((height - 16) * 4) / 3));
    } else {
      assert(
        pad.y >= image.y + image.height - 1 &&
          face.y >= image.y + image.height - 1,
      );
    }
    for (const sel of [
      "#more",
      "#fullscreen",
      "#start-pad",
      "#dpad",
      ".face",
    ]) {
      const b = await box(sel);
      assert(
        b.x >= 0 &&
          b.y >= 0 &&
          b.x + b.width <= width + 1 &&
          b.y + b.height <= height + 1,
        sel + " clipped at " + width,
      );
    }
  }

  await mobile.tap("#more");
  await mobile.selectOption("#touch", "off");
  await mobile.tap("#settings form button");
  assert(!(await mobile.isVisible("#keys .face")));
  await mobile.tap("#fullscreen");
  await mobile.waitForSelector("#player.full", { state: "detached" });
  console.log(
    "PASS portrait / landscape / multitouch / slide / floating stick / fullscreen",
  );
  await mobile.tap("#more");
  await mobile.selectOption("#renderer", "software");
  await mobile.tap("#restart");
  await mobile.waitForFunction(() =>
    document.querySelector("#stats").textContent.includes("Canvas 2D"),
  );
  console.log("PASS software renderer selection");
  if (!live) {
    nextRelease = true;
    await mobile.tap("#more");
    await mobile.tap("[data-open=manual]");
    await mobile.tap("#check-update");
    await mobile.tap("#manual form button");
    await mobile.tap("#more");
    await mobile.waitForSelector("#update");
    mobile.once("dialog", (dialog) => dialog.accept());
    await Promise.all([mobile.waitForEvent("load"), mobile.tap("#update")]);
    await mobile.waitForFunction(
      () =>
        crossOriginIsolated &&
        document.querySelector("#offline")?.textContent.includes("ready"),
    );
    assert.equal(await mobile.getAttribute("#dpad", "data-mode"), "dpad");
    console.log(
      "PASS controlled offline player update / preserved preferences",
    );
  }
  assert.deepEqual(errors, []);
  if (!live)
    assert(
      requests.every(
        ([m, p]) =>
          m === "GET" &&
          p.startsWith(prefix) &&
          !p.includes("?") &&
          !p.endsWith(".iso"),
      ),
    );
  console.log("PASS mobile / no media requests");
} finally {
  await browser.close();
  server.close();
}
