// Pure redeploy-detection tests. Run with `npm test` (esbuild + node:test).

import assert from "node:assert/strict";
import { test } from "node:test";

import { entryFromHtml, entryFromScripts } from "../src/lib/build";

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
