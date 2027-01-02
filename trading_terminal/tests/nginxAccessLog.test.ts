// Terminal edge access-log volume regression tests.

import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

function template(): string {
  const cwd = process.cwd();
  const root = existsSync(join(cwd, "nginx/default.conf.template"))
    ? cwd
    : join(cwd, "trading_terminal");
  return readFileSync(join(root, "nginx/default.conf.template"), "utf8");
}

test("terminal nginx logs only error responses", () => {
  const config = template();
  assert.match(
    config,
    /map \$status \$terminal_access_log \{\s*~\^\[45\] 1;\s*default 0;\s*\}/,
  );
  assert.match(
    config,
    /access_log \/var\/log\/nginx\/access\.log combined if=\$terminal_access_log;/,
  );
  assert.equal(
    config.includes("access_log /var/log/nginx/access.log combined;"),
    false,
    "the default unconditional access log must stay disabled",
  );
  assert.match(config, /location = \/healthz \{\s*access_log off;/);
});
