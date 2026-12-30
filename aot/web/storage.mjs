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
