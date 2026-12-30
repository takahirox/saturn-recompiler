import { renderer } from "./engine.mjs";
onmessage = async ({ data: { runtime, memory, canvas } }) => {
  const draw = await renderer(runtime);
  const flags = new Int32Array(memory, 0, 4),
    data = new Uint8Array(memory, 16);
  const ctx = canvas.getContext("2d", { alpha: false });
  postMessage("ready");
  // A chain of zero-delay timers incurs a minimum delay on Chromium.
  // Hand the worker its next task immediately. Atomics.wait sleeps until
  // a new snapshot is ready, without blocking audio or the UI.
  const tasks = new MessageChannel();
  tasks.port1.onmessage = pump;
  function pump() {
    Atomics.wait(flags, 0, 0);
    const { pixels, w, h } = draw(data);
    Atomics.store(flags, 0, 0);
    if (canvas.width !== w || canvas.height !== h) {
      canvas.width = w;
      canvas.height = h;
    }
    ctx.putImageData(new ImageData(pixels, w, h), 0, 0);
    Atomics.add(flags, 1, 1);
    tasks.port2.postMessage(0);
  }
  pump();
};
