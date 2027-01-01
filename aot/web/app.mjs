import { setupControls } from "./controls.mjs";
import {
  get,
  put,
  remove,
  list,
  mediaId,
  packRam,
  unpackRam,
  blankRam,
  blankPower,
  importReplay,
  exportReplay,
} from "./storage.mjs";
import { PcmQueue, backupStore, media } from "./engine.mjs";
const faults = {
  1: "Odd instruction address",
  2: "No compiled block matches the target address",
  3: "Unsupported instruction or delay slot",
  7: "SH-2 DMA transfer limit exceeded",
  8: "SCU DMA transfer limit exceeded",
  9: "Could not read the disc sector",
};
const $ = (id) => document.getElementById(id);
const forceSoftware =
  new URLSearchParams(location.search).get("video") === "software";
const chosen = { disc: [], rom: [] };
let ready = false,
  session = "",
  gain,
  saveSlot,
  revision = 0;
let worker,
  ctx,
  output,
  queue,
  cursor = 0,
  pad = 0,
  paused = false,
  muted = false;
const hex = (x) => x.toString(16).padStart(8, "0");
const controls = (reset = false) =>
  worker?.postMessage({
    control: true,
    reset: reset === true,
    pad,
    paused,
    muted,
    progressive: $("progressive").checked,
  });
