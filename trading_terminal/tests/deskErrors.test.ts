// Spot/perp close-only phase and desk-error humanization tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import { humanizeDeskError, isTargetClosedError } from "../src/lib/deskErrors";
import {
  effectiveMarketPhase,
  phaseBlockedBanner,
  phaseBlocksTrading,
} from "../src/lib/marketPhase";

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

test("options_invalid_order maps to an actionable contract/position message", () => {
  const error = Object.assign(new Error("options rejected: InvalidOrder"), {
    body: {
      error: {
        kind: "options_invalid_order",
        message: "options rejected: InvalidOrder",
      },
    },
  });
  assert.match(
    humanizeDeskError(error),
    /contract or position does not allow that order.*contract status.*open position/i,
  );
});

test("typed engine rejection reasons map to specific trader copy", () => {
  assert.match(humanizeDeskError("FokUnfillable"), /FOK order could not be filled completely/i);
  assert.match(humanizeDeskError("fok_unfillable"), /FOK order could not be filled completely/i);
  assert.match(humanizeDeskError("PostOnlyWouldCross"), /post-only order would have crossed/i);
  assert.match(humanizeDeskError("post_only_would_cross"), /post-only order would have crossed/i);
  assert.match(humanizeDeskError("insufficient_collateral"), /not enough.*collateral/i);
  assert.match(humanizeDeskError("amend_would_cross"), /amended price would cross/i);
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

test("the ticket gate honors trading status when the target phase is stale", () => {
  assert.equal(effectiveMarketPhase("trading", "EXPIRED"), "EXPIRED");
  assert.equal(effectiveMarketPhase("trading", "HALTED"), "HALTED");
  assert.equal(effectiveMarketPhase("trading", "TRADING"), "TRADING");
  assert.equal(effectiveMarketPhase("trading", undefined), undefined);
  // A blocking lifecycle phase wins over a permissive readiness status.
  assert.equal(effectiveMarketPhase("initializing", "TRADING"), "initializing");
  assert.equal(effectiveMarketPhase("unavailable", "TRADING"), "unavailable");
  assert.equal(phaseBlocksTrading(effectiveMarketPhase("trading", "EXPIRED")), true);
  assert.match(
    phaseBlockedBanner(effectiveMarketPhase("trading", "CLOSE_ONLY"), false) ?? "",
    /close-only/,
  );
});
