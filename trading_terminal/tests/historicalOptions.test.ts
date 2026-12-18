// Historical option lifecycle and row-action tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import type { OptionChainRow, OptionPositionView } from "../src/lib/options";
import type { DeskTarget } from "../src/lib/types";
import {
  chainRowAllowsNewRisk,
  chainRowLifecycle,
  combineOptionStatus,
  historicalOptionContract,
  lifecycleBlockingNotice,
  normalizeOptionStatus,
  optionExpiryBadgeLabel,
  optionStatusAllowsNewRisk,
  optionStatusAllowsReduction,
  optionStatusLabel,
  optionStatusTone,
  optionSymbolFromTerms,
  optionTradingStatusLabel,
  resolveOptionLifecycle,
  resolvePositionOption,
  settlementProgressNote,
  stricterOptionStatus,
} from "../src/lib/historicalOptions";

const OLD_EXPIRY = 1_797_454_800_000; // 2026-12-16 21:00 UTC
const OLD_SETTLEMENT = OLD_EXPIRY + 60_000;
const LATER = OLD_SETTLEMENT + 6 * 3_600_000;

function positionView(
  contract: Record<string, unknown>,
  overrides: Partial<OptionPositionView> = {},
): OptionPositionView {
  return {
    position: {
      user: 3,
      contract: 685_209_127,
      size: "-1",
      entry_price: "46.41",
      margin: "13600",
      realized_pnl: "0",
      im_per_contract: "13600",
      mm_per_contract: "9600",
      risk_epoch: 7,
      margin_mode: "Standard",
      requested_leverage: 5,
      state: "Open",
      opened_seq: 1,
      updated_seq: 2,
    },
    mark: null,
    contract,
    ...overrides,
  };
}

const OLD_SPEC = {
  contract_id: 685_209_127,
  target: 685_209_127,
  underlying_id: 7,
  contract_multiplier: "100",
  quote_asset: 2,
  settlement_asset: 2,
  premium_asset: 2,
  expiry_ts: OLD_EXPIRY,
  last_trade_ts: OLD_EXPIRY - 60_000,
  settlement_ts: OLD_SETTLEMENT,
  strike: "680",
  right: "Put",
  exercise_style: "European",
  settlement_style: "Cash",
  price_tick: "0.01",
  qty_step: "1",
  min_order: "1",
  max_order: "1000",
  max_position: "10000",
  max_exercise: "1000",
  status: "ExpiryHalt",
  auto_exercise: true,
  price_band_bps: 500,
  max_leverage: 5,
  maker_fee_rate: "0",
  taker_fee_rate: "0.0001",
  exercise_fee_rate: "0",
  settlement_fee_rate: "0",
  insurance_pool: 1,
};

function chainRow(
  contract: number,
  overrides: Partial<OptionChainRow> = {},
): OptionChainRow {
  return {
    symbol: "QQQ-261225-630-C",
    option_side: "CALL",
    contract,
    expiryTs: 1_798_156_800_000,
    right: "Call",
    strike: "630",
    bid: "4.96",
    ask: "5.04",
    last: "5.00",
    mark: "5.01",
    iv: "0.25",
    greeks: { delta: "0.5", gamma: "0.01", vega: "0.1", theta: "-0.05", rho: "0.02" },
    openInterest: "10",
    volume: "2",
    stressImPerContract: "1000",
    stressMmPerContract: "800",
    tsMs: 1_000,
    ...overrides,
  };
}

function target(phase: string): DeskTarget {
  return {
    id: "qqq-options",
    label: "QQQ options",
    product: "options",
    options_contract: 685_209_127,
    options_underlying: "QQQ",
    phase,
  };
}

