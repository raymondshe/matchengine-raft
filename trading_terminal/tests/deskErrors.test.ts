// Spot/perp close-only phase and desk-error humanization tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import { humanizeDeskError, isTargetClosedError } from "../src/lib/deskErrors";
import { phaseBlockedBanner, phaseBlocksTrading } from "../src/lib/marketPhase";

test("ledger target_closed is humanized and still detected", () => {
  const error = new Error("target_closed");
  assert.equal(isTargetClosedError(error), true);
  assert.equal(
    humanizeDeskError(error),
    "This market is temporarily closed for new orders. Existing orders can still be cancelled.",
  );
  assert.equal(isTargetClosedError(new Error("insufficient_funds")), false);
  assert.equal(humanizeDeskError(new Error("something else")), "something else");
});

test("a closed spot gate blocks trading and renders a clear banner", () => {
  assert.equal(phaseBlocksTrading("trading"), false);
  assert.equal(phaseBlocksTrading(""), false);
  assert.equal(phaseBlocksTrading("feed_pending"), false);
  assert.equal(phaseBlocksTrading("close_only"), true);
  assert.equal(phaseBlocksTrading("unavailable"), true);
  assert.equal(
    phaseBlockedBanner("close_only", false),
    "Trading unavailable — this market is close-only. New orders are disabled; existing orders can still be cancelled.",
  );
  assert.equal(phaseBlockedBanner("trading", false), null);
  assert.match(phaseBlockedBanner("unavailable", true) ?? "", /Reduce-only closes may be available/);
});