function play(pcm) {
  if (!ctx || muted || paused || !pcm.length) return;
  const buffer = ctx.createBuffer(2, pcm.length / 2, 44100);
  for (let c = 0; c < 2; c++) {
    const v = buffer.getChannelData(c);
    for (let i = 0; i < v.length; i++) v[i] = pcm[2 * i + c] / 32768;
  }
  if (cursor > ctx.currentTime + 0.22) return;
  const source = ctx.createBufferSource();
  source.buffer = buffer;
  source.connect(gain);
  if (cursor < ctx.currentTime) cursor = ctx.currentTime + 0.045;
  source.start(cursor);
  cursor += buffer.duration;
}
$("launch").onclick = () => launch();
$("restart").onclick = () => {
  $("settings").close();
  launch();
};
async function launch(replay) {
  const file = chosen.disc,
    bios = chosen.rom[0];
  if (!file.length) {
    $("status").textContent = "Select a disc first.";
    return;
  }
  if (
    !crossOriginIsolated ||
    !HTMLCanvasElement.prototype.transferControlToOffscreen
  ) {
    $("status").textContent =
      "This browser requires shared memory and OffscreenCanvas support.";
    return;
  }
  const cartridge = replay?.cartridge ?? (replay ? 0 : +$("cartridge").value);
  const run = ++revision;
  $("saving").textContent = "";
  const audio = new AudioContext();
  audio.resume().catch(() => {});
  await stop();
  if (run !== revision) {
    audio.close();
    return;
  }
  ctx = audio;
  gain = ctx.createGain();
  gain.connect(audio.destination);
  updateVolume();
  cursor = 0;
  worker?.terminate();
  worker = null;
  const surface = document.createElement("canvas");
  surface.tabIndex = 0;
  surface.setAttribute("aria-label", "Saturn");
  $("screen").querySelector("canvas").replaceWith(surface);
  const canvas = surface.transferControlToOffscreen();

  $("empty").hidden = true;
  $("cache").textContent = $("stats").textContent = $("fps").textContent = "";
  $("status").textContent = "Starting…";
  boot("Starting…");
  paused = false;
  pad = 0;
  $("launch").hidden = true;
  $("pause").hidden = false;
  $("pause").disabled = false;
  $("pause").textContent = "Pause";
  $("restart").disabled = false;
  surface.focus({ preventScroll: true });
  try {
    await audio.audioWorklet.addModule("./engine.mjs");
    if (audio !== ctx) return;
    const pcm = new PcmQueue();
    const node = new AudioWorkletNode(audio, "orbit-output", {
      numberOfInputs: 0,
      numberOfOutputs: 1,
      outputChannelCount: [2],
      processorOptions: { memory: pcm.memory },
    });
    node.connect(gain);
    node.onprocessorerror = () => {
      if (ctx === audio) $("status").textContent = "Audio processing stopped.";
    };
    output = node;
    queue = pcm;
    if (muted || paused) queue.enable(false);
  } catch (e) {
    if (ctx !== audio) return;
    console.warn("AudioWorklet unavailable, using scheduled audio.", e.message);
  }
  worker = new Worker("./worker.mjs", { type: "module" });
  activeCart = cartridge;
  cartStatus();
  screenLock();
  worker.onerror = (e) => {
    failure(e.message);
  };
  worker.onmessage = ({ data: d }) => {
    if (run !== revision) return;
    if (d.error) failure(d.error);
    if (d.progress) boot(($("status").textContent = d.progress));
    if (d.checkpoint) saveReplay(d.checkpoint);
    if (d.save) $("saving").textContent = d.save;
    if (d.info) {
      const i = d.info;
      session = JSON.stringify([
        "v1",
        i.program,
        file.map((f) => [f.name, f.size]),
        bios?.name,
        ...(cartridge ? [cartridge] : []),
      ]);
      ready = true;
      boot();
      $("step").disabled = !paused;
      $("states").disabled = false;
      $("cache").textContent = [
        i.hit
          ? "Reused cached Wasm"
          : i.saved
            ? "Compiled and cached"
            : "Compiled without caching",
        (i.bytes / 1048576).toFixed(2) + " MiB",
        Math.round(i.ms) + " ms",
        i.blocks.toLocaleString("en-US") + " blocks",
        i.passes ? "Additional passes " + i.passes : "",
        i.tracks ? "Tracks " + i.tracks : "",
      ]
        .filter(Boolean)
        .join(" · ");
    }
    if (d.pcm) play(d.pcm);
    if (d.state) {
      const s = d.state;

      const playback = queue?.stats();
      const meter = $("stats");
      meter.dataset.timing = JSON.stringify([
        s.f,
        s.drawn,
        s.fps,
        s.rate,
        s.slotStarts,
        s.directPeak,
      ]);
      meter.dataset.audio = JSON.stringify(
        playback ? { ...playback, context: audio.state } : null,
      );
      $("fps").textContent = paused ? "Paused" : s.fps + " fps";
      const backend = !s.drawn
        ? "Waiting for the first frame…"
        : ["Wasm · Canvas 2D", "Wasm · WebGPU display", "WebGPU composition"][
            s.backend
          ];
      const share = s.drawn ? Math.round((100 * s.gpuFrames) / s.drawn) : 0;
      $("performance").hidden = false;
      $("video-mode").textContent =
        s.drawn && s.backend
          ? "WebGPU · " + share + "% of frames composed on GPU"
          : backend;
      $("video-rate").textContent =
        s.fps === "…"
          ? "Measuring playback…"
          : s.rate + " fields/s · " + s.fps + " frames/s submitted";
      $("frame-time").textContent = s.timing
        ? `Frame gap P95 ${s.timing.p95.toFixed(1)} ms · ${s.timing.late}/${s.timing.count} over 25 ms`
        : "Measuring frame intervals…";
      $("execution-rate").textContent =
        "CPU worker " +
        s.executionMs.toFixed(1) +
        " ms average · " +
        s.longestMs.toFixed(1) +
        " ms peak" + (s.parallelAudio ? " · Parallel audio" : "");
      $("audio-rate").textContent = muted
        ? "Audio muted"
        : audio.state !== "running"
          ? "Audio " + audio.state
          : playback
            ? "Audio buffer " +
              playback.queued +
              " ms · " +
              playback.underruns +
              " underruns"
            : "Scheduled audio";
      $("stats").textContent = [
        "Field   " + s.f + "  /  CD " + s.cd,
        "Rate " +
          s.rate +
          " fields/s" +
          (s.progressive ? " / deinterlaced" : ""),
        playback
          ? "Audio " +
            playback.queued +
            " ms / underruns " +
            playback.underruns +
            " (" +
            playback.starvedMs +
            " ms) / overruns " +
            playback.overruns
          : "Scheduled audio",
        backend + " · GPU fields " + s.gpuFrames + " / " + s.drawn,
        "Master  " + hex(s.master),
        "Slave   " + hex(s.slave),
        "68000   " +
          hex(s.soundpc) +
          "  /  PCM peak " +
          s.samples +
          (s.cdAudio ? " · CD-DA peak " + s.cdPeak : ""),
        "SCSP starts " + s.slotStarts + " / dry peak " + s.directPeak,
        ...(s.effects || s.fxMissing
          ? ["SCSP DSP " + s.effects + (s.fxMissing ? " / uncompiled" : "")]
          : []),
        ...(s.dsp || s.dspUnknown
          ? ["SCU DSP " + s.dsp + (s.dspUnknown ? " / uncompiled" : "")]
          : []),
      ].join("\n");
      if (s.err) failure("");
      $("step").disabled = !paused || !!s.err;
      $("status").textContent = s.err
        ? [
            "Stopped " + s.err,
            faults[s.err] || "Execution fault",
            (s.active === 1 ? "Slave" : "Master") +
              " PC " +
              hex(s.active === 1 ? s.slave : s.master),
          ].join(" · ")
        : s.sound
          ? "Audio CPU stopped · " +
            (s.sound === 1
              ? "Compiled code mismatch"
              : "Unsupported instruction")
          : "Running locally · static Wasm";
    }
  };
  $("saving").textContent = $("persist").checked ? "" : "Autosave disabled.";
  worker.postMessage(
    {
      file,
      bios,
      canvas,
      software: forceSoftware || $("renderer").value === "software",
      parallelAudio: $("parallel-audio").checked,
      audioMemory: queue?.memory,
      mode: 1,
      cartridge,
      persist: $("persist").checked && !replay,
      replay,
      second: $("second").checked,
    },
    [canvas],
  );
  controls();
}
function failure(message) {
  saveSlot = null;
  ready = false;
  $("states").disabled = $("pause").disabled = $("step").disabled = true;
  $("launch").hidden = false;
  $("launch").disabled = !chosen.disc.length;
  $("pause").hidden = true;
  if (message) $("status").textContent = message;
  boot(message || "Execution stopped");
  paused = true;
  screenLock();
}
const resetKeys = setupControls(
  (bits, reset) => {
    pad = bits;
    controls(reset);
  },
  () => !!worker && !paused && !document.querySelector("dialog[open]"),
);
async function stop() {
  const old = worker;
  resetKeys();
  if (old && ready)
    await new Promise((resolve) => {
      old.addEventListener("message", function done({ data }) {
        if (data.finished) {
          old.removeEventListener("message", done);
          resolve();
        }
      });
      old.postMessage({ finish: true });
      old.addEventListener("error", resolve, { once: true });
    });
  old?.terminate();
  if (worker !== old) return;
  worker = null;
  cartStatus();
  boot();
  screenLock();
  saveSlot = null;
  ready = false;
  output?.disconnect();
  output = null;
  queue = null;
  ctx?.close();
  ctx = null;
  gain = null;
  $("launch").hidden = false;
  $("pause").hidden = true;
  $("pause").disabled =
    $("states").disabled =
    $("step").disabled =
    $("restart").disabled =
      true;
  $("empty").hidden = false;
  const screen = $("screen").querySelector("canvas");
  const blank = document.createElement("canvas");
  blank.tabIndex = 0;
  blank.setAttribute("aria-label", "Saturn");
  screen.replaceWith(blank);
  $("stats").textContent = $("fps").textContent = "";
  $("performance").hidden = true;
}
function updateVolume() {
  const level = +$("volume").value;
  $("settings-volume").value = level;
  $("level").textContent = level + "%";
  $("mute").setAttribute("aria-pressed", String(muted));
  if (gain)
    gain.gain.setTargetAtTime(muted ? 0 : level / 100, ctx.currentTime, 0.008);
}
$("volume").oninput = () => {
  if (muted) $("mute").click();
  updateVolume();
};
$("mute").onclick = () => {
  muted = !muted;
  queue?.enable(!muted && !paused);
  updateVolume();
  if (!muted) ctx?.resume();
  controls();
};
function pause(value) {
  if (!worker || paused === value) return;
  paused = value;
  screenLock();
  resetKeys();
  queue?.enable(!paused && !muted);
  $("pause").textContent = paused ? "Resume" : "Pause";
  $("fps").textContent = paused ? "Paused" : "";
  $("step").disabled = !ready || !paused;
  if (!paused) {
    ctx?.resume();
    $("screen").querySelector("canvas").focus({ preventScroll: true });
  }
}
$("pause").onclick = () => pause(!paused);
$("step").onclick = () => worker?.postMessage({ step: true });
let background = false;
document.addEventListener("visibilitychange", () => {
  if (document.hidden) {
    background = $("autoPause").checked && !paused && !!worker;
    if (background) pause(true);
  } else if (background) {
    background = false;
    pause(false);
  }
});
function openPanel(id) {
  if (id === "settings") resetKeys();
  else pause(true);
  $(id).showModal();
  $(id).scrollTop = 0;
}
$("help").onclick = () => openPanel("manual");
$("more").onclick = () => openPanel("settings");
$("enable-audio").onclick = () => {
  ctx?.resume();
  $("settings").close();
};
for (const [b, target] of [
  ["advanced", "storage"],
  ["debug", "diagnostics"],
]) {
  $(b).onclick = () => {
    const open = $(target).hidden;
    if (open) pause(true);
    $(target).hidden = !open;
    $(b).setAttribute("aria-expanded", String(open));
  };
}
const compact = matchMedia("(max-width: 1099px), (any-pointer: coarse)");
const coarse = matchMedia("(any-pointer: coarse)");
function layout() {
  const touch = $("touch").value;
  const show = touch === "on" || (touch === "auto" && coarse.matches);
  $("player").classList.toggle("pads", show);
  $("player").classList.toggle("compact", compact.matches);
  $("keys").hidden = !show;
  if (compact.matches) $("compact-actions").append($("secondary"));
  else $("fps").before($("secondary"));
  resetKeys();
}
compact.addEventListener("change", layout);
coarse.addEventListener("change", layout);
function exitPlayer() {
  $("player").classList.remove("expanded");
  if (document.fullscreenElement) return document.exitFullscreen();
}
function fullscreenLabel() {
  const full =
    !!document.fullscreenElement || $("player").classList.contains("expanded");
  $("fullscreen").setAttribute(
    "aria-label",
    full ? "Exit fullscreen" : "Fullscreen",
  );
  $("fullscreen").title = full ? "Exit fullscreen" : "Fullscreen";
  $("player").classList.toggle("full", full);
  resetKeys();
}
document.addEventListener("fullscreenchange", fullscreenLabel);
for (const link of document.querySelectorAll("[data-open]")) {
  link.onclick = async () => {
    const target = link.dataset.open;
    $("settings").close();
    if (target === "manual") return openPanel(target);
    pause(true);
    await exitPlayer();
    fullscreenLabel();
    if ($(target).hidden)
      $(target === "storage" ? "advanced" : "debug").click();
    $(target).focus({ preventScroll: true });
    $(target).scrollIntoView({ block: "start" });
  };
}
let lock,
  acquiring = false;
