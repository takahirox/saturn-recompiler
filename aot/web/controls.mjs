const $ = (id) => document.getElementById(id);
export function setupControls(send, enabled) {
  const keys = {
    ArrowUp: 0x1000,
    ArrowDown: 0x2000,
    ArrowLeft: 0x4000,
    ArrowRight: 0x8000,
    Enter: 2048,
    NumpadEnter: 2048,
    KeyZ: 1024,
    KeyX: 256,
    KeyC: 512,
    KeyA: 64,
    KeyS: 32,
    KeyD: 16,
    KeyQ: 8,
    KeyW: 128,
    KeyI: 0x10000000,
    KeyK: 0x20000000,
    KeyJ: 0x40000000,
    KeyL: 0x80000000,
    KeyU: 1024 << 16,
    KeyO: 256 << 16,
    KeyP: 512 << 16,
    ShiftRight: 2048 << 16,
  };
  const buttons = [...document.querySelectorAll("[data-bit]")];
  const held = new Map();
  let last = 0;
  function press(id, bits) {
    if (bits) held.set(id, bits);
    else held.delete(id);
    let next = 0;
    for (const v of held.values()) next |= v;
    if (last !== next) {
      last = next;
      for (const b of buttons)
        b.classList.toggle("pressed", !!(next & parseInt(b.dataset.bit, 16)));
      send(next, false);
    }
  }
  function reset() {
    held.clear();
    press("reset", 0);
    send(0, true);
  }
  addEventListener("blur", reset);
  addEventListener("keydown", (e) => {
    if (
      !enabled() ||
      e.metaKey ||
      e.ctrlKey ||
      e.altKey ||
      !Object.hasOwn(keys, e.code) ||
      e.target.matches("input,select,textarea") ||
      (e.target.matches("button,a") && e.code.includes("Enter"))
    )
      return;
    e.preventDefault();
    if (!e.repeat) press(e.code, keys[e.code]);
  });
  addEventListener("keyup", (e) => press(e.code, 0));
  function direction(e) {
    const box = $("dpad").getBoundingClientRect();
    const x = (e.clientX - box.left) / box.width - 0.5,
      y = (e.clientY - box.top) / box.height - 0.5;
    if (Math.max(Math.abs(x), Math.abs(y)) > 0.76) return 0;
    return (
      (x < -0.14 ? 0x4000 : x > 0.14 ? 0x8000 : 0) |
      (y < -0.14 ? 0x1000 : y > 0.14 ? 0x2000 : 0)
    );
  }
  for (const b of buttons) {
    const d = b.parentElement.id === "dpad";
    b.onpointerdown = (e) => {
      if (!enabled()) return;
      e.preventDefault();
      b.setPointerCapture(e.pointerId);
      press(e.pointerId, d ? direction(e) : parseInt(b.dataset.bit, 16));
    };
    b.onpointermove = (e) => {
      if (d && b.hasPointerCapture(e.pointerId))
        press(e.pointerId, direction(e));
    };
    b.onlostpointercapture =
      b.onpointercancel =
      b.onpointerup =
        (e) => press(e.pointerId, 0);
    b.oncontextmenu = (e) => e.preventDefault();
    b.onclick = (e) => {
      if (!e.detail && enabled()) {
        press(b, parseInt(b.dataset.bit, 16));
        setTimeout(() => press(b, 0), 100);
      }
    };
  }
  const map = [
    1024, 256, 512, 64, 32, 16, 128, 8, 0, 2048, 0, 0, 4096, 8192, 16384, 32768,
  ];
  function poll() {
    let bits = 0;
    if (enabled() && document.hasFocus() && navigator.getGamepads) {
      let index = 0;
      for (const g of navigator.getGamepads()) {
        if (!g || g.mapping !== "standard") continue;
        let value = 0;
        map.forEach((n, i) => {
          if (g.buttons[i]?.pressed) value |= n;
        });
        for (let i = 0; i < 2; i++)
          value |=
            g.axes[i] < -0.45
              ? map[14 - i * 2]
              : g.axes[i] > 0.45
                ? map[15 - i * 2]
                : 0;
        bits |= value << (16 * index++);
        if (index === 2) break;
      }
    }
    press("gamepads", bits);
    requestAnimationFrame(poll);
  }
  poll();
  return reset;
}
