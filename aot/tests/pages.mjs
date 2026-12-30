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
  txt: "text/plain",
  wasm: "application/wasm",
  svg: "image/svg+xml",
  webmanifest: "application/manifest+json",
};
const requests = [];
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
  await page.locator("#slot-list button").first().click();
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
  console.log("PASS offline media library and local Wasm cache");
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
