import { PresentationClock, renderer } from "./engine.mjs";
import { createGpu, checkGpu } from "./gpu.mjs";

async function display(canvas, runtime, software) {
  if (!software && navigator.gpu) {
    let gpu;
    try {
      gpu = await createGpu();
      if (gpu) {
        await checkGpu(gpu, await renderer(runtime), await renderer(runtime));
        const ctx = canvas.getContext("webgpu");
        if (ctx) {
          const { device, format } = gpu;
          ctx.configure({ device, format, alphaMode: "opaque" });
          const lost = () => postMessage({ lost: true });
          device.lost.then(lost);
          device.onuncapturederror = lost;
          return {
            gpu: true,
            show: (frame) => gpu.submit(frame, ctx.getCurrentTexture()),
          };
        }
        gpu.device.destroy();
      }
    } catch (error) {
      gpu?.device.destroy();
      console.warn("WebGPU check failed", error.message);
    }
  }
  const ctx = canvas.getContext("2d", { alpha: false });
  if (!ctx)
    throw Error("Cannot initialize the display. Reload with ?video=software.");
  return {
    gpu: false,
    show: ({ pixels, w, h }) =>
      ctx.putImageData(new ImageData(pixels, w, h), 0, 0),
  };
}

onmessage = async ({
  data: { runtime, memory, intervals, canvas, software },
}) => {
  const draw = await renderer(runtime);
  const flags = new Int32Array(memory, 0, 6),
    presentation = new Float64Array(memory, 24, 1),
    data = new Uint8Array(memory, 32);
  const clock = new PresentationClock();
  const timer = new Int32Array(new SharedArrayBuffer(4));
  const output = await display(canvas, runtime, software);
  postMessage("ready");
  // A posted task gives OffscreenCanvas a presentation opportunity between
  // fields. Release the shared slot as soon as Wasm owns its private copy.
  const tasks = new MessageChannel();
  tasks.port1.onmessage = pump;
  const captured = () => Atomics.store(flags, 0, 0);
  let pending = -1,
    submitted = 0,
    last = 0;
  function pump() {
    Atomics.wait(flags, 0, 0);
    const deadline = presentation[0];
    const dirty = Atomics.load(flags, 4);
    const frame = draw(
      data,
      captured,
      output.gpu,
      dirty,
      Atomics.load(flags, 5),
    );
    // Keep changes from intervening software fields for the next GPU draw.
    pending |= dirty;
    if (frame.packet) {
      frame.dirty = pending;
      pending = 0;
    }
    if (canvas.width !== frame.w || canvas.height !== frame.h) {
      canvas.width = frame.w;
      canvas.height = frame.h;
    }
    const delay = clock.delay(
      deadline,
      performance.timeOrigin + performance.now(),
    );
    if (delay > 0.25) Atomics.wait(timer, 0, 0, delay);
    output.show(frame);
    const now = performance.now();
    Atomics.store(
      intervals,
      submitted++ & 127,
      Math.round((now - last) * 1000),
    );
    last = now;
    Atomics.store(flags, 2, frame.packet ? 2 : output.gpu ? 1 : 0);
    if (frame.packet) Atomics.add(flags, 3, 1);
    Atomics.add(flags, 1, 1);
    tasks.port2.postMessage(0);
  }
  pump();
};
