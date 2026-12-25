// Mux Mobile PWA Service Worker — offline shell cache, network-only /api/
const CACHE_NAME = "mux-pwa-shell-v6";
const SHELL_ASSETS = [
  "/",
  "/index.html",
  "/styles.css",
  "/ground.js",
  "/ghostty_vt.js",
  "/ghostty-vt.wasm",
  "/app.js",
  "/terminal.js",
  "/blue-noise-64.bin",
  "/glow.png",
  "/fonts/JetBrainsMono-Regular.ttf",
  "/fonts/JetBrainsMono-Bold.ttf",
  "/manifest.webmanifest",
  "/icon.svg",
  "/icon-192.png",
  "/icon-512.png",
];

self.addEventListener("install", (event) => {
  event.waitUntil(
    caches
      .open(CACHE_NAME)
      .then((cache) => cache.addAll(SHELL_ASSETS))
      .then(() => self.skipWaiting())
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((key) => key !== CACHE_NAME)
            .map((key) => caches.delete(key))
        )
      )
      .then(() => self.clients.claim())
  );
});

self.addEventListener("fetch", (event) => {
  const req = event.request;
  if (req.method !== "GET") {
    return;
  }
  const url = new URL(req.url);
  // Always bypass cache for daemon API and WebSocket endpoints.
  if (url.origin !== self.location.origin || url.pathname.startsWith("/api/")) {
    return;
  }

  event.respondWith(
    fetch(req)
      .then((resp) => {
        if (resp && resp.ok) {
          const copy = resp.clone();
          caches.open(CACHE_NAME).then((cache) => cache.put(req, copy));
        }
        return resp;
      })
      .catch(() => caches.match(req).then((cached) => cached || caches.match("/")))
  );
});
