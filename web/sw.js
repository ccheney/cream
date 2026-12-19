// Cream Persistent Cache-Once Service Worker for LogoKit assets.
// Ensures every ticker and brand logo requested from https://img.logokit.com is fetched
// at most ONCE (with bounded concurrency to avoid upstream burst limits) and served
// permanently from browser CacheStorage across reloads and restarts.

const LOGO_CACHE_NAME = 'cream-logokit-v3';
const MAX_CONCURRENT_FETCHES = 4;
const inflight = new Map();
const fetchQueue = [];
let activeFetches = 0;

self.addEventListener('install', (event) => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener('activate', (event) => {
  event.waitUntil(
    (async () => {
      const keys = await caches.keys();
      await Promise.all(
        keys
          .filter((k) => k.startsWith('cream-logokit-') && k !== LOGO_CACHE_NAME)
          .map((k) => caches.delete(k)),
      );
      await self.clients.claim();
    })(),
  );
});

function canonicalLogoKey(url) {
  // Strip publishable token from cache key so cache hits are token-independent and clean.
  return `https://img.logokit.com${url.pathname}`;
}

function enqueueFetch(fn) {
  return new Promise((resolve, reject) => {
    const run = async () => {
      activeFetches += 1;
      try {
        resolve(await fn());
      } catch (err) {
        reject(err);
      } finally {
        activeFetches -= 1;
        const next = fetchQueue.shift();
        if (next) next();
      }
    };
    if (activeFetches < MAX_CONCURRENT_FETCHES) {
      run();
    } else {
      fetchQueue.push(run);
    }
  });
}

self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return;

  let url;
  try {
    url = new URL(req.url);
  } catch {
    return;
  }
  if (url.origin !== 'https://img.logokit.com') return;

  const key = canonicalLogoKey(url);

  event.respondWith(
    (async () => {
      const cache = await caches.open(LOGO_CACHE_NAME);
      const cached = await cache.match(key);
      if (cached) {
        return cached;
      }

      // Singleflight deduplication + bounded upstream concurrency
      let pending = inflight.get(key);
      if (!pending) {
        pending = enqueueFetch(async () => {
          try {
            const resp = await fetch(req);
            if (resp.ok || resp.type === 'opaque') {
              await cache.put(key, resp.clone());
              return resp;
            }
            if (resp.status === 404) {
              // Cache true 404 misses permanently so nonexistent symbols are never re-requested.
              const miss = new Response(null, { status: 404, statusText: 'Not Found' });
              await cache.put(key, miss.clone());
              return miss;
            }
            // Do not permanently cache transient 429/5xx responses.
            return resp;
          } finally {
            inflight.delete(key);
          }
        });
        inflight.set(key, pending);
      }

      const result = await pending;
      return result.clone();
    })(),
  );
});
