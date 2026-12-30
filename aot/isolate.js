// Fingerprints are inserted by site_assets.py. Cache only the player, never media.
const release = "__VERSION__";
const shell = "__SHELL__";
const root = self.registration.scope;
const prefix = "orbit-static-shell/" + root + "/";
const nameOfCache = prefix + release;
const urls = new Map(
  Object.entries(shell).map(([path, integrity]) => [
    new URL(path, root).href,
    integrity,
  ]),
);
self.oninstall = (event) => {
  event.waitUntil(
    caches.open(nameOfCache).then((cache) =>
      cache.addAll(
        Array.from(
          urls,
          ([url, integrity]) =>
            new Request(url, {
              cache: "reload",
              mode: "same-origin",
              redirect: "error",
              integrity,
            }),
        ),
      ),
    ),
  );
};
// Only replace the active player after an explicit request or after all tabs close.
self.onmessage = (event) => {
  if (event.data === "activate") event.waitUntil(self.skipWaiting());
};
self.onactivate = (event) => {
  event.waitUntil(
    (async () => {
      for (const key of await caches.keys())
        if (key.startsWith(prefix) && key !== nameOfCache)
          await caches.delete(key);
      await self.clients.claim();
    })(),
  );
};
self.onfetch = (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  let url = new URL(request.url);
  if (request.mode === "navigate") url.search = "";
  if (url.href === root) url = new URL("index.html", root);
  if (!urls.has(url.href)) return;
  event.respondWith(
    (async () => {
      const response =
        (await caches.match(url.href, { cacheName: nameOfCache })) ??
        (await fetch(url.href, {
          mode: "same-origin",
          integrity: urls.get(url.href),
        }));
      const headers = new Headers(response.headers);
      headers.set("Cross-Origin-Opener-Policy", "same-origin");
      headers.set("Cross-Origin-Embedder-Policy", "require-corp");
      headers.set("Cross-Origin-Resource-Policy", "same-origin");
      if (url.pathname.endsWith(".mjs"))
        headers.set("Content-Type", "text/javascript");
      if (url.pathname.endsWith(".wasm"))
        headers.set("Content-Type", "application/wasm");
      return new Response(response.body, { status: response.status, headers });
    })(),
  );
};