test("historical metadata resolves the rotated contract label from the position spec", () => {
  const view = positionView(OLD_SPEC);
  const info = historicalOptionContract(view, "QQQ");
  assert.ok(info);
  assert.equal(info?.contract, 685_209_127);
  assert.equal(info?.symbol, "QQQ-261216-680-P");
  assert.equal(info?.strike, "680");
  assert.equal(info?.right, "put");
  assert.equal(info?.status, "expiry_halt");
  assert.equal(info?.rawStatus, "ExpiryHalt");
  assert.equal(info?.settlementTs, OLD_SETTLEMENT);
  assert.equal(
    optionSymbolFromTerms("qqq", OLD_EXPIRY, "680.00", "put"),
    "QQQ-261216-680-P",
  );
});

test("expired/rotated positions show lifecycle state, settlement progress and blocked actions", () => {
  const resolved = resolvePositionOption({
    view: positionView(OLD_SPEC),
    chainRow: null,
    target: null,
    underlyingHint: "QQQ",
    now: LATER,
  });
  assert.equal(resolved.symbol, "QQQ-261216-680-P");
  assert.equal(resolved.status, "expiry_halt");
  assert.equal(resolved.statusLabel, "ExpiryHalt");
  assert.equal(resolved.statusTone, "warn");
  assert.equal(
    resolved.settlementNote,
    "Settlement pending — past expected settlement time",
  );
  assert.match(resolved.closeBlockedReason ?? "", /Settlement pending/);
  assert.match(resolved.marginBlockedReason ?? "", /ExpiryHalt/);
});

test("a live trading position keeps both row actions; close_only disables margin only", () => {
  const liveSpec = { ...OLD_SPEC, status: "Trading", contract_id: 9, target: 9 };
  const liveView = positionView(liveSpec, {
    position: {
      ...positionView(liveSpec).position,
      contract: 9,
      size: "1",
      entry_price: "5",
      margin: "0",
    },
    mark: { contract: 9, mark: "5.01", iv: "0.25", stress_im_per_contract: "1000", stress_mm_per_contract: "800" },
  });
  const liveTarget: DeskTarget = {
    ...target("trading"),
    options_contract: 9,
    options_symbol: "QQQ-261225-630-C",
  };
  const row = chainRow(9);
  const trading = resolvePositionOption({
    view: liveView,
    chainRow: row,
    target: liveTarget,
    underlyingHint: "QQQ",
    now: LATER,
  });
  assert.equal(trading.status, "trading");
  assert.equal(trading.closeBlockedReason, null);
  assert.equal(trading.marginBlockedReason, null);
  assert.equal(trading.settlementNote, null);

  const closeOnly = resolvePositionOption({
    view: liveView,
    chainRow: row,
    target: target("close_only"),
    underlyingHint: "QQQ",
    now: LATER,
  });
  assert.equal(closeOnly.status, "close_only");
  assert.equal(closeOnly.closeBlockedReason, null);
  assert.match(closeOnly.marginBlockedReason ?? "", /CloseOnly/);
});

test("a retained expired target with ledger ExpiryHalt still allows reduce-only close", () => {
  const resolved = resolvePositionOption({
    view: positionView(OLD_SPEC),
    chainRow: chainRow(685_209_127, {
      expiryTs: OLD_EXPIRY,
      symbol: "QQQ-261216-680-P",
      right: "Put",
      strike: "680",
      bid: "12.4",
      ask: "12.6",
    }),
    target: target("expired"),
    underlyingHint: "QQQ",
    now: LATER,
  });
  assert.equal(resolved.status, "expiry_halt");
  assert.equal(resolved.statusLabel, "ExpiryHalt");
  assert.equal(resolved.closeBlockedReason, null);
  assert.match(resolved.marginBlockedReason ?? "", /ExpiryHalt/);
  assert.match(resolved.settlementNote ?? "", /past expected settlement time/);
});

