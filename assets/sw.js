const CACHE_NAME = 'silicate-pwa';

const APP_SHELL = './index.html';
const filesToCache = [
  './',
  APP_SHELL,
  './silicate.js',
  './silicate_bg.wasm',
];

/* Start the service worker and cache all of the app's content */
self.addEventListener('install', (event) => {
  self.skipWaiting();
  event.waitUntil(
    caches.open(CACHE_NAME).then((cache) =>
      // Bypass the HTTP cache's freshness check, see `fetchFresh`.
      cache.addAll(filesToCache.map((url) => new Request(url, { cache: 'no-cache' })))
    )
  );
});

/* Take over the page that registered us, so it can reload with isolation headers */
self.addEventListener('activate', (event) => {
  event.waitUntil(self.clients.claim());
});

/*
 * WebAssembly threads need SharedArrayBuffer, which browsers only expose on
 * cross-origin isolated pages. GitHub Pages can't set response headers, so
 * add them here instead.
 */
function withIsolationHeaders(response) {
  // Error and redirect responses (status 0) can't be rewrapped.
  if (response.status === 0) {
    return response;
  }
  const headers = new Headers(response.headers);
  headers.set('Cross-Origin-Opener-Policy', 'same-origin');
  headers.set('Cross-Origin-Embedder-Policy', 'require-corp');
  headers.set('Cross-Origin-Resource-Policy', 'same-origin');
  // These statuses must have a null body, or the constructor throws.
  const body = [204, 205, 304].includes(response.status) ? null : response.body;
  return new Response(body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

/*
 * Build outputs have no hash in their names, so silicate.js and
 * silicate_bg.wasm from different deploys look alike but don't work together.
 * Always revalidate with the server rather than trusting the HTTP cache, which
 * could otherwise serve one of them from before a deploy.
 */
function fetchFresh(request) {
  return fetch(request, { cache: 'no-cache' });
}

/* Look up the offline copy of a request. Cache failures count as a miss. */
async function matchCached(request) {
  try {
    const cache = await caches.open(CACHE_NAME);
    const cached = await cache.match(request);
    if (cached || request.mode !== 'navigate') {
      return cached;
    }
    // The app is a single page, so any navigation can be served by its shell,
    // e.g. when the URL has a query string.
    return await cache.match(APP_SHELL);
  } catch (error) {
    console.warn('Could not read from the cache', error);
    return undefined;
  }
}

/* Save a response for offline use. Failing to (e.g. over quota) isn't fatal. */
async function updateCached(request, response) {
  try {
    const cache = await caches.open(CACHE_NAME);
    await cache.put(request, response);
  } catch (error) {
    console.warn('Could not write to the cache', error);
  }
}

/* Serve from the network, falling back to the cache when offline */
async function respond(event) {
  const { request } = event;

  let response;
  try {
    response = await fetchFresh(request);
  } catch (error) {
    const cached = await matchCached(request);
    if (cached) {
      return withIsolationHeaders(cached);
    }
    throw error;
  }

  if (response.status === 200) {
    // Clone now, before the page starts consuming the body. `waitUntil` keeps
    // the worker alive until the write finishes, without delaying the response.
    event.waitUntil(updateCached(request, response.clone()));
  } else if (!response.ok) {
    response = (await matchCached(request)) || response;
  }
  return withIsolationHeaders(response);
}

self.addEventListener('fetch', (event) => {
  const { request } = event;
  // Only GET responses can be cached, and other origins' responses aren't ours
  // to store or relabel. Leave those to the browser.
  if (request.method !== 'GET' || new URL(request.url).origin !== self.location.origin) {
    return;
  }
  event.respondWith(respond(event));
});