const wantLock = () =>
  $("awake").checked && !!worker && !paused && !document.hidden;
async function screenLock() {
  if (!navigator.wakeLock) {
    $("wake-status").textContent = "This browser controls screen sleep.";
    return;
  }
  $("wake-status").textContent = "";
  if (!wantLock()) {
    const current = lock;
    lock = null;
    await current?.release().catch(() => {});
    return;
  }
  if (acquiring || lock) return;
  acquiring = true;
  try {
    const current = await navigator.wakeLock.request("screen");
    if (!wantLock()) await current.release();
    else {
      lock = current;
      current.onrelease = () => {
        if (lock === current) lock = null;
      };
    }
  } catch {
    $("wake-status").textContent = "Unable to keep the screen awake.";
  } finally {
    acquiring = false;
  }
}
document.addEventListener("visibilitychange", screenLock);
function boot(message = "") {
  $("boot-message").textContent = message;
  $("boot-message").hidden = !message;
}

$("fullscreen").onclick = async () => {
  const player = $("player");
  if (document.fullscreenElement || player.classList.contains("expanded")) {
    await exitPlayer();
    return fullscreenLabel();
  }
  try {
    await player.requestFullscreen();
  } catch {
    player.classList.add("expanded");
    fullscreenLabel();
  }
};
addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !document.querySelector("dialog[open]")) {
    $("player").classList.remove("expanded");
    fullscreenLabel();
  }
});
$("settings-volume").oninput = () => {
  $("volume").value = $("settings-volume").value;
  $("volume").dispatchEvent(new Event("input"));
  $("volume").dispatchEvent(new Event("change"));
};
$("settings").onclose = () => {
  if (!document.querySelector("dialog[open]") && worker && !paused)
    $("screen").querySelector("canvas").focus({ preventScroll: true });
};
const modes = [...$("direction").querySelectorAll("button")];
function direction(mode) {
  resetKeys();
  $("dpad").dataset.mode = mode;
  for (const button of modes)
    button.setAttribute("aria-pressed", String(mode === button.dataset.mode));
}
let preferred = "fixed";
try {
  preferred = localStorage.getItem("orbit-ui:direction") || preferred;
} catch {}
direction(
  modes.some((b) => b.dataset.mode === preferred) ? preferred : "fixed",
);
for (const button of modes)
  button.onclick = () => {
    direction(button.dataset.mode);
    try {
      localStorage.setItem("orbit-ui:direction", button.dataset.mode);
    } catch {}
  };
