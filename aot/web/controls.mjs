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
  const pad = $("dpad");
  let stick = null;
  function releaseStick() {
    if (stick) press(stick.id, 0);
    stick = null;
    pad.style.removeProperty("--x");
    pad.style.removeProperty("--y");
  }
  function reset() {
    held.clear();
    releaseStick();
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
    if (e.pointerId !== stick?.id) return;
    const dx = e.clientX - stick.x,
      dy = e.clientY - stick.y;
    const distance = Math.hypot(dx, dy);
    const radius = stick.width * 0.29;
    const scale = radius / Math.max(distance, radius);
    pad.style.setProperty("--x", dx * scale + "px");
    pad.style.setProperty("--y", dy * scale + "px");
    const threshold = Math.max(stick.width * 0.09, distance * 0.38268343);
    const horizontal =
      Math.abs(dx) >= threshold ? (dx < 0 ? 0x4000 : 0x8000) : 0;
    const vertical = Math.abs(dy) >= threshold ? (dy < 0 ? 0x1000 : 0x2000) : 0;
    press(e.pointerId, horizontal | vertical);
  }
  pad.onpointerdown = (e) => {
    if (!enabled() || stick) return;
    e.preventDefault();
    const box = pad.getBoundingClientRect();
    const floating = $("direction").value === "floating";
    stick = {
      id: e.pointerId,
      width: box.width,
      x: floating ? e.clientX : box.left + box.width / 2,
      y: floating ? e.clientY : box.top + box.height / 2,
    };
    pad.setPointerCapture(e.pointerId);
    direction(e);
  };
  pad.onpointermove = direction;
  pad.onlostpointercapture =
    pad.onpointercancel =
    pad.onpointerup =
      (e) => {
        if (stick?.id === e.pointerId) releaseStick();
      };
  pad.oncontextmenu = (e) => e.preventDefault();
  for (const b of buttons) {
    b.tabIndex = -1;
    if (!pad.contains(b) && !b.closest(".face")) {
      b.onpointerdown = (e) => {
        if (!enabled()) return;
        e.preventDefault();
        b.setPointerCapture(e.pointerId);
        press(e.pointerId, parseInt(b.dataset.bit, 16));
      };
      b.onlostpointercapture =
        b.onpointercancel =
        b.onpointerup =
          (e) => press(e.pointerId, 0);
      b.oncontextmenu = (e) => e.preventDefault();
    }
    b.onclick = (e) => {
      if (!e.detail && enabled()) {
        press(b, parseInt(b.dataset.bit, 16));
        setTimeout(() => press(b, 0), 100);
      }
    };
  }
  const face = document.querySelector("#keys .face");
  const hitButton = (e) => {
    const hit = document.elementFromPoint(e.clientX, e.clientY);
    press(
      e.pointerId,
      hit?.matches(".face [data-bit]") ? parseInt(hit.dataset.bit, 16) : 0,
    );
  };
  face.onpointerdown = (e) => {
    if (!enabled()) return;
    e.preventDefault();
    face.setPointerCapture(e.pointerId);
    hitButton(e);
  };
  face.onpointermove = (e) => {
    if (enabled() && face.hasPointerCapture(e.pointerId) && $("slide").checked)
      hitButton(e);
  };
  face.onlostpointercapture =
    face.onpointercancel =
    face.onpointerup =
      (e) => press(e.pointerId, 0);
  face.oncontextmenu = (e) => e.preventDefault();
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
