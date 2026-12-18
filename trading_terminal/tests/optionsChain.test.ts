// Options chain resilience tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { getOptionChain, type OptionChainRow } from "../src/lib/options";
import {
  LEGACY_CHAIN_TARGET_CAP,
  OptionChainRetry,
  applyLiveMarkOverrides,
  chainDegradedCopy,
  fetchOptionChainRows,
  filterMappedChainRows,
  filterOptionChainStrikes,
  groupOptionChainStrikes,
  mergeChainProjection,
  optionChainAtmKeys,
  runOptionChainLoop,
} from "../src/lib/optionsChain";
import type { DeskTarget } from "../src/lib/types";

function row(contract: number, overrides: Partial<OptionChainRow> = {}): OptionChainRow {
  return {
    symbol: `QQQ-261225-${600 + contract}-C`,
    option_side: "CALL",
    contract,
    expiryTs: 1_798_156_800_000,
    right: "Call",
    strike: String(600 + contract),
    bid: "0",
    ask: "0",
    last: "0",
    mark: "0",
    iv: "0",
    greeks: { delta: "0", gamma: "0", vega: "0", theta: "0", rho: "0" },
    openInterest: "0",
    volume: "0",
    stressImPerContract: "0",
    stressMmPerContract: "0",
    tsMs: 0,
    ...overrides,
  };
}

function target(id: string, overrides: Partial<DeskTarget> = {}): DeskTarget {
  return {
    id,
    label: id,
    product: "options",
    options_contract: 1,
    ...overrides,
  };
}

test("All-expiry Around-ATM window applies per expiry and exposes every expiry", () => {
  const expiries = [1_000, 2_000, 3_000, 4_000];
  let id = 1;
  const rows = expiries.flatMap((expiryTs) =>
    [580, 590, 600, 610, 620].flatMap((strike) => [
      row(id++, {
        expiryTs,
        strike: String(strike),
        option_side: "CALL",
        right: "Call",
      }),
      row(id++, {
        expiryTs,
        strike: String(strike),
        option_side: "PUT",
        right: "Put",
      }),
    ]),
  );
  const strikes = groupOptionChainStrikes(rows, "all");
  assert.equal(strikes.length, 20);
  assert.deepEqual([...new Set(strikes.map((entry) => entry.expiryTs))], expiries);

  const windowed = filterOptionChainStrikes(strikes, {
    window: 1,
    minStrike: "",
    maxStrike: "",
    underlyingPrice: 600,
  });
  assert.equal(windowed.length, 12);
  assert.deepEqual([...new Set(windowed.map((entry) => entry.expiryTs))], expiries);
  for (const expiryTs of expiries) {
    assert.deepEqual(
      windowed.filter((entry) => entry.expiryTs === expiryTs).map((entry) => entry.value),
      [590, 600, 610],
    );
  }
  const atmKeys = optionChainAtmKeys(windowed, 600);
  assert.equal(atmKeys.size, 4);
  for (const expiryTs of expiries) assert.ok(atmKeys.has(`${expiryTs}:600`));

  assert.equal(
    filterOptionChainStrikes(strikes, {
      window: 0,
      minStrike: "",
      maxStrike: "",
      underlyingPrice: 600,
    }).length,
    20,
  );
  const filtered = filterOptionChainStrikes(strikes, {
    window: 1,
    minStrike: "600",
    maxStrike: "610",
    underlyingPrice: 600,
  });
  assert.equal(filtered.length, 8);
  for (const expiryTs of expiries) {
    assert.deepEqual(
      filtered.filter((entry) => entry.expiryTs === expiryTs).map((entry) => entry.value),
      [600, 610],
    );
  }
});

test("a focused expiry still windows around its own ATM strike", () => {
  const rows = [590, 600, 610, 620].map((strike, index) =>
    row(index + 1, { expiryTs: 2_000, strike: String(strike) }),
  );
  const strikes = groupOptionChainStrikes(rows, 2_000);
  const windowed = filterOptionChainStrikes(strikes, {
    window: 1,
    minStrike: "",
    maxStrike: "",
    underlyingPrice: 618,
  });
  assert.deepEqual(windowed.map((entry) => entry.value), [610, 620]);
});

test("chain backoff follows 1s -> 2s -> 5s -> 15s -> 30s and opens a circuit", () => {
  const retry = new OptionChainRetry(() => 0.5);
  const outcomes = [1, 2, 3, 4, 5, 6].map(() => retry.recordFailure());
  assert.deepEqual(
    outcomes.map((outcome) => outcome.delayMs),
    [1_000, 2_000, 5_000, 15_000, 30_000, 30_000],
  );
  assert.deepEqual(
    outcomes.map((outcome) => outcome.circuitOpen),
    [false, false, false, false, true, true],
  );
  retry.recordSuccess();
  assert.equal(retry.failureCount, 0);
  assert.equal(retry.circuitOpen, false);
});