let activeCart = 0;
function cartStatus() {
  const pick = $("cartridge");
  if (pick.selectedIndex === -1) pick.value = "0";
  $("cart-state").textContent =
    worker && +pick.value !== activeCart
      ? "Active: " + pick.options[activeCart].text + ". Select Reset to apply."
      : [
          "Optional. Changes apply on Play or Reset.",
          "Extra save space. Manage saves under Advanced.",
          "Temporary work memory.",
          "Temporary work memory.",
        ][+pick.value];
}
for (const [id, apply] of [
  ["cartridge", cartStatus],
  ["display-filter", (v) => ($("screen").dataset.filter = v)],
  [
    "renderer",
    () => {
      $("renderer").disabled = forceSoftware;
      $("renderer-note").textContent = forceSoftware
        ? "The URL requests software rendering."
        : !navigator.gpu
          ? "WebGPU is unavailable in this browser."
          : "";
      if (forceSoftware) $("renderer").value = "software";
    },
  ],
  ["touch", layout],
  ["awake", screenLock],
  ["slide", () => {}],
  ["progressive", () => controls()],
  ["autoPause", () => {}],
  ["persist", () => {}],
  ["second", () => {}],
  ["parallel-audio", () => {}],
  ["volume", updateVolume],
]) {
  const el = $(id),
    key = "orbit-ui:" + id,
    check = el.type === "checkbox";
  try {
    const v = localStorage.getItem(key);
    if (v !== null) {
      if (check) el.checked = v === "true";
      else el.value = v;
    }
  } catch {}
  const update = () => apply(check ? el.checked : el.value);
  update();
  el.onchange = () => {
    try {
      localStorage.setItem(key, check ? el.checked : el.value);
    } catch {}
    update();
  };
}
$("clear").onclick = () => {
  const r = indexedDB.deleteDatabase("orbit-static");
  r.onsuccess = () => ($("cache").textContent = "Cache cleared.");
  r.onerror = r.onblocked = () =>
    ($("cache").textContent = "Close other tabs and retry.");
};
let picker;
const current = { disc: null, rom: null },
  changed = new Set();
