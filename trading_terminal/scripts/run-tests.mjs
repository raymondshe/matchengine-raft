// Bundle the TypeScript tests with the esbuild already shipped by Vite, then
// run them on Node's built-in test runner (no extra dev dependencies).

import { mkdirSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { build } from "esbuild";

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const outfile = join(root, "node_modules", ".cache", "matchengine-options.test.mjs");
mkdirSync(dirname(outfile), { recursive: true });

try {
  await build({
    entryPoints: [join(root, "tests", "options.test.ts")],
    outfile,
    bundle: true,
    format: "esm",
    platform: "node",
    target: "node20",
    external: ["node:*"],
    logLevel: "silent",
  });
  const result = spawnSync(process.execPath, ["--test", outfile], {
    stdio: "inherit",
  });
  process.exit(result.status ?? 1);
} finally {
  rmSync(outfile, { force: true });
}
