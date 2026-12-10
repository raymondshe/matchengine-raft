// Bundle the TypeScript tests with the esbuild already shipped by Vite, then
// run them on Node's built-in test runner (no extra dev dependencies).

import { mkdirSync, readdirSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { build } from "esbuild";

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const testsDir = join(root, "tests");
const cacheDir = join(root, "node_modules", ".cache");
mkdirSync(cacheDir, { recursive: true });

const files = readdirSync(testsDir)
  .filter((file) => file.endsWith(".test.ts"))
  .sort();

for (const file of files) {
  const outfile = join(cacheDir, file.replace(/\.ts$/, ".mjs"));
  try {
    await build({
      entryPoints: [join(testsDir, file)],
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
    if (result.status !== 0) process.exit(result.status ?? 1);
  } finally {
    rmSync(outfile, { force: true });
  }
}
