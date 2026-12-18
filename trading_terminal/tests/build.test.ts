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

async function runWatcher(options: { html?: string; status?: number }) {
  const originalWindow = (globalThis as unknown as { window?: unknown }).window;
  const originalDocument = (globalThis as unknown as { document?: unknown }).document;
  const originalFetch = globalThis.fetch;
  let interval: (() => void) | null = null;
  let reloads = 0;
  const updates: string[] = [];
  const fakeWindow = {
    location: {
      pathname: "/",
      reload: () => {
        reloads += 1;
      },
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
    addEventListener: () => {},
    removeEventListener: () => {},
  };
  (globalThis as unknown as { window: unknown }).window = fakeWindow;
  (globalThis as unknown as { document: unknown }).document = fakeDocument;
  let fetches = 0;
  globalThis.fetch = (async () => {
    fetches += 1;
    if (options.status) return new Response("", { status: options.status });
    return new Response(options.html ?? "", { status: 200 });
  }) as typeof fetch;
  const stop = watchForNewBuild(1_000, (entry) => updates.push(entry));
  try {
    if (!interval) throw new Error("watcher did not register an interval");
    const runCheck = async () => {
      (interval as () => void)();
      await flush();
    };
    await runCheck();
    await runCheck();
    return { reloads, updates, fetches, runCheck };
  } finally {
    stop();
    globalThis.fetch = originalFetch;
    (globalThis as unknown as { window?: unknown }).window = originalWindow;
    (globalThis as unknown as { document?: unknown }).document = originalDocument;
  }
}

test("watchForNewBuild reports a new entry without silently reloading", async () => {
  const result = await runWatcher({
    html: '<script type="module" src="/assets/index-new.js"></script>',
  });
  // Two checks observe the same new shell but only one notice is emitted.
  assert.deepEqual(result.updates, ["/assets/index-new.js"]);
  assert.equal(result.reloads, 0);
});

test("watchForNewBuild ignores unchanged shells and failed build checks", async () => {
  const unchanged = await runWatcher({
    html: '<script type="module" src="/assets/index-old.js"></script>',
  });
  assert.deepEqual(unchanged.updates, []);
  assert.equal(unchanged.reloads, 0);
  const failed = await runWatcher({ status: 503 });
  assert.deepEqual(failed.updates, []);
  assert.equal(failed.reloads, 0);
});

test("watchForNewBuild can be stopped before a check", async () => {
  const originalWindow = (globalThis as unknown as { window?: unknown }).window;
  const originalDocument = (globalThis as unknown as { document?: unknown }).document;
  const originalFetch = globalThis.fetch;
  let interval: (() => void) | null = null;
  const updates: string[] = [];
  (globalThis as unknown as { window: unknown }).window = {
    location: { pathname: "/" },
    setInterval: (callback: () => void) => {
      interval = callback;
      return 1;
    },
    clearInterval: () => {
      interval = null;
    },
  };
  (globalThis as unknown as { document: unknown }).document = {
    scripts: [{ src: "http://127.0.0.1:8080/assets/index-old.js" }],
    visibilityState: "visible",
    hidden: false,
    addEventListener: () => {},
    removeEventListener: () => {},
  };
  globalThis.fetch = (async () =>
    new Response('<script type="module" src="/assets/index-new.js"></script>', {
      status: 200,
    })) as typeof fetch;
  const stop = watchForNewBuild(1_000, (entry) => updates.push(entry));
  try {
    stop();
    (interval as (() => void) | null)?.();
    await flush();
    assert.deepEqual(updates, []);
  } finally {
    globalThis.fetch = originalFetch;
    (globalThis as unknown as { window?: unknown }).window = originalWindow;
    (globalThis as unknown as { document?: unknown }).document = originalDocument;
  }
});
