// Options margin/health display tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { optionMarginDisplay } from "../src/lib/optionsRisk";
import type { OptionAccount, OptionAccountRisk } from "../src/lib/options";

const account: OptionAccount = { available: "100000", held: "0", seq: 1 };

function risk(overrides: Partial<OptionAccountRisk> = {}): OptionAccountRisk {
  return {
    user: 1,
    underlying_id: 1,
    cash: "1421726.3311",
    margin_equity: "1435314.8310990679621628",
    initial_margin: "13586",
    maintenance_margin: "6667",
    free_margin: "1421728.8310990679621628",
    health: "215.286460341843102169",
    close_only: false,
    liquidation_health: "1",
    risk_ts_ms: 1,
    risk_max_age_ms: 15000,
    risk_epoch: 259390,
    seq: 2,
    ...overrides,
  };
}

test("funded accounts without a position derive cash-based free margin and infinite health", () => {
  const view = optionMarginDisplay(null, account, 0);
  assert.equal(view.derived, true);
  assert.equal(view.freeMargin, "100,000.00");
  assert.equal(view.freeMarginExact, "100000");
  assert.equal(view.health, "∞");
  assert.match(view.note, /available cash is free margin/);
});

test("a ledger risk record is shown with health tone and risk epoch", () => {
  const view = optionMarginDisplay(risk(), account, 2);
  assert.equal(view.derived, false);
  assert.equal(view.freeMargin, "1,421,728.83");
  assert.equal(view.health, "215.29");
  assert.equal(view.healthTone, "buy");
  assert.match(view.note, /Account health 215\.29 · risk epoch 259390/);
});

test("a zero-maintenance risk record renders infinite health instead of the 1000 sentinel", () => {
  const view = optionMarginDisplay(
    risk({ maintenance_margin: "0", health: "1000", risk_epoch: 0 }),
    account,
    1,
  );
  assert.equal(view.health, "∞");
  assert.equal(view.healthTone, "");
  assert.match(view.note, /No margin-mode shorts · health ∞ · risk checkpoint pending/);
});

test("an open position with no risk record stays pending rather than inventing health", () => {
  const view = optionMarginDisplay(null, account, 1);
  assert.equal(view.freeMargin, "—");
  assert.equal(view.health, "—");
  assert.match(view.note, /Margin record pending/);
});
