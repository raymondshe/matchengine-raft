// Pure redeploy-detection tests. Run with `npm test` (esbuild + node:test).

import assert from "node:assert/strict";
import { test } from "node:test";

import { entryFromHtml, entryFromScripts, watchForNewBuild } from "../src/lib/build";

test("entryFromScripts finds the hashed Vite bundle", () => {
  assert.equal(
    entryFromScripts([
      "http://127.0.0.1:8080/assets/vendor-abc.js",
      "http://127.0.0.1:8080/assets/index-DS-s_sE2.js",
    ]),
    "/assets/index-DS-s_sE2.js",
  );
});

test("entryFromScripts ignores dev-server and non-entry scripts", () => {
  assert.equal(entryFromScripts(["http://127.0.0.1:5173/src/main.tsx"]), null);
  assert.equal(entryFromScripts([]), null);
});

test("entryFromHtml reads the module script from the SPA shell", () => {
  const html = [
    "<!doctype html><html><body><div id=\"root\"></div>",
    "<script type=\"module\" crossorigin src=\"/assets/index-1865wjpl.js\"></script>",
    "</body></html>",
  ].join("");
  assert.equal(entryFromHtml(html), "/assets/index-1865wjpl.js");
});

test("entryFromHtml ignores a shell without a hashed entry", () => {
  assert.equal(entryFromHtml("<script type=\"module\" src=\"/src/main.tsx\"></script>"), null);
  assert.equal(entryFromHtml(""), null);
});

async function flush() {
  await new Promise((resolve) => setTimeout(resolve, 0));
  await new Promise((resolve) => setTimeout(resolve, 0));
}

async function runWatcher(options: {
  html: string;
  storage?: Map<string, string>;
  throwOnStorage?: boolean;
}) {
  const originalWindow = (globalThis as unknown as { window?: unknown }).window;
  const originalDocument = (globalThis as unknown as { document?: unknown }).document;
  const originalFetch = globalThis.fetch;
  let interval: (() => void) | null = null;
  let listener: (() => void) | null = null;
  let reloads = 0;
  const fakeWindow = {
    location: {
      pathname: "/",
      reload: () => {
        reloads += 1;
      },
    },
    get sessionStorage() {
      if (options.throwOnStorage) throw new Error("storage blocked");
      return {
        getItem: (key: string) => options.storage?.get(key) ?? null,
        setItem: (key: string, value: string) => options.storage?.set(key, value),
      };
    },
    setInterval: (callback: () => void) => {
      interval = callback;
      return 1;
    },
    clearInterval: () => {
      interval = null;
    },
  };
  const fakeDocument = {
    scripts: [{ src: "http://127.0.0.1:8080/assets/index-old.js" }],
    visibilityState: "visible",
    hidden: false,
    addEventListener: (_name: string, callback: () => void) => {
      listener = callback;
    },
    removeEventListener: () => {
      listener = null;
    },
  };
  (globalThis as unknown as { window: unknown }).window = fakeWindow;
  (globalThis as unknown as { document: unknown }).document = fakeDocument;
  globalThis.fetch = (async () => new Response(options.html, { status: 200 })) as typeof fetch;
  const stop = watchForNewBuild(1_000);
  try {
    if (!interval) throw new Error("watcher did not register an interval");
    assert.ok(listener);
    (interval as () => void)();
    await flush();
    return { reloads };
  } finally {
    stop();
    globalThis.fetch = originalFetch;
    (globalThis as unknown as { window?: unknown }).window = originalWindow;
    (globalThis as unknown as { document?: unknown }).document = originalDocument;
  }
}

test("watchForNewBuild reloads a stale tab even when sessionStorage is blocked", async () => {
  const result = await runWatcher({
    html: '<script type="module" src="/assets/index-new.js"></script>',
    throwOnStorage: true,
  });
  assert.equal(result.reloads, 1);
});

test("watchForNewBuild respects the reload guard and ignores unchanged shells", async () => {
  const guarded = new Map<string, string>([
    ["terminal-build-reload", String(Date.now())],
  ]);
  const recent = await runWatcher({
    html: '<script type="module" src="/assets/index-new.js"></script>',
    storage: guarded,
  });
  assert.equal(recent.reloads, 0);
  const unchanged = await runWatcher({
    html: '<script type="module" src="/assets/index-old.js"></script>',
    throwOnStorage: true,
  });
  assert.equal(unchanged.reloads, 0);
  const staleStorage = new Map<string, string>([
    ["terminal-build-reload", String(Date.now() - 60_000)],
  ]);
  const stale = await runWatcher({
    html: '<script type="module" src="/assets/index-new.js"></script>',
    storage: staleStorage,
  });
  assert.equal(stale.reloads, 1);
});