function showMedia(kind, files, key) {
  chosen[kind] = files;
  current[kind] = key;
  $(kind + "-name").textContent =
    mediaLabel(files.map((f) => f.name)) ||
    (kind === "disc" ? "No disc selected." : "No BIOS selected.");
  mediaStatus(kind);
  $(kind + "-clear").disabled = !files.length;
  const b = document.querySelector("aside [data-picker=" + kind + "]");
  b.textContent = files.length ? "Change" : "Insert";
  $("launch").disabled = !chosen.disc.length;
  const btn = document.querySelector("#empty [data-picker=disc]");
  btn.hidden = !!chosen.disc.length;
  document.querySelector("#empty [data-picker=rom]").hidden =
    !!chosen.rom.length;
  $("media-ready").hidden = !chosen.disc.length || !chosen.rom.length;
  if (!chosen.disc.length) $("status").textContent = "";
  if (chosen.disc.length && !worker)
    $("status").textContent = "Press Play to compile locally.";
}
async function choose(kind, files, key = null, save = false) {
  changed.add(kind);
  try {
    if (files.length) {
      if (kind === "rom" && (files.length !== 1 || files[0].size !== 524288))
        throw Error("Select a 512 KiB BIOS.");
      if (kind === "disc") {
        if (
          files.some((f) => !f.size || !/[.](iso|chd|bin|cue)$/i.test(f.name))
        )
          throw Error("CHD / ISO / BIN / CUE + BIN");
        await media(files);
      }
    }
  } catch (e) {
    $("status").textContent = $("library-note").textContent = e.message;
    return;
  }
  if (worker || ctx) {
    ++revision;
    await stop();
  }
  showMedia(kind, files, key);
  $("library").close();
  try {
    if (key) await put("selection", kind, key);
    else {
      await remove("selection", kind);
      if (save && files.length && chosen[kind] === files)
        await keepCopy(kind, files);
    }
  } catch {
    $("status").textContent = "Session only. Local copy could not be saved.";
  }
}
async function library(kind) {
  picker = kind;
  $("copies").replaceChildren();
  $("library-note").textContent = "";
  $("library-title").textContent =
    kind === "disc" ? "My discs" : "My BIOS files";
  $("format").textContent =
    kind === "disc" ? "CHD · ISO · BIN · CUE + BIN" : "Japanese BIOS · 512 KiB";
  $("remember").checked = false;
  openPanel("library");
  await copies(kind);
}
function sizeLabel(bytes) {
  if (bytes < 1024) return bytes + " B";
  const shift = bytes < 1048576 ? 10 : bytes < 1073741824 ? 20 : 30;
  return (
    (bytes / 2 ** shift).toFixed(1) +
    " " +
    { 10: "KiB", 20: "MiB", 30: "GiB" }[shift]
  );
}
function mediaLabel(names) {
  return names.length > 1
    ? (names.find((n) => /\.cue$/i.test(n)) ?? names[0]) +
        " + " +
        (names.length - 1) +
        " more"
    : names[0];
}
function mediaStatus(kind, message) {
  const files = chosen[kind];
  const size = files.reduce((total, f) => total + f.size, 0);
  $(kind + "-state").textContent = files.length
    ? sizeLabel(size) +
      " · " +
      (message || (current[kind] ? "Saved in browser" : "Session only"))
    : "";
}
const filter = $("filter-copies");
filter.oninput = () => {
  const term = filter.value.toLowerCase().trim();
  const rows = [...$("copies").children];
  for (const li of rows) li.hidden = !li.dataset.names.includes(term);
  $("empty-copies").hidden = !rows.length || rows.some((li) => !li.hidden);
};
let libraryRevision = 0;
async function copies(kind) {
  const version = ++libraryRevision;
  const matches = () => version === libraryRevision && $("library").open;
  $("copies").replaceChildren();
  filter.hidden = $("empty-copies").hidden = true;
  filter.value = "";
  const keep = $("keep-current");
  keep.hidden = !chosen[kind].length || !!current[kind];
  keep.disabled = false;
  keep.textContent =
    kind === "disc" ? "Save current disc" : "Save current BIOS";
  keep.onclick = async () => {
    keep.disabled = true;
    const files = chosen[kind];
    try {
      await keepCopy(kind, files);
      if (matches()) await copies(kind);
    } catch {
      if (matches()) {
        keep.disabled = false;
        $("library-note").textContent =
          "Could not save a browser copy. Check available space.";
      }
    }
  };
  $("library-size").textContent = "Checking browser storage…";
  try {
    const keys = await list(kind);
    if (!matches()) return;
    let total = 0;
    for (const key of keys) {
      const li = document.createElement("li"),
        pick = document.createElement("button"),
        del = document.createElement("button");
      const files = JSON.parse(key.slice(kind.length + 1));
      const names = files.map(([name]) => name);
      const size = files.reduce((n, entry) => n + entry[1], 0);
      total += size;
      const active = current[kind] === key;
      li.dataset.names = names.join(" ").toLowerCase();
      pick.textContent = mediaLabel(names);
      const detail = document.createElement("span");
      detail.textContent = sizeLabel(size) + (active ? " · Selected" : "");
      pick.append(detail);
      pick.setAttribute("aria-pressed", String(active));
      pick.onclick = async () => {
        if (active) return $("library").close();
        const files = await get("media", key).catch(() => null);
        if (!matches()) return;
        if (files) await choose(kind, files, key);
        else $("library-note").textContent = "Copy unavailable";
      };
      del.textContent = "Remove";
      del.setAttribute("aria-label", "Remove " + names[0]);
      del.onclick = async () => {
        if (
          !confirm(
            active
              ? "Remove this browser copy and clear the selection? Playback will stop."
              : "Remove this browser copy only?",
          )
        )
          return;
        try {
          await remove("media", key);
          if (current[kind] === key) await choose(kind, []);
          if (matches()) await copies(kind);
        } catch (e) {
          if (matches()) $("library-note").textContent = e.message;
        }
      };
      li.append(pick, del);
      $("copies").append(li);
    }
    filter.hidden = keys.length < 2;
    $("library-size").textContent = keys.length
      ? keys.length +
        (keys.length === 1 ? " copy" : " copies") +
        " · " +
        sizeLabel(total)
      : "No saved copies yet.";
  } catch {
    if (matches()) $("library-size").textContent = "Local library unavailable.";
  }
}
async function keepCopy(kind, files) {
  mediaStatus(kind, "Saving…");
  try {
    const key = mediaId(kind, files);
    await put("media", key, files);
    if (chosen[kind] !== files) return;
    current[kind] = key;
    await put("selection", kind, key);
  } finally {
    mediaStatus(kind);
  }
}
for (const b of document.querySelectorAll("[data-picker]"))
  b.onclick = () => library(b.dataset.picker);
