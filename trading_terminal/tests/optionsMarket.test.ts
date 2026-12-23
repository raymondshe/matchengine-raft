// Options market-data feed identity tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  optionFeedIdentity,
  parseOptionKlines,
  resolveOptionFeedSymbol,
  type OptionFeedIdentity,
} from "../src/lib/optionsMarket";
import {
  parseOptionMarkFrame,
  parseOptionOpenInterestFrame,
  sameOptionMarkTick,
} from "../src/lib/optionMarkStream";
import type { DeskTarget, SymbolInfo } from "../src/lib/types";

const DEC25 = 1_798_156_800_000;

function registeredOption(
  symbol: string,
  symbolId: number,
  registrationId: string,
  strike: string,
  right: "call" | "put" = "call",
  expiryTs = DEC25,
  underlying = "QQQ",
): SymbolInfo {
  return {
    symbol,
    symbol_id: symbolId,
    base_asset: "QQQ",
    quote_asset: "USD",
    registration: {
      product: "option",
      registration_id: registrationId,
      family: "QQQ-261225",
      contract: { expiry_ts: expiryTs, strike, right, underlying },
    },
  };
}

// The report's live mapping: dynamic symbol_id allocation differs from the
// options-ledger contract id (qqq-630c contract 7 -> symbol_id 9,
// qqq-640c contract 9 -> symbol_id 11).
const liveSymbols: SymbolInfo[] = [
  registeredOption("qqq-630c", 9, "option-quick-options-ledger-7", "630"),
  registeredOption("qqq-640c", 11, "option-quick-options-ledger-9", "640"),
];

const selected640C: OptionFeedIdentity = {
  contractId: 9,
  symbol: "QQQ-261225-640-C",
  expiryTs: DEC25,
  strike: "640",
  right: "call",
  underlying: "QQQUSD",
};

test("options feed resolution uses the contract registration, not symbol_id", () => {
  // Contract 9 is qqq-640c even though /md/info symbol_id 9 belongs to the
  // 630C contract. The old symbol_id lookup selected qqq-630c here.
  assert.equal(
    resolveOptionFeedSymbol(liveSymbols, selected640C),
    "qqq-640c",
  );
  assert.notEqual(
    resolveOptionFeedSymbol(liveSymbols, selected640C),
    "qqq-630c",
  );
});

test("options feed resolution prefers the exchangeInfo marketDataSymbol", () => {
  assert.equal(
    resolveOptionFeedSymbol(liveSymbols, selected640C, "qqq-640c"),
    "qqq-640c",
  );
  // An explicit hint that is not advertised by this feed falls through to the
  // registration metadata rather than subscribing to an unknown symbol.
  const renamed = liveSymbols.map((entry) =>
    entry.symbol === "qqq-640c" ? { ...entry, symbol: "qqq-640c-v2" } : entry,
  );
  assert.equal(
    resolveOptionFeedSymbol(renamed, selected640C, "qqq-640c"),
    "qqq-640c-v2",
  );
});

test("options feed resolution prefers explicit /md/info contractId and marketDataSymbol", () => {
  const symbols: SymbolInfo[] = [
    {
      ...registeredOption("qqq-630c", 9, "option-alias-a", "630"),
      contractId: 7,
      marketDataSymbol: "qqq-630c",
    },
    {
      ...registeredOption("qqq-640c", 11, "option-alias-b", "999"),
      contractId: 9,
      marketDataSymbol: "qqq-640c",
    },
  ];
  // Explicit contractId beats symmetric/legacy registration-id and term
  // lookups; the returned value is the feed/topic symbol.
  assert.equal(resolveOptionFeedSymbol(symbols, selected640C), "qqq-640c");
  assert.equal(
    resolveOptionFeedSymbol(
      [
        { symbol: "qqq-640c", symbol_id: 999, base_asset: "QQQ", quote_asset: "USD" },
      ],
      selected640C,
      "qqq-640c",
    ),
    "qqq-640c",
  );
});

test("options feed resolution matches contract terms without a contract-id registration suffix", () => {
  const symbols = [
    registeredOption("qqq-630c", 9, "option-cell-alias-a", "630"),
    registeredOption("qqq-640c", 11, "option-cell-alias-b", "640"),
  ];
  assert.equal(resolveOptionFeedSymbol(symbols, selected640C), "qqq-640c");
  // Decimal-equivalent strikes and mixed-case CALL still match.
  assert.equal(
    resolveOptionFeedSymbol(symbols, {
      ...selected640C,
      strike: "640.00",
      right: "CALL",
      underlying: "qqq",
    }),
    "qqq-640c",
  );
});

test("options feed resolution never reuses another contract's symbol_id", () => {
  const only630 = [liveSymbols[0]];
  assert.equal(resolveOptionFeedSymbol(only630, selected640C), "");
  // An unregistered legacy symbol may still use the old symbol_id fallback.
  const legacy: SymbolInfo[] = [
    { symbol: "qqq-640c", symbol_id: 9, base_asset: "QQQ", quote_asset: "USD" },
  ];
  assert.equal(resolveOptionFeedSymbol(legacy, selected640C), "qqq-640c");
});

test("optionFeedIdentity uses the ledger contract id and target terms", () => {
  const target: DeskTarget = {
    id: "QQQ-261225-640-C",
    product: "options",
    options_contract: 9,
    options_target: 9,
    options_underlying: "QQQ",
    options_expiry_ts: DEC25,
    options_strike: "640",
    options_right: "call",
    options_symbol: "QQQ-261225-640-C",
    market_data_symbol: "qqq-640c",
  };
  assert.deepEqual(optionFeedIdentity(target, null, null), {
    contractId: 9,
    symbol: "QQQ-261225-640-C",
    expiryTs: DEC25,
    strike: "640",
    right: "call",
    underlying: "QQQ",
  });
});