test("settling and settled positions are blocked with settlement progress copy", () => {
  for (const [raw, targetPhase, note] of [
    ["Settling", "settling", "Settlement in progress"],
    ["Settled", "settled", "Settlement complete — see Exercise history"],
  ] as const) {
    const resolved = resolvePositionOption({
      view: positionView({ ...OLD_SPEC, status: raw }),
      chainRow: null,
      target: target(targetPhase),
      underlyingHint: "QQQ",
      now: LATER,
    });
    assert.equal(resolved.status, targetPhase);
    assert.equal(resolved.settlementNote, note);
    assert.ok(resolved.closeBlockedReason);
    assert.ok(resolved.marginBlockedReason);
  }
});

test("a contract with no live quote or no listed target cannot be closed", () => {
  const emptyBook = resolvePositionOption({
    view: positionView({ ...OLD_SPEC, status: "Trading" }),
    chainRow: chainRow(685_209_127, { bid: "0", ask: "0", mark: "0", last: "0" }),
    target: target("trading"),
    underlyingHint: "QQQ",
    now: LATER,
  });
  assert.match(emptyBook.closeBlockedReason ?? "", /No live quote/);
  const unlisted = resolvePositionOption({
    view: positionView({ ...OLD_SPEC, status: "Trading" }),
    chainRow: null,
    target: null,
    underlyingHint: "QQQ",
    now: LATER,
  });
  assert.match(unlisted.closeBlockedReason ?? "", /no longer listed/);
});

test("status normalization and precedence preserve ledger terminal states", () => {
  assert.equal(normalizeOptionStatus("ExpiryHalt"), "expiry_halt");
  assert.equal(normalizeOptionStatus("close_only"), "close_only");
  assert.equal(normalizeOptionStatus("ready"), "trading");
  assert.equal(normalizeOptionStatus("something-else"), "unknown");
  // The ledger's ExpiryHalt label wins over the calendar-derived expired phase.
  assert.equal(combineOptionStatus("expired", "ExpiryHalt"), "expiry_halt");
  // A more advanced LiveContract phase wins over a stale contract status.
  assert.equal(combineOptionStatus("settling", "ExpiryHalt"), "settling");
  assert.equal(combineOptionStatus("settled", "ExpiryHalt"), "settled");
  assert.equal(combineOptionStatus("delisted", "Settling"), "delisted");
  // A more restrictive LiveContract phase wins over Trading.
  assert.equal(combineOptionStatus("settled", "Trading"), "settled");
  assert.equal(combineOptionStatus("expired", "Trading"), "expired");
  assert.equal(combineOptionStatus("close_only", "Trading"), "close_only");
  assert.equal(optionStatusLabel("expiry_halt"), "ExpiryHalt");
  assert.equal(optionStatusTone("trading"), "good");
  assert.equal(optionStatusTone("settling"), "warn");
  assert.equal(optionStatusTone("settled"), "neutral");
  assert.equal(optionStatusTone("unavailable"), "bad");
  assert.equal(optionStatusAllowsNewRisk("trading"), true);
  assert.equal(optionStatusAllowsNewRisk("listed"), false);
  assert.equal(optionStatusAllowsNewRisk("draft"), false);
  assert.equal(optionStatusAllowsNewRisk("expiry_halt"), false);
  assert.equal(optionStatusAllowsReduction("trading"), true);
  assert.equal(optionStatusAllowsReduction("close_only"), true);
  assert.equal(optionStatusAllowsReduction("expiry_halt"), true);
  assert.equal(optionStatusAllowsReduction("listed"), false);
  for (const blocked of ["settling", "settled", "expired", "delisted"] as const) {
    assert.equal(optionStatusAllowsReduction(blocked), false, blocked);
    assert.equal(optionStatusAllowsNewRisk(blocked), false, blocked);
  }
  assert.match(lifecycleBlockingNotice("settling") ?? "", /Settlement is in progress/i);
  assert.match(lifecycleBlockingNotice("expiry_halt") ?? "", /ExpiryHalt/);
  assert.equal(lifecycleBlockingNotice("trading"), null);
  assert.match(
    settlementProgressNote("expiry_halt", OLD_SETTLEMENT, LATER) ?? "",
    /past expected settlement time/,
  );
});


