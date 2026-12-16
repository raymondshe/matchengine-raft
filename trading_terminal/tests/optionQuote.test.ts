// Options margin-quote staleness and retry-once tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  formatQuoteAge,
  isStaleRiskError,
  placeWithStaleRiskRetry,
  quoteAgeMs,
  STALE_RISK_FAILED_COPY,
} from "../src/lib/optionQuote";
import { OptionsError } from "../src/lib/options";

function staleRiskError(): OptionsError {
  return new OptionsError("options rejected: stale_risk", 400, {
    error: {
      kind: "options_stale_risk",
      message: "options rejected: stale_risk",
    },
  });
}

test("quote age formatting stays readable across minutes", () => {
  assert.equal(quoteAgeMs(1_000, 900), 0);
  assert.equal(quoteAgeMs(1_000, 2_200), 1_200);
  assert.equal(formatQuoteAge(0), "just now");
  assert.equal(formatQuoteAge(999), "just now");
  assert.equal(formatQuoteAge(1_000), "1s ago");
  assert.equal(formatQuoteAge(2_600), "2s ago");
  assert.equal(formatQuoteAge(65_000), "1m 5s ago");
  assert.equal(formatQuoteAge(120_000), "2m ago");
});

test("stale_risk detection reads the envelope kind or legacy message", () => {
  assert.equal(isStaleRiskError(staleRiskError()), true);
  assert.equal(
    isStaleRiskError(
      new OptionsError("options rejected: stale_risk", 400, {
        error: { message: "options rejected: stale_risk" },
      }),
    ),
    true,
  );
  assert.equal(
    isStaleRiskError(
      new Error("options rejected: stale_risk"),
    ),
    true,
  );
  assert.equal(
    isStaleRiskError(
      new OptionsError("options rejected: insufficient_collateral", 400, {
        error: { kind: "options_insufficient_collateral" },
      }),
    ),
    false,
  );
  assert.equal(isStaleRiskError(new Error("network down")), false);
});

test("a stale_risk rejection refreshes the quote and retries exactly once", async () => {
  const calls: number[] = [];
  const published: number[] = [];
  const result = await placeWithStaleRiskRetry({
    quote: 10,
    place: async (quote) => {
      calls.push(quote);
      if (calls.length === 1) throw staleRiskError();
      return `placed:${quote}`;
    },
    requote: async () => 11,
    onQuote: (quote) => published.push(quote),
  });
  assert.deepEqual(calls, [10, 11]);
  assert.deepEqual(published, [11]);
  assert.equal(result.result, "placed:11");
  assert.equal(result.quote, 11);
  assert.equal(result.retried, true);
});

test("a successful first placement never requotes", async () => {
  let requotes = 0;
  const result = await placeWithStaleRiskRetry({
    quote: 10,
    place: async (quote) => `placed:${quote}`,
    requote: async () => {
      requotes += 1;
      return 11;
    },
    onQuote: () => {
      throw new Error("should not publish");
    },
  });
  assert.equal(requotes, 0);
  assert.equal(result.result, "placed:10");
  assert.equal(result.retried, false);
});

test("a second stale_risk rejection stops with actionable copy", async () => {
  let calls = 0;
  await assert.rejects(
    placeWithStaleRiskRetry({
      quote: 10,
      place: async () => {
        calls += 1;
        throw staleRiskError();
      },
      requote: async () => 11,
      onQuote: () => {},
    }),
    (error: unknown) =>
      error instanceof Error && error.message === STALE_RISK_FAILED_COPY,
  );
  assert.equal(calls, 2);
});

test("other placement errors do not requote", async () => {
  let requotes = 0;
  const failure = new OptionsError("options rejected: insufficient_collateral", 400, {
    error: { kind: "options_insufficient_collateral" },
  });
  await assert.rejects(
    placeWithStaleRiskRetry({
      quote: 10,
      place: async () => {
        throw failure;
      },
      requote: async () => {
        requotes += 1;
        return 11;
      },
      onQuote: () => {},
    }),
    (error: unknown) => error === failure,
  );
  assert.equal(requotes, 0);
});