$("open-file").onclick = () => {
  $(picker).value = "";
  $(picker).click();
};
for (const kind of ["disc", "rom"]) {
  const input = $(kind),
    zone = $(kind + "-drop");
  input.onchange = () => {
    const files = [...input.files];
    if (files.length)
      choose(
        kind,
        files,
        null,
        $("library").open && picker === kind && $("remember").checked,
      );
  };
  $(kind + "-clear").onclick = () => {
    input.value = "";
    choose(kind, []);
  };
  zone.ondragover = (e) => {
    e.preventDefault();
    zone.classList.add("drag");
  };
  zone.ondragleave = () => zone.classList.remove("drag");
  zone.ondrop = (e) => {
    e.preventDefault();
    zone.classList.remove("drag");
    choose(kind, [...e.dataTransfer.files]);
  };
  (async () => {
    const key = await get("selection", kind);
    if (!key) return;
    const files = await get("media", key);
    if (files && !changed.has(kind) && !worker) showMedia(kind, files, key);
  })().catch(() => {});
}
for (const event of ["dragover", "drop"])
  addEventListener(event, (e) => e.preventDefault());

async function currentBackup(power, db) {
  // A pending autosave, disabled persistence or replay can make the live
  // bytes newer than the stored copy. Export without changing either one.
  if (!ready || !worker || (power && activeCart !== 1)) return db.load(power);
  const { port1, port2 } = new MessageChannel();
  try {
    return await new Promise((ok, fail) => {
      const timeout = setTimeout(
        () => fail(Error("Could not read live backup memory.")),
        3000,
      );
      port1.onmessage = ({ data }) => {
        clearTimeout(timeout);
        if (!data) fail(Error("No memory connected."));
        else ok(data);
      };
      worker.postMessage({ dump: power ? "power" : "internal", port: port2 }, [
        port2,
      ]);
    });
  } finally {
    port1.close();
  }
}
async function manageRam(action) {
  const notice = $("backup-notice");
  const power = $("memory-kind").value === "power";
  const title = power ? "Power Memory" : "internal memory";
  const blank = power ? blankPower : blankRam;
  notice.textContent = "";
  try {
    const db = await backupStore();
    if (action === "export") {
      const ram = (await currentBackup(power, db)) ?? blank();
      download(
        new Blob([power ? ram : packRam(ram)]),
        power ? "saturn-power.bkr" : "saturn-backup.bkr",
      );
      return;
    }
    const file = $("ram").files[0];
    if (action === "import" && file?.size !== (power ? 524288 : 32768))
      throw Error(
        power
          ? "Expected a 512 KiB Power Memory file."
          : "Expected a 32 KiB internal backup file.",
      );
    if (
      !confirm(
        "Stop playback and replace all saves in " +
          title +
          "? Export a copy first.",
      )
    )
      return;
    const raw =
      action === "erase" ? null : new Uint8Array(await file.arrayBuffer());
    const ram = raw ? (power ? raw : unpackRam(raw)) : blank();
    ++revision;
    await stop();
    if (power) await db.save(null, ram);
    else await db.save(ram);
    notice.textContent = "Memory updated. Press Play.";
  } catch (e) {
    notice.textContent = e.message;
  }
}
$("export").onclick = () => manageRam("export");
$("erase").onclick = () => manageRam("erase");
$("memory-kind").onchange = () => {
  $("backup-notice").textContent = "";
};
$("import").onclick = () => {
  $("ram").value = "";
  $("ram").click();
};
$("ram").onchange = () => manageRam("import");
const capacity = 16;
let listing = 0,
  activeSlot,
  updating = false;
