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
    stick = null;
    pad.style.removeProperty("--x");
    pad.style.removeProperty("--y");
  }
  function reset() {
    held.clear();
    contacts.clear();
    releaseStick();
    press("reset", 0);
    send(0, true);
  }
  addEventListener("blur", reset);
  screen.orientation?.addEventListener("change", reset);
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
  // Pick the actual contact under the finger. Touch browsers can retarget
  // pointerdown to a button next to the contact, including across a gap.
  const player = $("player"),
    contacts = new Map();
  const octants = [
    0x8000, 0xa000, 0x2000, 0x6000, 0x4000, 0x5000, 0x1000, 0x9000,
  ];
  function steer(e, contact) {
    const mode = pad.dataset.mode;
    const box = contact.box;
    const cx = box.left + box.width / 2,
      cy = box.top + box.height / 2;
    const x = e.clientX - cx,
      y = e.clientY - cy;
    if (mode === "dpad") {
      const inside =
        Math.abs(x) <= box.width / 2 && Math.abs(y) <= box.height / 2;
      const mask =
        (Math.abs(x) > box.width / 6 ? (x < 0 ? 0x4000 : 0x8000) : 0) |
        (Math.abs(y) > box.height / 6 ? (y < 0 ? 0x1000 : 0x2000) : 0);
      press(e.pointerId, inside ? mask : 0);
      return;
    }
    if (!contact.origin) {
      if (mode === "fixed" && Math.hypot(x, y) > box.width / 2) return;
      contact.origin = mode === "floating" ? [x, y] : [0, 0];
    }
    const [ox, oy] = contact.origin,
      dx = x - ox,
      dy = y - oy;
    const distance = Math.hypot(dx, dy),
      limit = box.width * 0.27;
    const clamp = (v) => Math.min(limit, Math.max(-limit, v));
    const offset = (start, delta) =>
      clamp(clamp(start) + (delta * limit) / Math.max(distance, limit)) + "px";
    pad.style.setProperty("--x", offset(ox, dx));
    pad.style.setProperty("--y", offset(oy, dy));
    // Separate the entry and exit thresholds to keep small thumb tremors
    // from toggling directions, including near diagonal boundaries.
    const old = held.get(e.pointerId);
    if (distance < (old ? 8 : 12)) return press(e.pointerId, 0);
    const angle = (Math.atan2(dy, dx) * 4) / Math.PI;
    const prev = octants.indexOf(old);
    if (prev !== -1 && Math.cos(((angle - prev) * Math.PI) / 4) > 0.88) return;
    press(e.pointerId, octants[(Math.round(angle) + 8) % 8]);
  }
  function faceBit(target) {
    return target?.matches(".face button")
      ? parseInt(target.dataset.bit, 16)
      : 0;
  }
  player.addEventListener(
    "pointerdown",
    (e) => {
      if (!enabled() || e.button !== 0) return;
      const target = document.elementFromPoint(e.clientX, e.clientY);
      const side = target?.closest("#keys .left, #keys .right");
      if (!side) return;
      e.preventDefault();
      const heldButton = target.matches(".left > button, .right > button");
      const kind = heldButton
        ? "hold"
        : side.classList.contains("left")
          ? "direction"
          : "face";
      const contact = { kind };
      const id = e.pointerId;
      if (kind === "direction") {
        if (stick !== null) return;
        if (pad.dataset.mode !== "dpad") stick = id;
        contact.box = pad.getBoundingClientRect();
        steer(e, contact);
      } else
        press(
          id,
          heldButton ? parseInt(target.dataset.bit, 16) : faceBit(target),
        );
      contacts.set(id, contact);
      side.setPointerCapture(id);
    },
    true,
  );
  player.addEventListener("pointermove", (e) => {
    const contact = contacts.get(e.pointerId);
    if (!contact || !enabled()) return;
    if (contact.kind === "direction") steer(e, contact);
    if (contact.kind === "face" && $("slide").checked)
      press(
        e.pointerId,
        faceBit(document.elementFromPoint(e.clientX, e.clientY)),
      );
  });
  for (const type of ["lostpointercapture", "pointercancel", "pointerup"])
    player.addEventListener(type, (e) => {
      if (!contacts.delete(e.pointerId)) return;
      if (e.pointerId === stick) releaseStick();
      press(e.pointerId, 0);
    });
  // Prevent a retargeted touch from synthesizing an unrelated toolbar click.
  player.addEventListener(
    "touchstart",
    (e) => {
      if (
        e.cancelable &&
        [...e.changedTouches].some((t) =>
          document.elementFromPoint(t.clientX, t.clientY)?.closest("#keys"),
        )
      )
        e.preventDefault();
    },
    { passive: false },
  );
  $("keys").oncontextmenu = (e) => e.preventDefault();
  for (const b of buttons) {
    b.tabIndex = -1;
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
