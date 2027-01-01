import {forEachPageRun} from "./engine.mjs";
// One fragment per display dot. Arithmetic stays integer until the final
// unorm conversion. The packet layout is defined by View::packet.
export async function createGpu() {
  const adapter = await navigator.gpu?.requestAdapter();
  if (!adapter || adapter.info?.isFallbackAdapter) return null;
  const response = await fetch(new URL("./saturn.wgsl", import.meta.url));
  if (!response.ok) throw Error("Missing composition shader");
  const shader = await response.text();
  const device = await adapter.requestDevice();
  const format = navigator.gpu.getPreferredCanvasFormat();
  const module = device.createShaderModule({ code: shader });
  const { messages } = await module.getCompilationInfo();
  const errors = messages.filter((m) => m.type === "error");
  if (errors.length) throw Error(errors.map(m => m.lineNum + " " + m.message).join("\n"));
  const pipeline = await device.createRenderPipelineAsync({
    layout: "auto",
    vertex: { module, entryPoint: "vertex" },
    fragment: { module, entryPoint: "fragment", targets: [{ format }] },
  });
  const [info, sprites, vram] = [704 * 512 * 4 + 16, 704 * 512 * 2, 524288].map(
    (size) => device.createBuffer({
      size, usage: GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST,
    }),
  );
  const group = device.createBindGroup({
    layout: pipeline.getBindGroupLayout(0),
    entries: [info, sprites, vram].map((buffer, binding) => ({
      binding, resource: { buffer },
    })),
  });
  const { queue } = device;
  function submit(frame, texture) {
    if (frame.packet) {
      queue.writeBuffer(info, 0, frame.packet);
      queue.writeBuffer(sprites, 0, frame.sprites);
      forEachPageRun(frame.dirty??-1,(start,len)=>queue.writeBuffer(vram,start,frame.vram,start,len));
    } else {
      queue.writeBuffer(info, 0, new Uint32Array([frame.w, 0]));
      queue.writeBuffer(info, 16, frame.pixels);
    }
    const encoder = device.createCommandEncoder();
    const pass = encoder.beginRenderPass({
      colorAttachments: [{
        view: texture.createView(), loadOp: "clear", storeOp: "store",
        clearValue: [0, 0, 0, 1],
      }],
    });
    pass.setPipeline(pipeline);
    pass.setBindGroup(0, group);
    pass.draw(3);
    pass.end();
    queue.submit([encoder.finish()]);
  }
  // Readback is reserved for the start-up checks and tests.
  async function verify(frame, expected) {
    const { w, h } = frame;
    const stride = Math.ceil(w / 64) * 256;
    const texture = device.createTexture({
      size: [w, h], format,
      usage: GPUTextureUsage.RENDER_ATTACHMENT | GPUTextureUsage.COPY_SRC,
    });
    const buffer = device.createBuffer({
      size: stride * h, usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ,
    });
    try {
      submit(frame, texture);
      const encoder = device.createCommandEncoder();
      encoder.copyTextureToBuffer({ texture }, { buffer, bytesPerRow: stride }, [w, h]);
      queue.submit([encoder.finish()]);
      await buffer.mapAsync(GPUMapMode.READ);
      const got = new Uint8Array(buffer.getMappedRange());
      const bgra = format === "bgra8unorm";
      for (let y = 0; y < h; y++) {
        for (let x = 0; x < w * 4; x++) {
          const channel = bgra && !(x & 1) ? x ^ 2 : x;
          if (got[y * stride + channel] !== expected[y * w * 4 + x])
            throw Error("GPU mismatch at " + (x >> 2) + ", " + y);
        }
      }
    } finally {
      buffer.destroy();
      texture.destroy();
    }
  }
  return { device, format, submit, verify };
}

// Two deterministic scenes exercise tile lookup, palette mirroring, windows,
// high resolution, color offsets, sprites and a mixed bitmap. No user data.
export async function checkGpu(gpu, draw, reference) {
  const input = new Uint8Array(0x182400);
  const data = new DataView(input.buffer);
  const reg = (off, value) => data.setUint16(0x181000 + off, value);
  let seed = 193;
  for (let i = 0x100000; i < 0x181000; i++) {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    input[i] = seed >>> 24;
  }
  for (const [address, word] of [
    [0, 4],
    [6, 73],
    [12, 24],
    [14, 32],
    [16, 90],
    [18, 32],
    [20, 90],
    [22, 70],
    [24, 24],
    [26, 70],
    [32, 0x8000],
  ])
    data.setUint16(address, word);
  reg(0x200, 1);
  reg(0xe0, 12);
  reg(0xf0, 7);
  reg(0xf8, 0x0305);
  reg(0x20, 3);
  reg(0x30, 0xc002);
  reg(0x32, 0x8021);
  reg(0x7a, 0x8900);
  reg(0x8e, 0xca00);
  reg(0xc0, 124);
  reg(0xc4, 512);
  reg(0xc6, 383);
  reg(0xd0, 2);
  for (const mixed of [false, true]) {
    reg(0, mixed ? 0x8001 : 0x81c3);
    reg(0x28, mixed ? 0x1132 : 0x1011);
    reg(0xec, mixed ? 1 : 0);
    reg(0x9a, mixed ? 0x110f : 0);
    reg(0xe8, mixed ? 2 : 0);
    reg(0x22, mixed ? 0x3402 : 0);
    reg(0x108, 15);
    reg(0x110, mixed ? 3 : 0);
    reg(0x114, 0x1ee);
    if (mixed) {
      input[0x1813fa] = 1;
      for (let y = 0; y < 224; y++) {
        reg(0x400 + y * 16, 3);
        reg(0x402 + y * 16, y & 3);
        reg(0x404 + y * 16, y - 112);
        reg(0x40c + y * 16, 112 - y);
      }
    }
    const frame = draw(input, null, true);
    if (!frame.packet) throw Error("Expected a GPU frame");
    await gpu.verify(frame, reference(input).pixels);
  }
}