test("jittered chain backoff stays within its bound and the 30s ceiling", () => {
  const low = new OptionChainRetry(() => 0);
  const high = new OptionChainRetry(() => 1);
  for (let index = 0; index < 6; index += 1) {
    const slow = high.recordFailure();
    const fast = low.recordFailure();
    assert.ok(fast.delayMs <= slow.delayMs);
    assert.ok(slow.delayMs <= 30_000);
  }
});

test("a 503 chain response sends exactly one request per retry interval", async () => {
  const originalFetch = globalThis.fetch;
  let calls = 0;
  const waits: number[] = [];
  const delays: number[] = [];
  const callsAtWait: number[] = [];
  globalThis.fetch = (async () => {
    calls += 1;
    if (calls < 3) {
      return new Response(
        JSON.stringify({ kind: "options_pricer_unavailable", error: { message: "pricer unavailable" } }),
        { status: 503, headers: { "content-type": "application/json" } },
      );
    }
    return new Response(
      JSON.stringify({ total: 1, offset: 0, limit: 500, contracts: [row(1)] }),
      { status: 200, headers: { "content-type": "application/json" } },
    );
  }) as typeof fetch;
  try {
    const source = target("QQQ-261225-601-C", { options_pricer: true });
    const retry = new OptionChainRetry(() => 0.5);
    let successes = 0;
    await runOptionChainLoop({
      retry,
      load: () =>
        fetchOptionChainRows({
          source,
          targets: [source],
          fetchPage: (targetId) => getOptionChain(targetId),
        }),
      onSuccess: (rows) => {
        successes += 1;
        assert.equal(rows.length, 1);
      },
      onFailure: (_error, outcome) => {
        delays.push(outcome.delayMs);
      },
      isCancelled: () => false,
      wait: async (delayMs) => {
        waits.push(delayMs);
        // One request happened before this wait; no extra request is in flight.
        callsAtWait.push(calls);
      },
    });
    assert.equal(successes, 1);
    assert.equal(calls, 3);
    assert.deepEqual(delays, [1_000, 2_000]);
    assert.deepEqual(waits, [1_000, 2_000]);
    assert.deepEqual(callsAtWait, [1, 2]);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("a failed pricer read never fans out to other option targets", async () => {
  const targets = Array.from({ length: 146 }, (_, index) =>
    target(`QQQ-261225-${600 + index}-C`, { options_contract: index + 1 }),
  );
  let calls = 0;
  await assert.rejects(
    fetchOptionChainRows({
      source: { ...targets[0], options_pricer: true },
      targets,
      fetchPage: async () => {
        calls += 1;
        throw new Error("503 Service Unavailable");
      },
    }),
  );
  assert.equal(calls, 1);
});

test("a pricer chain read returns the full bulk page from one request", async () => {
  const targets = Array.from({ length: 146 }, (_, index) =>
    target(`QQQ-261225-600-${index}`, { options_contract: index + 1, options_pricer: true }),
  );
  const calls: string[] = [];
  const rows = await fetchOptionChainRows({
    source: targets[0],
    targets,
    fetchPage: async (targetId) => {
      calls.push(targetId);
      return {
        total: 146,
        offset: 0,
        limit: 500,
        contracts: targets.map((_, index) => row(index + 1)),
      };
    },
  });
  assert.equal(calls.length, 1);
  assert.equal(calls[0], targets[0].id);
  assert.equal(rows.length, 146);
});

test("legacy ledger-only targets are read with a capped per-target fallback", async () => {
  const targets = Array.from({ length: 20 }, (_, index) =>
    target(`QQQ-261225-${600 + index}-C`, { options_contract: index + 1 }),
  );
  const calls: string[] = [];
  const rows = await fetchOptionChainRows({
    source: targets[0],
    targets,
    fetchPage: async (targetId) => {
      calls.push(targetId);
      const match = targets.find((entry) => entry.id === targetId);
      const contract = match?.options_contract ?? 1;
      return {
        total: 1,
        offset: 0,
        limit: 500,
        contracts: [row(contract)],
      };
    },
  });
  assert.equal(calls.length, LEGACY_CHAIN_TARGET_CAP);
  assert.equal(rows.length, LEGACY_CHAIN_TARGET_CAP);
  assert.ok(calls.includes(targets[0].id));
  assert.ok(!calls.includes(targets[LEGACY_CHAIN_TARGET_CAP + 1].id));
});

test("the REST chain projection merges every quote field into catalog rows", () => {
  const catalog = [row(1)];
  const rest = [
    row(1, {
      bid: "11.10",
      ask: "11.30",
      last: "11.20",
      mark: "11.25",
      iv: "0.31",
      bidIv: "0.30",
      askIv: "0.32",
      greeks: { delta: "0.55", gamma: "0.02", vega: "0.11", theta: "-0.04", rho: "0.01" },
      openInterest: "42",
      volume: "7",
      stressImPerContract: "4100",
      stressMmPerContract: "3100",
      tsMs: 1_798_100_000_000,
    }),
  ];
  const merged = mergeChainProjection(catalog, rest);
  assert.equal(merged.length, 1);
  assert.equal(merged[0].bid, "11.10");
  assert.equal(merged[0].ask, "11.30");
  assert.equal(merged[0].mark, "11.25");
  assert.equal(merged[0].iv, "0.31");
  assert.equal(merged[0].bidIv, "0.30");
  assert.equal(merged[0].askIv, "0.32");
  assert.equal(merged[0].greeks.delta, "0.55");
  assert.equal(merged[0].openInterest, "42");
  assert.equal(merged[0].volume, "7");
  assert.equal(merged[0].stressImPerContract, "4100");
  assert.equal(merged[0].stressMmPerContract, "3100");
  assert.equal(merged[0].tsMs, 1_798_100_000_000);
});

test("the REST chain projection carries tradingStatus and lifecycle timestamps", () => {
  const catalog = [row(1, { tradingStatus: "TRADING", status: "trading" })];
  const rest = [
    row(1, {
      tradingStatus: "HALTED",
      status: "listed",
      lastTradeTs: 1_798_156_800_000,
      settlementTs: 1_798_156_860_000,
      cutoffTime: 1_798_156_500_000,
    }),
  ];
  const merged = mergeChainProjection(catalog, rest);
  assert.equal(merged[0].tradingStatus, "HALTED");
  assert.equal(merged[0].status, "listed");
  assert.equal(merged[0].lastTradeTs, 1_798_156_800_000);
  assert.equal(merged[0].settlementTs, 1_798_156_860_000);
  assert.equal(merged[0].cutoffTime, 1_798_156_500_000);
});

test("live mark frames override REST quotes and clear BBO only when present", () => {
  const base = [
    row(1, {
      bid: "11.10",
      ask: "11.30",
      mark: "11.25",
      iv: "0.31",
      greeks: { delta: "0.55", gamma: "0.02", vega: "0.11", theta: "-0.04", rho: "0.01" },
      tsMs: 10,
    }),
  ];
  const noBbo = new Map([
    [
      1,
      {
        contract: 1,
        symbol: base[0].symbol,
        mark: "11.40",
        iv: "0.33",
        bidIv: null,
        askIv: null,
        greeks: { delta: "0.60", gamma: "0.03", vega: "0.12", theta: "-0.05", rho: "0.02" },
        stressIm: "4200",
        stressMm: "3200",
        bid: null,
        ask: null,
        last: "11.35",
        volume: "8",
        tsMs: 20,
        hasBbo: false,
      },
    ],
  ]);
  const kept = applyLiveMarkOverrides(base, noBbo);
  assert.equal(kept[0].mark, "11.40");
  assert.equal(kept[0].iv, "0.33");
  assert.equal(kept[0].bid, "11.10");
  assert.equal(kept[0].ask, "11.30");
  assert.equal(kept[0].tsMs, 20);

  const withBbo = new Map([
    [
      1,
      {
        ...noBbo.get(1)!,
        bid: null,
        ask: null,
        hasBbo: true,
      },
    ],
  ]);
  const cleared = applyLiveMarkOverrides(base, withBbo);
  assert.equal(cleared[0].bid, "0");
  assert.equal(cleared[0].ask, "0");
  assert.equal(cleared[0].bidIv, null);
  assert.equal(cleared[0].askIv, null);
});

test("chain rows filter to mapped targets and non-expired expiries", () => {
  const rows = [
    row(1, { expiryTs: 2_000 }),
    row(2, { expiryTs: 2_000 }),
    row(3, { expiryTs: 500 }),
  ];
  const now = 1_000;
  const filtered = filterMappedChainRows(
    rows,
    [target("one", { options_contract: 1 }), target("three", { options_contract: 3 })],
    now,
  );
  assert.deepEqual(filtered.map((entry) => entry.contract), [1]);
});

test("degraded copy distinguishes last-good, retry countdown and open circuit", () => {
  assert.match(
    chainDegradedCopy({ retryInMs: 5_000, circuitOpen: false, hasLastGood: true }),
    /last good snapshot.*Retrying in 5s/,
  );
  assert.match(
    chainDegradedCopy({ retryInMs: null, circuitOpen: true, hasLastGood: false }),
    /waiting for a snapshot.*backed off to 30s/,
  );
});