test("option kline parser keeps zero-volume quiet-window bars", () => {
  const rows = [
    [1_798_030_000_000, "3.91", "3.91", "3.91", "3.91", "0", 1_798_030_000_999, "0", 0, "0", "0", "1"],
    [1_798_030_001_000, "3.91", "3.95", "3.90", "3.94", "2", 1_798_030_001_999, "7.84", 2, "1", "3.92", "1"],
    [1_798_030_002_000, "0", "0", "0", "0", "0", 1_798_030_002_999, "0", 0, "0", "0", "1"],
  ];
  const bars = parseOptionKlines(rows);
  assert.equal(bars.length, 2);
  assert.deepEqual(bars[0], {
    time: 1_798_030_000,
    open: 3.91,
    high: 3.91,
    low: 3.91,
    close: 3.91,
    volume: 0,
    closed: true,
  });
  assert.equal(bars[1].close, 3.94);
  assert.equal(bars[1].volume, 2);
});

test("option kline parser rejects malformed and non-positive OHLC rows", () => {
  assert.deepEqual(
    parseOptionKlines(["bad", [0, "1", "1", "1", "1", "0"], [1_000, "0", "1", "1", "1", "0"]]),
    [],
  );
});

test("option mark frames normalize both the singular and batch payloads", () => {
  const single = parseOptionMarkFrame({
    e: "optionMarkPrice",
    E: 1_000,
    s: "qqq-261225-640-c",
    contract: 9,
    mp: "11.25",
    i: "640.5",
    u: "QQQ",
    iv: "0.25",
    bo: "11.20",
    ao: "11.30",
    bidIv: "0.24",
    askIv: "0.26",
    delta: "0.55",
    last: "11.1",
    volume: "4",
    im: "4100",
    mm: "3100",
    h: true,
  });
  assert.ok(single);
  assert.equal(single?.index, "640.5");
  assert.equal(single?.ticks.length, 1);
  assert.equal(single?.ticks[0].contract, 9);
  assert.equal(single?.ticks[0].hasBbo, true);
  assert.equal(single?.ticks[0].bid, "11.20");
  assert.equal(single?.ticks[0].ask, "11.30");

  const batch = parseOptionMarkFrame({
    e: "optionMarkPriceBatch",
    E: 2_000,
    i: "641",
    u: "QQQ",
    epoch: 7,
    h: false,
    reason: "stale_mark",
    marks: [
      {
        s: "qqq-261225-640-c",
        contract: 9,
        mp: "12",
        iv: "0.3",
        bo: "0",
        ao: "0",
        delta: "0.6",
      },
      {
        s: "qqq-261225-650-c",
        contract: 11,
        mp: "8",
        iv: "0.32",
        delta: "0.4",
      },
    ],
  });
  assert.ok(batch);
  assert.equal(batch?.ticks.length, 2);
  assert.equal(batch?.healthy, false);
  assert.equal(batch?.reason, "stale_mark");
  assert.equal(batch?.ticks[0].contract, 9);
  assert.equal(batch?.ticks[0].bid, null);
  assert.equal(batch?.ticks[0].ask, null);
  assert.equal(batch?.ticks[0].hasBbo, true);
  assert.equal(batch?.ticks[0].tsMs, 2_000);
  assert.equal(batch?.ticks[1].contract, 11);
  assert.equal(batch?.ticks[1].hasBbo, false);
  assert.equal(parseOptionMarkFrame({ e: "depthUpdate" }), null);
});

test("option mark tick equality ignores timestamps but catches data changes", () => {
  const tick = parseOptionMarkFrame({
    e: "optionMarkPrice",
    E: 1_000,
    s: "qqq-261225-640-c",
    contract: 9,
    mp: "11.25",
    i: "640.5",
    u: "QQQ",
    iv: "0.25",
    bo: "11.20",
    ao: "11.30",
    delta: "0.55",
    h: true,
  })?.ticks[0];
  assert.ok(tick);
  assert.equal(
    sameOptionMarkTick(tick, { ...tick, tsMs: 2_000 }),
    true,
  );
  assert.equal(
    sameOptionMarkTick(tick, { ...tick, mark: "11.5" }),
    false,
  );
});

test("option open-interest frames normalize our payload and Binance aliases", () => {
  assert.deepEqual(
    parseOptionOpenInterestFrame({
      e: "optionOpenInterest",
      s: "QQQ-261225-640-C",
      expiration: "261225",
      sumOpenInterest: "12",
      sumOpenInterestUsd: "7560",
    }),
    {
      symbol: "QQQ-261225-640-C",
      openInterest: "12",
      openInterestUsd: "7560",
      expiration: "261225",
    },
  );
  assert.deepEqual(
    parseOptionOpenInterestFrame({
      e: "openInterest",
      s: "qqq-261225-650-c",
      o: "9",
      h: "5000",
    }),
    {
      symbol: "QQQ-261225-650-C",
      openInterest: "9",
      openInterestUsd: "5000",
      expiration: "261225",
    },
  );
  assert.equal(parseOptionOpenInterestFrame({ e: "optionOpenInterest", s: "X" }), null);
  assert.equal(parseOptionOpenInterestFrame({ e: "trade", s: "X", o: "1" }), null);
});
