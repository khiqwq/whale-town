const SHELL_CACHE = 'mingyue-shell-v11';
const SHELL_ASSETS = [
  './',
  './index.html',
  './icon.svg',
  './icon-192.png',
  './icon-512.png',
  './icon-maskable-192.png',
  './icon-maskable-512.png',
  './apple-touch-icon.png',
  './manifest.webmanifest',
  './styles/tokens.css',
  './styles/layout.css',
  './styles/components.css',
  './app/main.js',
  './app/catalog.js',
  './app/api.js',
  './app/store.js',
  './app/map/sprites.js',
  './app/map/world.js',
  './app/map/engine.js',
  './app/ui/dom.js',
  './app/ui/modal.js',
  './app/ui/palette.js',
  './app/ui/pwa.js',
  './app/ui/oobe.js',
  './app/ui/shell.js',
  './app/ui/views/fleet.js',
  './app/ui/views/command.js',
  './app/ui/views/brain.js',
  './app/ui/views/assets.js',
  './app/ui/views/market.js',
  './app/ui/views/town.js',
  './app/ui/views/settings.js',
];

const DYNAMIC_SEGMENTS = ['/api/', '/team/', '/mcp'];

self.addEventListener('install', (event) => {
  event.waitUntil(
    caches.open(SHELL_CACHE).then((cache) => cache.addAll(SHELL_ASSETS)).catch(() => {}),
  );
  self.skipWaiting();
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    caches.keys().then((keys) => Promise.all(
      keys.filter((k) => k !== SHELL_CACHE).map((k) => caches.delete(k)),
    )),
  );
  self.clients.claim();
});

self.addEventListener('fetch', (event) => {
  const { request } = event;
  if (request.method !== 'GET') return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  if (DYNAMIC_SEGMENTS.some((seg) => url.pathname === seg.replace(/\/$/, '') || url.pathname.includes(seg))) {
    return;
  }

  event.respondWith(
    fetch(request)
      .then((response) => {
        if (response && response.ok && response.type === 'basic') {
          const clone = response.clone();
          caches.open(SHELL_CACHE).then((cache) => cache.put(request, clone)).catch(() => {});
        }
        return response;
      })
      .catch(() => caches.match(request).then((hit) => hit || (request.mode === 'navigate' ? caches.match('./index.html') : Response.error()))),
  );
});
