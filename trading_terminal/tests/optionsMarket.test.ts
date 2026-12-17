// Options market-data feed identity tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  optionFeedIdentity,
  resolveOptionFeedSymbol,
  type OptionFeedIdentity,
} from "../src/lib/optionsMarket";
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
