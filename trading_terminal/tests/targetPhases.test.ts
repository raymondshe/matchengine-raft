// Lightweight target phase/revision refresh tests (#53f).

import assert from "node:assert/strict";
import { test } from "node:test";

import { mergeTargetPhases } from "../src/lib/targetPhases";
import type { DeskBackends, DeskTarget } from "../src/lib/types";

function target(overrides: Partial<DeskTarget> = {}): DeskTarget {
  return {
    id: "QQQ-261225-600-C",
    label: "QQQ 261225 600 C",
    product: "options",
    options_contract: 1,
    options_expiry_ts: 1_798_156_800_000,
    options_strike: "600",
    options_right: "call",
    phase: "trading",
    chain_revision: 7,
    group: "QQQ-261225",
    ...overrides,
  };
}

test("a target phase snapshot updates only lifecycle metadata", () => {
  const current: DeskBackends = { targets: [target()] };
  const next = mergeTargetPhases(current, {
    catalog_revision: 8,
    targets: [
      {
        id: "QQQ-261225-600-C",
        product: "options",
        phase: "close_only",
        chain_revision: 8,
        group: "QQQ-261225",
      },
    ],
  });
  assert.ok(next);
  assert.equal(next!.targets[0].phase, "close_only");
  assert.equal(next!.targets[0].chain_revision, 8);
  assert.equal(next!.targets[0].options_strike, "600");
  assert.equal(next!.targets[0].options_contract, 1);
  assert.equal(next!.targets[0].label, "QQQ 261225 600 C");
});

test("an unchanged snapshot keeps the existing catalog reference", () => {
  const current: DeskBackends = { targets: [target()] };
  const next = mergeTargetPhases(current, {
    catalog_revision: 7,
    targets: [
      {
        id: "QQQ-261225-600-C",
        phase: "trading",
        chain_revision: 7,
        group: "QQQ-261225",
      },
    ],
  });
  assert.equal(next, current);
  assert.equal(mergeTargetPhases(null, { targets: [] }), null);
});

test("unknown targets do not disturb the catalog", () => {
  const current: DeskBackends = { targets: [target()] };
  const next = mergeTargetPhases(current, {
    targets: [{ id: "other", phase: "settling", chain_revision: 99 }],
  });
  assert.equal(next, current);
});

test("a missing or malformed phase snapshot keeps the catalog", () => {
  const current: DeskBackends = { targets: [target()] };
  assert.equal(mergeTargetPhases(current, null), current);
  assert.equal(mergeTargetPhases(current, undefined), current);
  assert.equal(
    mergeTargetPhases(current, { targets: null } as unknown as { targets: [] }),
    current,
  );
});