function download(blob, name) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.download = name;
  a.href = url;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 2000);
}
function duration(frames) {
  const seconds = Math.floor(frames / 60);
  const pad = (n) => String(n).padStart(2, "0");
  return [
    Math.floor(seconds / 3600),
    Math.floor(seconds / 60) % 60,
    seconds % 60,
  ]
    .map(pad)
    .join(":");
}
async function preview() {
  // Capture only on demand, while the player is paused.
  const bitmap = await createImageBitmap($("screen").querySelector("canvas"));
  try {
    const ctx = new OffscreenCanvas(128, 96).getContext("2d");
    ctx.drawImage(bitmap, 0, 0, 128, 96);
    return ctx.getImageData(0, 0, 128, 96);
  } finally {
    bitmap.close();
  }
}
function slotButtons() {
  const busy = updating || !!saveSlot || !ready;
  $("save-slot").disabled = $("import-slot").disabled = busy || !activeSlot;
  for (const action of ["load", "export", "delete"])
    $(action + "-slot").disabled = busy || !activeSlot?.item;
  $("save-slot").textContent = activeSlot?.item ? "Overwrite" : "Save";
}
async function updateSlot(key, operation) {
  if (updating) return;
  updating = true;
  slotButtons();
  const config = session;
  try {
    const message = await operation();
    if (config === session) {
      $("slot-info").textContent = message;
      await slots(key);
    }
  } catch (e) {
    $("slot-info").textContent = e.message;
  } finally {
    updating = false;
    slotButtons();
  }
}
async function saveReplay(record) {
  if (!saveSlot) return;
  const { key, image } = saveSlot;
  saveSlot = null;
  await updateSlot(key, async () => {
    if (!record.frame)
      throw Error("Resume playback before saving the first field.");
    record.preview = await image;
    await put("states", key, record);
    return "Saved locally.";
  });
}
async function slots(preferred) {
  const host = $("slot-list");
  const token = ++listing;
  host.replaceChildren();
  activeSlot = null;
  slotButtons();
  try {
    const rows = await Promise.all(
      Array.from({ length: capacity }, async (_, i) => {
        const key = session + "/" + (i + 1);
        return { key, number: i + 1, item: await get("states", key) };
      }),
    );
    if (token !== listing || !$("slots").open) return;
    const used = rows
      .filter((r) => r.item)
      .sort((a, b) => b.item.date - a.item.date);
    $("slot-count").textContent =
      used.length + " of " + capacity + " slots used";
    const next = rows.find((r) => !r.item);
    if (next) used.unshift(next);
    const selected = used.find((r) => r.key === preferred) || used[0];
    for (const row of used) {
      const b = document.createElement("button");
      b.setAttribute("aria-pressed", "false");
      const { item, number } = row;
      const label = document.createElement("strong");
      label.textContent = item
        ? "Slot " + number + " · " + duration(item.frame)
        : "+ New state";
      if (item?.preview instanceof ImageData) {
        const tile = document.createElement("canvas");
        tile.width = 128;
        tile.height = 96;
        tile.setAttribute("aria-hidden", "true");
        tile.getContext("2d").putImageData(item.preview, 0, 0);
        b.append(tile);
      }
      b.append(label);
      if (item) {
        const time = document.createElement("span");
        time.textContent = new Date(item.date).toLocaleString("en-US", {
          dateStyle: "medium",
          timeStyle: "short",
        });
        b.append(time);
      }
      b.onclick = () => {
        host
          .querySelector("[aria-pressed=true]")
          ?.setAttribute("aria-pressed", "false");
        b.setAttribute("aria-pressed", "true");
        activeSlot = row;
        slotButtons();
      };
      host.append(b);
      if (row === selected) b.click();
    }
    host
      .querySelector("[aria-pressed=true]")
      ?.scrollIntoView({ block: "nearest" });
  } catch (e) {
    $("slot-info").textContent = e.message;
  }
}
$("save-slot").onclick = () => {
  if (
    !activeSlot ||
    saveSlot ||
    updating ||
    !ready ||
    (activeSlot.item && !confirm("Replace this slot?"))
  )
    return;
  saveSlot = { key: activeSlot.key, image: preview().catch(() => null) };
  slotButtons();
  worker.postMessage({ checkpoint: true });
};
$("load-slot").onclick = () => {
  const { preview: unused, ...record } = activeSlot.item;
  if (
    record.frame > 3600 &&
    !confirm(
      "Replay " +
        duration(record.frame) +
        " from boot? This may take a while. Reset cancels playback.",
    )
  )
    return;
  $("slots").close();
  launch(record);
};
$("delete-slot").onclick = () => {
  if (!confirm("Delete this slot?")) return;
  const key = activeSlot.key;
  updateSlot(key, async () => {
    await remove("states", key);
    return "Slot deleted.";
  });
};
$("export-slot").onclick = async () => {
  const { item, number } = activeSlot;
  try {
    download(await exportReplay(item), "saturn-slot-" + number + ".srp");
    $("slot-info").textContent = "Replay exported with the initial backup RAM.";
  } catch (e) {
    $("slot-info").textContent = e.message;
  }
};
$("import-slot").onclick = () => {
  $("replay-file").value = "";
  $("replay-file").click();
};
$("replay-file").onchange = () => {
  const file = $("replay-file").files[0];
  if (!file || !activeSlot || saveSlot || updating || !ready) return;
  const { key, item } = activeSlot;
  const program = JSON.parse(session)[1];
  updateSlot(key, async () => {
    const record = await importReplay(file, program, activeCart);
    if (item && !confirm("Replace this slot with the imported replay?"))
      return "Import canceled.";
    await put("states", key, record);
    return "Replay imported. Select Load to play.";
  });
};
$("slots").onclose = () => {
  ++listing;
  activeSlot = null;
  $("slot-list").replaceChildren();
};
$("states").onclick = () => {
  $("slot-info").textContent = "";
  $("settings").close();
  openPanel("slots");
  slots();
};
async function isolation() {
  const problem =
    "Shared memory requires a top-level window and service workers. Reopen this page in a regular browser tab.";
  if (
    crossOriginIsolated &&
    ["localhost", "127.0.0.1"].includes(location.hostname) &&
    location.pathname.split("/").length === 2
  ) {
    $("offline").textContent = "Local server mode";
    return;
  }
  const token = "orbit-init:" + new URL("./", location.href).pathname;
  try {
    if (!crossOriginIsolated) {
      $("status").textContent = "Preparing shared memory…";
      if (window.top !== window || sessionStorage.getItem(token))
        throw Error(problem);
    }
    const reg = await navigator.serviceWorker.register("./isolate.js", {
      scope: "./",
      updateViaCache: "none",
    });
    if (!reg.active) {
      const sw = reg.installing || reg.waiting;
      if (sw)
        await new Promise((ok, fail) => {
          const check = () => {
            if (sw.state === "activated") ok();
            else if (sw.state === "redundant") fail(Error(problem));
          };
          sw.addEventListener("statechange", check);
          check();
        });
    }
    if (!crossOriginIsolated) {
      sessionStorage.setItem(token, "1");
      location.reload();
      return;
    }
    sessionStorage.removeItem(token);
    const offer = () => {
      if (!reg.waiting) return;
      $("update").hidden = false;
      $("more").classList.add("has-update");
      $("offline").textContent = "A new version is ready. Open More to update.";
    };
    const watch = () => reg.installing?.addEventListener("statechange", offer);
    reg.addEventListener("updatefound", watch);
    $("check-update").hidden = false;
    $("check-update").onclick = async () => {
      try {
        await reg.update();
        $("offline").textContent = reg.installing
          ? "Downloading update…"
          : "Update check complete.";
        offer();
      } catch {
        $("offline").textContent =
          "Unable to check for updates. Try again when online.";
      }
    };
    $("update").onclick = async () => {
      if (worker && !confirm("Stop playback and reload the updated player?"))
        return;
      $("update").disabled = true;
      ++revision;
      await stop();
      if (!reg.waiting) return location.reload();
      navigator.serviceWorker.addEventListener(
        "controllerchange",
        () => location.reload(),
        { once: true },
      );
      reg.waiting.postMessage("activate");
    };
    $("offline").textContent = "Player ready for offline use.";
    watch();
    offer();
  } catch {
    $("offline").textContent = "Offline cache unavailable.";
    if (!crossOriginIsolated) $("status").textContent = problem;
  }
}
isolation();