test("pending/HALTED discovery metadata resolves to a blocked lifecycle", () => {
  const now = 1_797_550_000_000;
  const expiry = 1_797_624_000_000;
  // A listed contract with phase "ready" and tradingStatus HALTED is pending.
  assert.equal(
    resolveOptionLifecycle({
      phase: "ready",
      contractStatus: "listed",
      tradingStatus: "HALTED",
      expiryTs: expiry,
      lastTradeTs: expiry,
      now,
    }),
    "listed",
  );
  // Without a contract status, HALTED still blocks a stale trading phase.
  assert.equal(
    resolveOptionLifecycle({
      phase: "ready",
      tradingStatus: "HALTED",
      expiryTs: expiry,
      lastTradeTs: expiry,
      now,
    }),
    "listed",
  );
  // A trading contract remains tradable until its last-trade cutoff/expiry.
  assert.equal(
    resolveOptionLifecycle({
      phase: "trading",
      contractStatus: "trading",
      tradingStatus: "TRADING",
      expiryTs: expiry,
      lastTradeTs: expiry,
      now,
    }),
    "trading",
  );
  assert.equal(
    resolveOptionLifecycle({
      phase: "trading",
      contractStatus: "trading",
      tradingStatus: "TRADING",
      expiryTs: expiry,
      lastTradeTs: expiry,
      now: expiry,
    }),
    "expired",
  );
  assert.equal(
    resolveOptionLifecycle({
      phase: "trading",
      contractStatus: "trading",
      tradingStatus: "TRADING",
      expiryTs: expiry,
      lastTradeTs: expiry - 1_000,
      now: expiry - 500,
    }),
    "close_only",
  );
  assert.match(
    lifecycleBlockingNotice("listed") ?? "",
    /Pending.*Halted|Halted.*Pending/i,
  );
  assert.equal(optionExpiryBadgeLabel("listed"), "Pending");
  assert.equal(optionTradingStatusLabel("HALTED"), "Halted");
  assert.equal(optionTradingStatusLabel("TRADING"), "Trading");
});

test("chain rows carry tradingStatus so pending expiry rows cannot arm a ticket", () => {
  const now = 1_797_550_000_000;
  const pending = chainRow(7, {
    expiryTs: 1_797_624_000_000,
    tradingStatus: "HALTED",
    status: "listed",
  });
  const trading = chainRow(8, {
    expiryTs: 1_797_624_000_000,
    tradingStatus: "TRADING",
    status: "trading",
  });
  assert.equal(chainRowLifecycle(pending, now), "listed");
  assert.equal(chainRowAllowsNewRisk(pending, now), false);
  assert.equal(chainRowLifecycle(trading, now), "trading");
  assert.equal(chainRowAllowsNewRisk(trading, now), true);
  // Legacy rows without status metadata remain selectable.
  assert.equal(chainRowAllowsNewRisk(chainRow(9), now), true);
  // A close_only row allows reduction but not new risk.
  const closeOnly = chainRow(10, { tradingStatus: "CLOSE_ONLY", status: "close_only" });
  assert.equal(chainRowLifecycle(closeOnly, now), "close_only");
  assert.equal(chainRowAllowsNewRisk(closeOnly, now), false);
  assert.equal(optionStatusAllowsReduction("close_only"), true);
});


test("stricterOptionStatus fails closed across conflicting metadata surfaces", () => {
  assert.equal(stricterOptionStatus("trading", "listed"), "listed");
  assert.equal(stricterOptionStatus("listed", "trading"), "listed");
  assert.equal(stricterOptionStatus("listed", "close_only"), "close_only");
  assert.equal(stricterOptionStatus("close_only", "expiry_halt"), "expiry_halt");
  assert.equal(stricterOptionStatus("trading", "trading"), "trading");
  assert.equal(stricterOptionStatus("unknown", "trading"), "trading");
  assert.equal(stricterOptionStatus("trading", "unknown"), "trading");
});
