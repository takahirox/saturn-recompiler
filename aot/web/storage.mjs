// This database contains explicit media copies and replay slots only.
// Internal backup RAM and generated Wasm use separate stores.
let database;
async function table(name, mode, fn) {
  if (!database)
    database = await new Promise((ok, fail) => {
      const open = indexedDB.open("saturn-recompiler-library", 1);
      open.onupgradeneeded = () => {
        for (const key of ["media", "states", "selection"])
          open.result.createObjectStore(key);
      };
      open.onsuccess = () => ok(open.result);
      open.onerror = () => fail(open.error);
    });
  return new Promise((ok, fail) => {
    const tx = database.transaction(name, mode);
    const req = fn(tx.objectStore(name));
    tx.oncomplete = () => ok(req.result);
    tx.onabort = () => fail(tx.error);
  });
}
export const get = (name, key) => table(name, "readonly", (s) => s.get(key));
export const put = (name, key, value) =>
  table(name, "readwrite", (s) => s.put(value, key));
export const remove = (name, key) =>
  table(name, "readwrite", (s) => s.delete(key));
export const list = (kind) =>
  table("media", "readonly", (s) =>
    s.getAllKeys(IDBKeyRange.bound(kind + "/", kind + "/\uffff")),
  );
export const mediaId = (type, files) =>
  type +
  "/" +
  JSON.stringify(files.map((f) => [f.name, f.size, f.lastModified]));
export function packRam(data) {
  if (data.length !== 65536) throw Error("Unexpected RAM size");
  return Uint8Array.from({ length: 32768 }, (_, i) => data[2 * i + 1]);
}
export function unpackRam(data) {
  if (data.length !== 32768) throw Error("Expected 32 KiB");
  const full = new Uint8Array(65536).fill(255);
  data.forEach((v, i) => (full[i * 2 + 1] = v));
  return full;
}
export function blankRam() {
  const data = new Uint8Array(32768);
  data.set(new TextEncoder().encode("BackUpRam Format".repeat(4)));
  return unpackRam(data);
}

export function blankPower() {
  const data = new Uint8Array(524288);
  data.set(new TextEncoder().encode("BackUpRam Format".repeat(32)));
  return data;
}
// Portable replay v1, or v2 when a cartridge is connected. Only the initial backup memory, input transitions and
// verification metadata cross the file boundary. Preview pixels stay local.
const headerSize = 112;
const ramEnd = headerSize + 65536;
const digestSize = 32;
const maxBytes = 16 * 1024 * 1024;
const fields = ["frame", "pc", "slave", "cd"];
const magic = "SRPLAY01";
const withCart = "SRPLAY02";
const digest = async (bytes) =>
  new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));

export async function exportReplay(record) {
  const { program, second, ram, events, date } = record;
  const cartridge = record.cartridge ?? 0;
  if (cartridge === 1 && record.power?.length !== 524288)
    throw Error("Missing Power Memory.");
  const eventOffset = ramEnd + (cartridge === 1 ? 524288 : 0);
  if (events.byteLength + eventOffset + digestSize > maxBytes)
    throw Error("Replay exceeds the 16 MiB file limit.");
  const bytes = new Uint8Array(eventOffset + events.byteLength);
  const view = new DataView(bytes.buffer);
  bytes.set(new TextEncoder().encode((cartridge ? withCart : magic) + program));
  fields.forEach((key, i) => view.setUint32(72 + 4 * i, record[key], true));
  view.setUint32(88, Number(second), true);
  view.setFloat64(92, date, true);
  view.setUint32(100, events.length, true);
  bytes.set(ram, headerSize);
  view.setUint32(104, cartridge, true);
  if (cartridge === 1) bytes.set(record.power, ramEnd);
  events.forEach((value, i) =>
    view.setUint32(eventOffset + i * 4, value, true),
  );
  return new Blob([bytes, await digest(bytes)], {
    type: "application/octet-stream",
  });
}

export async function importReplay(file, program, cartridge = 0) {
  const eventOffset = ramEnd + (cartridge === 1 ? 524288 : 0);
  const size = file.size - digestSize;
  if (size < ramEnd || file.size > maxBytes || (size - ramEnd) % 8)
    throw Error("Invalid replay size.");
  const buffer = await file.arrayBuffer();
  const view = new DataView(buffer);
  const header = new TextDecoder().decode(new Uint8Array(buffer, 0, 72));
  if (!header.startsWith(magic) && !header.startsWith(withCart))
    throw Error("Unknown replay format.");
  if (header.slice(8) !== program)
    throw Error(
      "This replay needs a different program. Check the disc, BIOS and player version.",
    );
  const check = await digest(new Uint8Array(buffer, 0, size));
  if (check.some((n, i) => n !== view.getUint8(size + i)))
    throw Error("Damaged replay.");
  const cart = view.getUint32(104, true);
  if (cart > 3 || !!cart !== header.startsWith(withCart) || cart !== cartridge)
    throw Error("Select the matching cartridge and restart before importing.");
  if (size < eventOffset) throw Error("Missing Power Memory.");
  const second = view.getUint32(88, true),
    date = view.getFloat64(92, true);
  const length = view.getUint32(100, true);
  const record = { program, second: second === 1, date };
  fields.forEach((key, i) => (record[key] = view.getUint32(72 + i * 4, true)));
  if (
    second > 1 ||
    !Number.isSafeInteger(date) ||
    date < 0 ||
    date > 8640000000000000 ||
    length * 4 !== size - eventOffset ||
    !record.frame ||
    length > record.frame * 2
  )
    throw Error("Invalid replay metadata.");
  const events = new Uint32Array(length);
  for (let i = 0; i < length; i += 2) {
    const frame = view.getUint32(eventOffset + i * 4, true);
    if (frame >= record.frame || (i && frame <= events[i - 2]))
      throw Error("Invalid controller history.");
    events[i] = frame;
    events[i + 1] = view.getUint32(eventOffset + i * 4 + 4, true);
  }
  return {
    ...record,
    events,
    ram: new Uint8Array(buffer.slice(headerSize, ramEnd)),
    ...(cart ? { cartridge: cart } : {}),
    ...(cart === 1
      ? { power: new Uint8Array(buffer.slice(ramEnd, eventOffset)) }
      : {}),
  };
}
